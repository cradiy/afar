use std::{fmt, io};

use smithay::{
    backend::{
        allocator::{
            Allocator, Fourcc, Modifier,
            format::FormatSet,
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags},
        },
        drm::{CreateDrmNodeError, DrmNode, NodeType},
        renderer::gles::{GbmRendererError, GlesRenderer},
    },
    utils::DeviceFd,
};

#[derive(Debug)]
pub enum DeviceRendererError {
    Node(CreateDrmNodeError),
    UnsupportedNode(NodeType),
    Renderer(GbmRendererError),
}

impl fmt::Display for DeviceRendererError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(error) => write!(f, "invalid graphics device: {error}"),
            Self::UnsupportedNode(node) => write!(f, "unsupported graphics node type: {node:?}"),
            Self::Renderer(error) => write!(f, "failed to initialize device renderer: {error}"),
        }
    }
}

impl std::error::Error for DeviceRendererError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Node(error) => Some(error),
            Self::Renderer(error) => Some(error),
            Self::UnsupportedNode(_) => None,
        }
    }
}

#[derive(Debug)]
struct CrossGpuTarget {
    blitter: GlesRenderer,
    transfer_allocator: DeviceAllocator,
    scanout_node: DrmNode,
}

/// One render context and scanout output allocator. In single-GPU sessions both
/// live on the KMS device; in cross-GPU sessions (`render_node != scanout_node`)
/// scene rendering runs on the render GPU and `GbmOutput` transfers finished
/// frames to the scanout GPU's blitter and swapchain.
#[derive(Debug)]
pub struct DeviceRenderer {
    renderer: GlesRenderer,
    allocator: DeviceAllocator,
    node: DrmNode,
    cross_gpu: Option<CrossGpuTarget>,
}

/// Allocation path for transfer buffers rendered on one GPU and consumed by
/// another. Drivers without EGL-linear rendering support still allocate
/// renderable buffers without explicit modifiers; the exported modifier must
/// then come from GBM instead of being forced to `Invalid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllocatorKind {
    Modifiers,
    LegacyRenderable,
}

/// Every allocated GBM buffer keeps its device lease, including buffers that
/// outlive the allocator or renderer during frame retirement.
#[derive(Debug, Clone)]
pub struct DeviceAllocator {
    allocator: GbmAllocator<DeviceFd>,
    device: DeviceFd,
    kind: AllocatorKind,
}

impl DeviceRenderer {
    pub fn new(device: DeviceFd) -> Result<Self, DeviceRendererError> {
        Self::new_with_render_node(device, None)
    }

    /// Creates a renderer bound to `scanout_device` for KMS output allocation,
    /// optionally using a separate `render_device` for primary GLES rendering
    /// and Wayland DMA-BUF `main_device` advertisement.
    pub fn new_with_render_node(
        scanout_device: DeviceFd,
        render_device: Option<DeviceFd>,
    ) -> Result<Self, DeviceRendererError> {
        let scanout_node = DrmNode::from_file(&scanout_device).map_err(DeviceRendererError::Node)?;
        if !matches!(scanout_node.ty(), NodeType::Primary | NodeType::Render) {
            return Err(DeviceRendererError::UnsupportedNode(scanout_node.ty()));
        }

        if let Some(render_fd) = render_device {
            let render_node = DrmNode::from_file(&render_fd).map_err(DeviceRendererError::Node)?;
            if !matches!(render_node.ty(), NodeType::Primary | NodeType::Render) {
                return Err(DeviceRendererError::UnsupportedNode(render_node.ty()));
            }
            let same_gpu = super::gpu::same_drm_device(render_node, scanout_node);
            if !same_gpu {
                let (renderer, render_gbm) = GlesRenderer::from_gbm_fd(render_fd.clone())
                    .map_err(DeviceRendererError::Renderer)?;
                let (blitter, scanout_gbm) = GlesRenderer::from_gbm_fd(scanout_device.clone())
                    .map_err(DeviceRendererError::Renderer)?;
                let allocator = DeviceAllocator {
                    allocator: GbmAllocator::new(
                        scanout_gbm,
                        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
                    ),
                    device: scanout_device,
                    kind: AllocatorKind::Modifiers,
                };
                let linear_renderable =
                    [Fourcc::Argb8888, Fourcc::Xrgb8888]
                        .into_iter()
                        .any(|code| {
                            renderer
                                .egl_context()
                                .display()
                                .dmabuf_render_formats()
                                .contains(&smithay::backend::allocator::Format {
                                    code,
                                    modifier: Modifier::Linear,
                                })
                        });
                let kind = if linear_renderable {
                    AllocatorKind::Modifiers
                } else {
                    AllocatorKind::LegacyRenderable
                };
                let transfer_allocator = DeviceAllocator {
                    allocator: GbmAllocator::new(render_gbm, GbmBufferFlags::RENDERING),
                    device: render_fd,
                    kind,
                };
                return Ok(Self {
                    renderer,
                    allocator,
                    node: render_node,
                    cross_gpu: Some(CrossGpuTarget {
                        blitter,
                        transfer_allocator,
                        scanout_node,
                    }),
                });
            }
        }

        let (renderer, gbm) =
            GlesRenderer::from_gbm_fd(scanout_device.clone()).map_err(DeviceRendererError::Renderer)?;
        let allocator = DeviceAllocator {
            allocator: GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT),
            device: scanout_device,
            kind: AllocatorKind::Modifiers,
        };
        Ok(Self {
            renderer,
            allocator,
            node: scanout_node,
            cross_gpu: None,
        })
    }

    pub fn node(&self) -> DrmNode {
        self.node
    }

    pub fn scanout_node(&self) -> DrmNode {
        self.cross_gpu
            .as_ref()
            .map_or(self.node, |cross| cross.scanout_node)
    }

    pub fn is_cross_gpu(&self) -> bool {
        self.cross_gpu.is_some()
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub(super) fn scanout_render_formats(&self) -> FormatSet {
        match &self.cross_gpu {
            Some(cross) => cross
                .blitter
                .egl_context()
                .display()
                .dmabuf_render_formats()
                .clone(),
            None => self
                .renderer
                .egl_context()
                .display()
                .dmabuf_render_formats()
                .clone(),
        }
    }

    pub(super) fn scanout_import_formats(&self) -> Option<FormatSet> {
        use smithay::backend::renderer::ImportDma as _;
        self.cross_gpu
            .as_ref()
            .map(|cross| cross.blitter.dmabuf_formats())
    }

    pub(super) fn transfer_allocator(&self) -> Option<&DeviceAllocator> {
        self.cross_gpu
            .as_ref()
            .map(|cross| &cross.transfer_allocator)
    }

    pub(super) fn render_and_blitter_mut(
        &mut self,
    ) -> Option<(&mut GlesRenderer, &mut GlesRenderer)> {
        let blitter = &mut self.cross_gpu.as_mut()?.blitter;
        Some((&mut self.renderer, blitter))
    }

    pub fn dmabuf_capabilities(&mut self) -> io::Result<crate::wayland::DmabufCapabilities> {
        // The GBM fd owns the device identity. EGL device enumeration may still
        // describe the previous card after DRM unregister and re-enumeration.
        let node = self
            .node
            .node_with_type(NodeType::Render)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "GBM device has no render node")
            })?
            .map_err(io::Error::other)?;
        crate::wayland::DmabufCapabilities::from_renderer(self.renderer(), node)
    }

    pub fn explicit_sync_capabilities(
        &mut self,
    ) -> io::Result<crate::wayland::ExplicitSyncCapabilities> {
        explicit_sync_for_node(self.dmabuf_capabilities()?.device())
    }

    pub fn allocator(&mut self) -> &mut DeviceAllocator {
        &mut self.allocator
    }
}

impl Allocator for DeviceAllocator {
    type Buffer = GbmBuffer;
    type Error = io::Error;

    fn create_buffer(
        &mut self,
        width: u32,
        height: u32,
        format: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<GbmBuffer> {
        match self.kind {
            AllocatorKind::Modifiers => self
                .allocator
                .create_buffer(width, height, format, modifiers)
                .map(|buffer| buffer.with_owner(self.device.clone())),
            AllocatorKind::LegacyRenderable => self
                .allocator
                .as_ref()
                .create_buffer_object::<()>(width, height, format, GbmBufferFlags::RENDERING)
                .map(|buffer| {
                    // Keep the driver-selected modifier: EGL must import the
                    // exported DMA-BUF with the same layout it rendered to.
                    GbmBuffer::from_bo(buffer, false).with_owner(self.device.clone())
                }),
        }
    }
}

impl DeviceAllocator {
    pub(super) fn device(&self) -> &DeviceFd {
        &self.device
    }

    pub(super) fn gbm(&self) -> &smithay::reexports::gbm::Device<DeviceFd> {
        self.allocator.as_ref()
    }
}

pub(super) fn dmabuf_capabilities(
    renderer: &mut GlesRenderer,
) -> io::Result<crate::wayland::DmabufCapabilities> {
    let node =
        smithay::backend::egl::EGLDevice::device_for_display(renderer.egl_context().display())
            .and_then(|device| device.try_get_render_node())
            .map_err(io::Error::other)?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "EGL renderer has no render node",
                )
            })?;
    crate::wayland::DmabufCapabilities::from_renderer(renderer, node)
}

pub(super) fn explicit_sync_capabilities(
    renderer: &mut GlesRenderer,
) -> io::Result<crate::wayland::ExplicitSyncCapabilities> {
    explicit_sync_for_node(dmabuf_capabilities(renderer)?.device())
}

fn explicit_sync_for_node(node: DrmNode) -> io::Result<crate::wayland::ExplicitSyncCapabilities> {
    use smithay::backend::drm::DrmDeviceFd;
    let path = node.dev_path().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "renderer render node has no path")
    })?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    crate::wayland::ExplicitSyncCapabilities::from_device(DrmDeviceFd::new(DeviceFd::from(
        std::os::fd::OwnedFd::from(file),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::{
        allocator::{Buffer as _, dmabuf::AsDmabuf},
        renderer::{
            Bind, Color32F, ExportMem, Frame, ImportDma, ImportMem, Renderer, TextureMapping,
        },
    };
    use smithay::utils::{Rectangle, Size, Transform};

    #[test]
    #[ignore = "requires AFAR_SCANOUT_RENDER_NODE and AFAR_RENDER_NODE; runs headless cross-GPU allocation and EGL bind without DRM master"]
    fn cross_gpu_transfer_buffer_allocates_and_binds_on_render_gpu() {
        let scanout_path = std::env::var("AFAR_SCANOUT_RENDER_NODE")
            .expect("AFAR_SCANOUT_RENDER_NODE must be set");
        let render_path =
            std::env::var("AFAR_RENDER_NODE").expect("AFAR_RENDER_NODE must be set");
        let open = |path: &str| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap_or_else(|err| panic!("failed to open {path}: {err}"));
            DeviceFd::from(std::os::fd::OwnedFd::from(file))
        };
        let mut graphics =
            DeviceRenderer::new_with_render_node(open(&scanout_path), Some(open(&render_path)))
                .expect("cross-GPU DeviceRenderer initialization failed");
        assert!(graphics.is_cross_gpu());

        let render_formats = graphics
            .renderer()
            .egl_context()
            .display()
            .dmabuf_render_formats()
            .clone();
        let scanout_import = graphics.scanout_import_formats();
        let (code, modifiers) =
            super::super::gbm::select_transfer_format(&render_formats, scanout_import.as_ref());
        let mut transfer_allocator = graphics.transfer_allocator().unwrap().clone();
        let buffer = transfer_allocator
            .create_buffer(64, 64, code, &modifiers)
            .expect("cross-GPU transfer buffer allocation failed");
        assert_eq!(buffer.size(), (64, 64).into());
        let mut transfer_dmabuf = buffer.export().expect("transfer buffer DMA-BUF export failed");
        assert_ne!(
            transfer_dmabuf.format().modifier,
            Modifier::Invalid,
            "exported transfer DMA-BUF must retain a real driver modifier"
        );

        let (renderer, blitter) = graphics.render_and_blitter_mut().unwrap();
        let mut target = renderer
            .bind(&mut transfer_dmabuf)
            .expect("render GPU failed to bind exported transfer DMA-BUF");
        let mut frame = renderer
            .render(&mut target, (64, 64).into(), Transform::Normal)
            .expect("render GPU failed to start frame");
        frame
            .clear(
                Color32F::new(0.25, 0.5, 0.75, 1.0),
                &[Rectangle::from_size((64, 64).into())],
            )
            .expect("render GPU clear failed");
        let sync = frame.finish().expect("render GPU frame finish failed");
        drop(target);

        // Verify scanout GPU can consume the frame via direct DMA-BUF import or CPU copy fallback.
        if blitter.import_dmabuf(&transfer_dmabuf, None).is_err() {
            let _ = sync.wait();
            let bound = renderer
                .bind(&mut transfer_dmabuf)
                .expect("render GPU rebind for CPU fallback failed");
            let mapping = renderer
                .copy_framebuffer(
                    &bound,
                    Rectangle::from_size(Size::from((64, 64))),
                    Fourcc::Abgr8888,
                )
                .expect("copy_framebuffer failed");
            let pixels = renderer.map_texture(&mapping).expect("map_texture failed");
            let _tex = blitter
                .import_memory(pixels, mapping.format(), (64, 64).into(), false)
                .expect("blitter import_memory failed");
        }
    }
}