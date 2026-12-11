use std::{fmt, io};

use smithay::{
    backend::{
        allocator::{
            Allocator, Fourcc, Modifier,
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

/// One device's context and output allocator. Creating it never requests DRM
/// master or changes KMS state; the direct-output owner manages presentation.
#[derive(Debug)]
pub struct DeviceRenderer {
    renderer: GlesRenderer,
    allocator: DeviceAllocator,
    node: DrmNode,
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
        let node = DrmNode::from_file(&device).map_err(DeviceRendererError::Node)?;
        if !matches!(node.ty(), NodeType::Primary | NodeType::Render) {
            return Err(DeviceRendererError::UnsupportedNode(node.ty()));
        }
        let (renderer, gbm) =
            GlesRenderer::from_gbm_fd(device.clone()).map_err(DeviceRendererError::Renderer)?;
        let allocator = DeviceAllocator {
            allocator: GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT),
            device,
        };
        Ok(Self {
            renderer,
            allocator,
            node,
        })
    }

    pub fn node(&self) -> DrmNode {
        self.node
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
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
