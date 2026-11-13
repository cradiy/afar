use std::{io, time::Duration};

use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{
            Bind, Color32F, ExportMem, Offscreen, Renderer,
            element::utils::{Relocate, RelocateRenderElement},
            gles::{Capability, GlesMapping, GlesRenderer, GlesTexture},
            sync::SyncPoint,
        },
    },
    utils::{Rectangle, Transform},
    wayland::image_copy_capture::CaptureFailureReason,
};

use crate::{
    composition::{OutputCompositor, OutputGeometry},
    wayland::{CaptureRequest, OutputConfiguration, SceneElement, WaylandServer, WindowMapping},
};

mod dmabuf;

pub(super) fn enable_dma(renderer: &mut GlesRenderer, server: &mut WaylandServer) {
    match crate::wayland::CaptureDmabufCapabilities::from_renderer(renderer) {
        Ok(capabilities) => server.enable_capture_dmabuf(capabilities),
        Err(error) => log::warn!("{error}"),
    }
}

struct Image {
    cursor: bool,
    window: Option<WindowMapping>,
    target: GlesTexture,
    elements: Vec<SceneElement<GlesRenderer>>,
    mapping: Option<GlesMapping>,
}

struct CaptureScene {
    configuration: OutputConfiguration,
    window: Option<WindowMapping>,
    cursor: bool,
}

pub struct OutputCapture {
    requests: Vec<Copy>,
    images: Vec<Image>,
    failure: Option<String>,
}

struct Copy {
    request: CaptureRequest,
    dma: Option<Dmabuf>,
    failure: Option<String>,
}

pub(super) fn probe(renderer: &mut GlesRenderer) -> io::Result<()> {
    if !renderer.capabilities().contains(&Capability::ExportFence) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "capture requires asynchronous GPU fences",
        ));
    }
    let mut check = || -> Result<(), smithay::backend::renderer::gles::GlesError> {
        let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Argb8888, (1, 1).into())?;
        let target = renderer.bind(&mut texture)?;
        let mapping = renderer.copy_framebuffer(
            &target,
            Rectangle::from_size((1, 1).into()),
            Fourcc::Argb8888,
        )?;
        renderer.map_texture(&mapping)?;
        Ok(())
    };
    check().map_err(|error| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("ARGB8888 capture readback unavailable: {error}"),
        )
    })
}

impl OutputCapture {
    pub fn prepare(
        server: &mut WaylandServer,
        renderer: &mut GlesRenderer,
        clear: Color32F,
        cursor: Option<&SceneElement<GlesRenderer>>,
        sync: &mut SyncPoint,
    ) -> Option<Self> {
        let requests = server.take_output_captures();
        if requests.is_empty() {
            return None;
        }
        server.check_capture_renderer(renderer.context_id().erased());
        let mut capture = Self {
            requests: requests
                .into_iter()
                .map(|request| Copy {
                    dma: request.dmabuf(),
                    request,
                    failure: None,
                })
                .collect(),
            images: Vec::new(),
            failure: None,
        };
        for index in 0..capture.requests.len() {
            let request = &capture.requests[index].request;
            let paint_cursor = request.paint_cursor();
            let window = request.window().cloned();
            let configuration = request.configuration();
            if capture
                .images
                .iter()
                .any(|image| image.cursor == paint_cursor && image.window == window)
            {
                continue;
            }
            let result = capture.render_image(
                server,
                renderer,
                clear,
                CaptureScene {
                    configuration,
                    window,
                    cursor: paint_cursor,
                },
                cursor,
                sync,
            );
            if let Err(error) = result {
                capture.failure = Some(error);
                break;
            }
        }
        if capture.failure.is_none() {
            for copy in &mut capture.requests {
                if copy.request.failed() {
                    continue;
                }
                let Some(dma) = &mut copy.dma else {
                    continue;
                };
                let image = capture
                    .images
                    .iter()
                    .find(|image| {
                        image.cursor == copy.request.paint_cursor()
                            && image.window.as_ref() == copy.request.window()
                    })
                    .unwrap();
                if let Err(error) =
                    dmabuf::copy(renderer, dma, &image.target, copy.request.region(), sync)
                {
                    copy.failure = Some(error);
                }
            }
        }
        Some(capture)
    }

    fn render_image(
        &mut self,
        server: &WaylandServer,
        renderer: &mut GlesRenderer,
        clear: Color32F,
        scene: CaptureScene,
        cursor: Option<&SceneElement<GlesRenderer>>,
        sync: &mut SyncPoint,
    ) -> Result<(), String> {
        let CaptureScene {
            configuration,
            window,
            cursor: paint_cursor,
        } = scene;
        let elements = if let Some(window) = &window {
            server.window_capture_elements(renderer, window, configuration, paint_cursor)
        } else {
            server.scene_render_elements_with_cursor(
                renderer,
                configuration.location,
                configuration.scale.into(),
                paint_cursor,
            )
        }
        .map_err(|error| error.to_string())?;
        let cursor_offset = if let Some(window) = &window {
            server.window_capture_cursor_offset(window, configuration)
        } else {
            Some((0, 0).into())
        };
        let clear = if window.is_some() {
            Color32F::TRANSPARENT
        } else {
            clear
        };
        let target = renderer
            .create_buffer(
                Fourcc::Argb8888,
                (configuration.size.w, configuration.size.h).into(),
            )
            .map_err(|error| error.to_string())?;
        self.images.push(Image {
            cursor: paint_cursor,
            window,
            target,
            elements,
            mapping: None,
        });
        let image = self.images.last_mut().unwrap();
        let mut target = renderer
            .bind(&mut image.target)
            .map_err(|error| error.to_string())?;
        let mut composition = OutputCompositor::new(OutputGeometry {
            size: configuration.size,
            scale: configuration.scale.into(),
            transform: Transform::Normal,
        });
        let mut elements: Vec<_> = image
            .elements
            .iter()
            .map(|element| RelocateRenderElement::from_element(element, (0, 0), Relocate::Relative))
            .collect();
        if paint_cursor
            && let Some(cursor) = cursor
            && let Some(offset) = cursor_offset
        {
            elements.insert(
                0,
                RelocateRenderElement::from_element(cursor, offset, Relocate::Relative),
            );
        }
        match composition.render(renderer, &mut target, 0, &elements, clear) {
            Ok(rendered) => *sync = rendered.sync,
            Err(error) => {
                if let smithay::backend::renderer::damage::Error::RenderingAborted {
                    sync: completion,
                    ..
                } = &error
                {
                    *sync = completion.clone();
                }
                return Err(error.to_string());
            }
        }
        if self.requests.iter().any(|copy| {
            copy.dma.is_none()
                && copy.request.paint_cursor() == paint_cursor
                && copy.request.window() == image.window.as_ref()
        }) {
            image.mapping = Some(
                renderer
                    .copy_framebuffer(
                        &target,
                        Rectangle::from_size((configuration.size.w, configuration.size.h).into()),
                        Fourcc::Argb8888,
                    )
                    .map_err(|error| error.to_string())?,
            );
            *sync = renderer.submit().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Capture pixels are complete; sampled client buffers can retire.
    pub fn gpu_ready(&mut self) {
        for image in &mut self.images {
            image.elements.clear();
        }
    }

    /// Requires GPU completion. Image-copy capture additionally requires the
    /// scene's actual presentation timestamp; screencopy accepts copy completion time.
    pub fn completed(
        self,
        server: &mut WaylandServer,
        renderer: &mut GlesRenderer,
        stamp: Duration,
    ) -> Option<String> {
        if let Some(error) = self.failure {
            for copy in self.requests {
                copy.request.fail(CaptureFailureReason::Unknown);
            }
            return Some(error);
        }
        let mappings: Vec<_> = self
            .images
            .iter()
            .filter_map(|image| {
                let mapping = image.mapping.as_ref()?;
                Some((
                    image.cursor,
                    image.window.as_ref(),
                    Transform::Normal,
                    renderer
                        .map_texture(mapping)
                        .map_err(|error| error.to_string()),
                ))
            })
            .collect();
        let mut failure = None;
        for copy in self.requests {
            let request = copy.request;
            if request.failed() {
                continue;
            }
            if let Some(error) = copy.failure {
                request.fail(CaptureFailureReason::Unknown);
                failure.get_or_insert(error);
                continue;
            }
            if copy.dma.is_some() {
                server.complete_output_capture_gpu(request, stamp);
                continue;
            }
            let (_, _, transform, pixels) = mappings
                .iter()
                .find(|(cursor, window, _, _)| {
                    *cursor == request.paint_cursor() && *window == request.window()
                })
                .unwrap();
            match pixels {
                Ok(pixels) => {
                    if let Err(error) =
                        server.complete_output_capture(request, pixels, *transform, stamp)
                    {
                        failure.get_or_insert_with(|| error.to_string());
                    }
                }
                Err(error) => {
                    request.fail(CaptureFailureReason::Unknown);
                    failure.get_or_insert_with(|| error.clone());
                }
            }
        }
        failure
    }

    pub fn unavailable(self) {
        for copy in self.requests {
            copy.request.fail(CaptureFailureReason::Unknown);
        }
    }
}
