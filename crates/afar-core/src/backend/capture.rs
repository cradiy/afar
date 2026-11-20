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
    utils::{Physical, Rectangle, Transform},
    wayland::image_copy_capture::CaptureFailureReason,
};

use crate::{
    composition::{OutputCompositor, OutputGeometry},
    wayland::{
        CaptureContent, CaptureRequest, OutputConfiguration, SceneElement, ShmReadback,
        WaylandServer, WindowCaptureScenes,
    },
};

mod dmabuf;

pub(super) fn enable_dma(renderer: &mut GlesRenderer, server: &mut WaylandServer) {
    match crate::wayland::CaptureDmabufCapabilities::from_renderer(renderer) {
        Ok(capabilities) => server.enable_capture_dmabuf(capabilities),
        Err(error) => log::warn!("{error}"),
    }
}

struct Image {
    content: CaptureContent,
    target: GlesTexture,
    elements: Vec<SceneElement<GlesRenderer>>,
    mapping: Option<(Rectangle<i32, Physical>, GlesMapping)>,
}

struct CaptureScene {
    configuration: OutputConfiguration,
    content: CaptureContent,
    window_elements: Option<Vec<SceneElement<GlesRenderer>>>,
}
/// Cursor pixels imported at a fixed physical origin for one composed frame.
pub struct CursorCapture {
    elements: Vec<SceneElement<GlesRenderer>>,
    bounds: Rectangle<i32, smithay::utils::Physical>,
}
pub struct CursorScene<'a> {
    pub named: Option<&'a SceneElement<GlesRenderer>>,
    pub tablets: &'a [SceneElement<GlesRenderer>],
    pub image: Option<CursorCapture>,
}

pub struct OutputCapture {
    output: smithay::output::WeakOutput,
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
    #[cfg(test)]
    pub(crate) fn shm_readback_regions(&self) -> impl Iterator<Item = Rectangle<i32, Physical>> {
        self.images
            .iter()
            .filter_map(|image| image.mapping.as_ref().map(|(bounds, _)| *bounds))
    }

    /// Import an isolated cursor image before deciding whether the output needs repainting.
    pub fn prepare_cursor(
        server: &mut WaylandServer,
        identity: &smithay::output::WeakOutput,
        renderer: &mut GlesRenderer,
        named: Option<&SceneElement<GlesRenderer>>,
    ) -> Result<Option<CursorCapture>, smithay::backend::renderer::gles::GlesError> {
        if !server.has_cursor_captures(identity) {
            return Ok(None);
        }
        let mut elements = server.cursor_capture_elements(renderer, identity)?;
        let configuration = server
            .outputs()
            .find_map(|(output, configuration)| (output == identity).then_some(configuration))
            .expect("capture has a registered output");
        let hotspot =
            if let crate::wayland::CursorImage::Surface { hotspot, .. } = server.cursor_image() {
                hotspot.to_physical(configuration.scale).to_i32_round()
            } else if let Some(SceneElement::Cursor(cursor)) = named {
                let position = server
                    .cursor_position()
                    .expect("a rendered cursor has a pointer position");
                let hotspot = ((position - configuration.location.to_f64())
                    .to_physical(configuration.scale)
                    - cursor.location())
                .to_i32_round();
                elements.push(SceneElement::Cursor(cursor.relocated((0., 0.))));
                hotspot
            } else {
                (0, 0).into()
            };
        server.update_capture_cursor(identity, elements.iter(), hotspot);
        Ok(server
            .capture_cursor_bounds(identity)
            .map(|bounds| CursorCapture { elements, bounds }))
    }

    pub fn prepare(
        server: &mut WaylandServer,
        identity: &smithay::output::WeakOutput,
        renderer: &mut GlesRenderer,
        clear: Color32F,
        mut windows: WindowCaptureScenes,
        mut cursor_scene: CursorScene<'_>,
        sync: &mut SyncPoint,
    ) -> Option<Self> {
        let requests = server.take_output_captures(identity);
        if requests.is_empty() {
            return None;
        }
        server.check_capture_renderer(renderer.context_id().erased());
        let mut capture = Self {
            output: identity.clone(),
            requests: requests
                .into_iter()
                .map(|request| {
                    let allocation = if let CaptureRequest::Export(export) = &request {
                        export
                            .allocate(server)
                            .map(Some)
                            .map_err(|error| error.to_string())
                    } else {
                        Ok(request.dmabuf())
                    };
                    let (dma, failure) = match allocation {
                        Ok(dma) => (dma, None),
                        Err(error) => (
                            None,
                            Some(format!("DMA-BUF export allocation failed: {error}")),
                        ),
                    };
                    Copy {
                        dma,
                        request,
                        failure,
                    }
                })
                .collect(),
            images: Vec::new(),
            failure: None,
        };
        for index in 0..capture.requests.len() {
            if capture.requests[index].failure.is_some() || capture.requests[index].request.failed()
            {
                continue;
            }
            let request = &capture.requests[index].request;
            let content = request.content();
            let configuration = request.configuration();
            if capture.images.iter().any(|image| image.content == content) {
                continue;
            }
            let window_elements = request
                .window()
                .filter(|_| !request.paint_cursor())
                .map(|window| windows.take(window));
            let result = capture.render_image(
                server,
                renderer,
                clear,
                CaptureScene {
                    configuration,
                    content,
                    window_elements,
                },
                &mut cursor_scene,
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
                    .find(|image| image.content == copy.request.content())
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
        cursor_scene: &mut CursorScene<'_>,
        sync: &mut SyncPoint,
    ) -> Result<(), String> {
        let CaptureScene {
            configuration,
            content,
            window_elements,
        } = scene;
        let (window, paint_cursor) = match &content {
            CaptureContent::Scene { window, cursor } => (window.as_ref(), *cursor),
            CaptureContent::Cursor => (None, false),
        };
        let cursor_only = matches!(content, CaptureContent::Cursor);
        let whole_scene = window.is_none();
        let elements = if cursor_only {
            std::mem::take(
                &mut cursor_scene
                    .image
                    .as_mut()
                    .expect("cursor requests use the frame's imported cursor image")
                    .elements,
            )
        } else if let Some(elements) = window_elements {
            elements
        } else if let Some(window) = window {
            server
                .window_capture_elements(renderer, window, configuration, paint_cursor)
                .map_err(|error| error.to_string())?
        } else {
            server
                .scene_render_elements_with_cursor(
                    renderer,
                    Some(&self.output),
                    configuration.location,
                    configuration.scale.into(),
                    paint_cursor,
                )
                .map_err(|error| error.to_string())?
        };
        let cursor_offset = if cursor_only {
            let bounds = cursor_scene.image.as_ref().unwrap().bounds;
            Some((-bounds.loc.x, -bounds.loc.y).into())
        } else if let Some(window) = window {
            paint_cursor
                .then(|| server.window_capture_cursor_offset(window, configuration, &self.output))
                .flatten()
        } else {
            Some((0, 0).into())
        };
        let clear = if window.is_some() || cursor_only {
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
            content,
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
            .map(|element| {
                RelocateRenderElement::from_element(
                    element,
                    if cursor_only {
                        cursor_offset.unwrap()
                    } else {
                        (0, 0).into()
                    },
                    Relocate::Relative,
                )
            })
            .collect();
        if paint_cursor && whole_scene {
            elements.splice(
                0..0,
                cursor_scene.tablets.iter().map(|cursor| {
                    RelocateRenderElement::from_element(cursor, (0, 0), Relocate::Relative)
                }),
            );
        }
        if paint_cursor
            && let Some(cursor) = cursor_scene.named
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
        let bounds = self
            .requests
            .iter()
            .filter(|copy| {
                copy.dma.is_none()
                    && copy.failure.is_none()
                    && !copy.request.failed()
                    && !matches!(copy.request, CaptureRequest::Export(_))
                    && copy.request.content() == image.content
            })
            .map(|copy| copy.request.shm_region())
            .reduce(Rectangle::merge);
        if let Some(bounds) = bounds {
            let mapping = renderer
                .copy_framebuffer(
                    &target,
                    Rectangle::new(
                        (bounds.loc.x, bounds.loc.y).into(),
                        (bounds.size.w, bounds.size.h).into(),
                    ),
                    Fourcc::Argb8888,
                )
                .map_err(|error| error.to_string())?;
            image.mapping = Some((bounds, mapping));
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
                let (bounds, mapping) = image.mapping.as_ref()?;
                Some((
                    &image.content,
                    *bounds,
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
            let request = match request {
                CaptureRequest::Export(export) => {
                    if let Err(error) = server.complete_export_capture(
                        export,
                        copy.dma.as_ref().expect("successful exports own a DMA-BUF"),
                        stamp,
                    ) {
                        failure.get_or_insert_with(|| {
                            format!("DMA-BUF export delivery failed: {error}")
                        });
                    }
                    continue;
                }
                request => request,
            };
            if copy.dma.is_some() {
                server.complete_output_capture_gpu(request, stamp);
                continue;
            }
            let (_, bounds, pixels) = mappings
                .iter()
                .find(|(content, _, _)| **content == request.content())
                .unwrap();
            match pixels {
                Ok(pixels) => {
                    let readback = ShmReadback {
                        bounds: *bounds,
                        pixels,
                    };
                    if let Err(error) = server.complete_shm_capture(request, readback, stamp) {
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
