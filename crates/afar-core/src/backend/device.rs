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

/// Every allocated GBM buffer keeps its device lease, including buffers that
/// outlive the allocator or renderer during frame retirement.
#[derive(Debug, Clone)]
pub struct DeviceAllocator {
    allocator: GbmAllocator<DeviceFd>,
    device: DeviceFd,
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
            let same_gpu = render_node.major() == scanout_node.major()
                && render_node.minor() % 128 == scanout_node.minor() % 128;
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
                };
                let transfer_allocator = DeviceAllocator {
                    allocator: GbmAllocator::new(
                        render_gbm,
                        GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR,
                    ),
                    device: render_fd,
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
        self.allocator
            .create_buffer(width, height, format, modifiers)
            .map(|buffer| buffer.with_owner(self.device.clone()))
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
