use std::{fs::OpenOptions, io};

use smithay::{
    backend::{
        allocator::{
            Allocator, Buffer as _, Fourcc, Modifier,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBufferFlags},
        },
        egl::EGLDevice,
        renderer::{
            Bind, Color32F, ExportMem, Frame, ImportDma, Offscreen, Renderer,
            element::{Id, Kind, texture::TextureRenderElement},
            gles::{Capability, GlesRenderer, GlesTexture},
            sync::SyncPoint,
        },
    },
    reexports::gbm::Device,
    utils::{Physical, Rectangle, Transform},
};

use crate::{
    composition::{OutputCompositor, OutputGeometry},
    wayland::CaptureDmabufCapabilities,
};

impl CaptureDmabufCapabilities {
    /// Probe allocation, destination binding and GPU copy before advertising capture DMA-BUFs.
    pub fn from_renderer(renderer: &mut GlesRenderer) -> io::Result<Self> {
        let mut probe = || -> io::Result<Self> {
            if !renderer.capabilities().contains(&Capability::ExportFence) {
                return Err(io::Error::other("capture requires asynchronous GPU fences"));
            }
            let formats =
                <GlesRenderer as Bind<Dmabuf>>::supported_formats(renderer).ok_or_else(|| {
                    io::Error::other("renderer does not report capture target formats")
                })?;
            let mut modifiers: Vec<_> = formats
                .iter()
                .filter(|format| {
                    format.code == Fourcc::Argb8888 && renderer.has_dmabuf_format(**format)
                })
                .map(|format| format.modifier)
                .collect();
            if modifiers.is_empty() {
                return Err(io::Error::other(
                    "renderer has no ARGB8888 modifier for sampling and writing",
                ));
            }
            // wlr-screencopy cannot negotiate modifiers; prefer its linear target.
            if modifiers.contains(&Modifier::Linear) {
                modifiers = vec![Modifier::Linear];
            }
            let node = EGLDevice::device_for_display(renderer.egl_context().display())
                .and_then(|device| device.try_get_render_node())
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("capture renderer has no render node"))?;
            let path = node
                .dev_path()
                .ok_or_else(|| io::Error::other("capture render node has no path"))?;
            let device = Device::new(OpenOptions::new().read(true).write(true).open(path)?)
                .map_err(io::Error::other)?;
            let mut allocator = GbmAllocator::new(device, GbmBufferFlags::RENDERING);
            let buffer = allocator
                .create_buffer(2, 2, Fourcc::Argb8888, &modifiers)
                .map_err(io::Error::other)?;
            let mut dma = buffer.export().map_err(io::Error::other)?;
            let format = dma.format();
            if format.code != Fourcc::Argb8888 || !modifiers.contains(&format.modifier) {
                return Err(io::Error::other(
                    "allocator did not produce an advertised capture format",
                ));
            }
            let mut image: GlesTexture = renderer
                .create_buffer(Fourcc::Argb8888, (2, 2).into())
                .map_err(io::Error::other)?;
            let expected = [0xffff0000u32, 0xff00ff00, 0xff0000ff, 0xffffffff];
            {
                let mut target = renderer.bind(&mut image).map_err(io::Error::other)?;
                let mut frame = renderer
                    .render(&mut target, (2, 2).into(), Transform::Normal)
                    .map_err(io::Error::other)?;
                for (index, pixel) in expected.into_iter().enumerate() {
                    frame
                        .clear(
                            Color32F::new(
                                ((pixel >> 16) & 255) as f32 / 255.,
                                ((pixel >> 8) & 255) as f32 / 255.,
                                (pixel & 255) as f32 / 255.,
                                1.,
                            ),
                            &[Rectangle::new(
                                ((index % 2) as i32, (index / 2) as i32).into(),
                                (1, 1).into(),
                            )],
                        )
                        .map_err(io::Error::other)?;
                }
                frame
                    .finish()
                    .map_err(io::Error::other)?
                    .wait()
                    .map_err(io::Error::other)?;
            }
            let mut sync = SyncPoint::signaled();
            let copied = copy(
                renderer,
                &mut dma,
                &image,
                Rectangle::from_size((2, 2).into()),
                &mut sync,
            );
            sync.wait().map_err(io::Error::other)?;
            copied.map_err(io::Error::other)?;
            let target = renderer.bind(&mut dma).map_err(io::Error::other)?;
            let mapping = renderer
                .copy_framebuffer(
                    &target,
                    Rectangle::from_size((2, 2).into()),
                    Fourcc::Argb8888,
                )
                .map_err(io::Error::other)?;
            let pixels = renderer.map_texture(&mapping).map_err(io::Error::other)?;
            if pixels
                != expected
                    .into_iter()
                    .flat_map(u32::to_ne_bytes)
                    .collect::<Vec<_>>()
            {
                return Err(io::Error::other(
                    "DMA-BUF capture probe produced incorrect pixels or orientation",
                ));
            }
            Ok(Self {
                context: renderer.context_id().erased(),
                node,
                format,
                allocator: std::rc::Rc::new(std::cell::RefCell::new(allocator)),
            })
        };
        probe().map_err(|error| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("DMA-BUF capture unavailable: {error}"),
            )
        })
    }
}

pub(super) fn copy(
    renderer: &mut GlesRenderer,
    destination: &mut Dmabuf,
    source: &GlesTexture,
    region: Rectangle<i32, Physical>,
    sync: &mut SyncPoint,
) -> Result<(), String> {
    let element = TextureRenderElement::from_static_texture(
        Id::new(),
        renderer.context_id(),
        (0., 0.),
        source.clone(),
        1,
        Transform::Normal,
        None,
        Some(region.to_f64().to_logical(1.)),
        Some(region.size.to_logical(1)),
        None,
        Kind::Unspecified,
    );
    let mut target = renderer
        .bind(destination)
        .map_err(|error| error.to_string())?;
    let mut composition = OutputCompositor::new(OutputGeometry {
        size: region.size,
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    match composition.render(renderer, &mut target, 0, &[element], Color32F::TRANSPARENT) {
        Ok(rendered) => {
            *sync = rendered.sync;
            Ok(())
        }
        Err(error) => {
            if let smithay::backend::renderer::damage::Error::RenderingAborted {
                sync: completion,
                ..
            } = &error
            {
                *sync = completion.clone();
            }
            Err(error.to_string())
        }
    }
}
