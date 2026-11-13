use std::{io, time::Duration};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, ExportMem, Offscreen,
            gles::{Capability, GlesMapping, GlesRenderer, GlesTexture},
            sync::SyncPoint,
        },
    },
    utils::{Rectangle, Transform},
    wayland::image_copy_capture::CaptureFailureReason,
};

use crate::{
    composition::{OutputCompositor, OutputGeometry},
    wayland::{CaptureRequest, SceneElement, WaylandServer},
};

struct Image {
    cursor: bool,
    target: GlesTexture,
    elements: Vec<SceneElement<GlesRenderer>>,
    mapping: Option<GlesMapping>,
}

pub struct CaptureReadback {
    requests: Vec<CaptureRequest>,
    images: Vec<Image>,
    failure: Option<String>,
    configuration: crate::wayland::OutputConfiguration,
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

impl CaptureReadback {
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
        let configuration = requests[0].configuration();
        let mut capture = Self {
            requests,
            images: Vec::new(),
            failure: None,
            configuration,
        };
        for paint_cursor in [false, true] {
            if !capture
                .requests
                .iter()
                .any(|request| request.paint_cursor() == paint_cursor)
            {
                continue;
            }
            let result = capture.render_image(server, renderer, clear, paint_cursor, cursor, sync);
            if let Err(error) = result {
                capture.failure = Some(error);
                break;
            }
        }
        Some(capture)
    }

    fn render_image(
        &mut self,
        server: &WaylandServer,
        renderer: &mut GlesRenderer,
        clear: Color32F,
        paint_cursor: bool,
        cursor: Option<&SceneElement<GlesRenderer>>,
        sync: &mut SyncPoint,
    ) -> Result<(), String> {
        let configuration = self.configuration;
        let elements = server
            .scene_render_elements_with_cursor(
                renderer,
                configuration.location,
                configuration.scale.into(),
                paint_cursor,
            )
            .map_err(|error| error.to_string())?;
        let target = renderer
            .create_buffer(
                Fourcc::Argb8888,
                (configuration.size.w, configuration.size.h).into(),
            )
            .map_err(|error| error.to_string())?;
        self.images.push(Image {
            cursor: paint_cursor,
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
        let mut elements: Vec<_> = image.elements.iter().collect();
        if paint_cursor && let Some(cursor) = cursor {
            elements.insert(0, cursor);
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
        Ok(())
    }

    /// The readback now owns its pixels; sampled client buffers can retire.
    pub fn gpu_ready(&mut self) {
        for image in &mut self.images {
            image.elements.clear();
        }
    }

    /// Requires GPU completion. Image-copy capture additionally requires the
    /// scene's actual presentation timestamp; screencopy accepts readback time.
    pub fn completed(
        self,
        server: &mut WaylandServer,
        renderer: &mut GlesRenderer,
        stamp: Duration,
    ) -> Option<String> {
        if let Some(error) = self.failure {
            for request in self.requests {
                request.fail(CaptureFailureReason::Unknown);
            }
            return Some(error);
        }
        let mappings: Vec<_> = self
            .images
            .iter()
            .map(|image| {
                let mapping = image.mapping.as_ref().unwrap();
                (
                    image.cursor,
                    Transform::Normal,
                    renderer
                        .map_texture(mapping)
                        .map_err(|error| error.to_string()),
                )
            })
            .collect();
        let mut failure = None;
        for request in self.requests {
            if request.failed() {
                continue;
            }
            let (_, transform, pixels) = mappings
                .iter()
                .find(|(cursor, _, _)| *cursor == request.paint_cursor())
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
        for request in self.requests {
            request.fail(CaptureFailureReason::Unknown);
        }
    }
}
