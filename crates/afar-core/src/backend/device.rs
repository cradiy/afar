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
    use crate::backend::gbm::{
        CrossGpuTransferMode, blit_texture_to_target, copy_framebuffer_to_staging,
        select_transfer_strategy,
    };
    use smithay::backend::{
        allocator::{Buffer as _, dmabuf::AsDmabuf},
        renderer::{Bind, Color32F, ExportMem, Frame, ImportDma, Renderer},
    };
    use smithay::utils::{Buffer as BufferCoord, Physical, Rectangle, Size, Transform};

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
        let strategy = select_transfer_strategy(&render_formats, scanout_import.as_ref());
        let mut transfer_allocator = graphics.transfer_allocator().unwrap().clone();
        let size: Size<i32, Physical> = (64, 48).into();
        let buffer = transfer_allocator
            .create_buffer(
                size.w as u32,
                size.h as u32,
                strategy.format,
                &strategy.modifiers,
            )
            .expect("cross-GPU transfer buffer allocation failed");
        assert_eq!(buffer.size(), (size.w, size.h).into());
        let mut transfer_dmabuf = buffer.export().expect("transfer buffer DMA-BUF export failed");
        assert_ne!(
            transfer_dmabuf.format().modifier,
            Modifier::Invalid,
            "exported transfer DMA-BUF must retain a real driver modifier"
        );

        let scanout_formats = graphics.scanout_render_formats();
        let scanout_modifiers: Vec<_> = scanout_formats
            .iter()
            .filter(|f| f.code == Fourcc::Xrgb8888 && f.modifier != Modifier::Invalid)
            .map(|f| f.modifier)
            .collect();
        let scanout_buffer = graphics
            .allocator()
            .create_buffer(
                size.w as u32,
                size.h as u32,
                Fourcc::Xrgb8888,
                &scanout_modifiers,
            )
            .expect("scanout buffer allocation failed");
        let mut scanout_dmabuf = scanout_buffer.export().expect("scanout export failed");

        let (renderer, blitter) = graphics.render_and_blitter_mut().unwrap();
        let full_physical = Rectangle::from_size(size);
        let full_buffer = Rectangle::<i32, BufferCoord>::from_size((size.w, size.h).into());

        // Frame 1: fill red background + green bottom-right quadrant.
        let mut target = renderer
            .bind(&mut transfer_dmabuf)
            .expect("render GPU failed to bind exported transfer DMA-BUF");
        let mut frame = renderer
            .render(&mut target, size, Transform::Normal)
            .expect("render GPU failed to start frame 1");
        frame
            .clear(Color32F::new(1.0, 0.0, 0.0, 1.0), &[full_physical])
            .expect("clear red failed");
        frame
            .clear(
                Color32F::new(0.0, 1.0, 0.0, 1.0),
                &[Rectangle::new((32, 24).into(), (32, 24).into())],
            )
            .expect("clear green quadrant failed");
        let sync1 = frame.finish().expect("frame 1 finish failed");

        if strategy.mode == CrossGpuTransferMode::DirectDmabuf {
            drop(target);
            let tex = blitter
                .import_dmabuf(&transfer_dmabuf, None)
                .expect("shared modifier DMA-BUF import failed");
            let mut scanout_target = blitter.bind(&mut scanout_dmabuf).unwrap();
            let blit_sync =
                blit_texture_to_target(blitter, &mut scanout_target, &tex, size, Some(&sync1))
                    .expect("direct blit failed");
            let _ = blit_sync.wait();
            target = renderer.bind(&mut transfer_dmabuf).unwrap();
        }

        // Exercise CPU staging full-frame copy (frame 1).
        let mut cpu_staging = None;
        copy_framebuffer_to_staging(
            renderer,
            &target,
            blitter,
            &mut cpu_staging,
            size,
            Transform::Normal,
            &[full_physical],
        )
        .expect("initial full CPU staging copy failed");

        // Frame 2: update two small disjoint patches (blue at top-left, white near bottom-right).
        let patch_a = Rectangle::new((4, 6).into(), (10, 8).into());
        let patch_b = Rectangle::new((40, 30).into(), (12, 10).into());
        let mut frame2 = renderer
            .render(&mut target, size, Transform::Normal)
            .expect("render GPU failed to start frame 2");
        frame2
            .clear(Color32F::new(0.0, 0.0, 1.0, 1.0), &[patch_a])
            .expect("clear patch A failed");
        frame2
            .clear(Color32F::new(1.0, 1.0, 1.0, 1.0), &[patch_b])
            .expect("clear patch B failed");
        let _sync2 = frame2.finish().expect("frame 2 finish failed");

        // Exercise incremental partial multi-rect staging copy without rebinding `target`.
        copy_framebuffer_to_staging(
            renderer,
            &target,
            blitter,
            &mut cpu_staging,
            size,
            Transform::Normal,
            &[patch_a, patch_b],
        )
        .expect("partial CPU staging copy failed");
        drop(target);

        let mut scanout_target = blitter
            .bind(&mut scanout_dmabuf)
            .expect("scanout target bind failed");
        let blit_sync = blit_texture_to_target(
            blitter,
            &mut scanout_target,
            cpu_staging.as_ref().unwrap(),
            size,
            None,
        )
        .expect("staging blit to scanout failed");
        let _ = blit_sync.wait();

        // Read back scanout target and verify exact pixel colors at 4 landmarks
        // (proving no Y-flip, no offset error, and exact partial patch blending).
        let mapping = blitter
            .copy_framebuffer(&scanout_target, full_buffer, Fourcc::Abgr8888)
            .expect("scanout readback failed");
        let pixels = blitter.map_texture(&mapping).expect("scanout map failed");
        let pixel = |x: i32, y: i32| -> [u8; 4] {
            let idx = ((y * size.w + x) * 4) as usize;
            [pixels[idx], pixels[idx + 1], pixels[idx + 2], pixels[idx + 3]]
        };
        assert_eq!(pixel(1, 1), [255, 0, 0, 255], "untouched top-left must stay red");
        assert_eq!(pixel(8, 10), [0, 0, 255, 255], "patch A must be blue");
        assert_eq!(pixel(35, 26), [0, 255, 0, 255], "untouched bottom-right must stay green");
        assert_eq!(pixel(45, 35), [255, 255, 255, 255], "patch B must be white");

        // Also verify rotated output (geometry_transform = _90 => output_transform = _270)
        // partial damage maps to the exact rotated framebuffer pixels.
        let mut target = renderer.bind(&mut transfer_dmabuf).unwrap();
        let output_transform = Transform::_90.invert();
        let mut frame3 = renderer
            .render(&mut target, size, output_transform)
            .expect("rotated render failed");
        let rotated_patch = Rectangle::new((6, 10).into(), (8, 12).into());
        frame3
            .clear(Color32F::new(1.0, 1.0, 0.0, 1.0), &[rotated_patch])
            .expect("clear rotated patch failed");
        let _sync3 = frame3.finish().expect("frame 3 finish failed");
        copy_framebuffer_to_staging(
            renderer,
            &target,
            blitter,
            &mut cpu_staging,
            size,
            Transform::_90,
            &[rotated_patch],
        )
        .expect("rotated partial CPU staging copy failed");
        drop(target);

        let blit_sync3 = blit_texture_to_target(
            blitter,
            &mut scanout_target,
            cpu_staging.as_ref().unwrap(),
            size,
            None,
        )
        .expect("rotated staging blit failed");
        let _ = blit_sync3.wait();
        let mapping3 = blitter
            .copy_framebuffer(&scanout_target, full_buffer, Fourcc::Abgr8888)
            .expect("rotated readback failed");
        let pixels3 = blitter.map_texture(&mapping3).expect("rotated map failed");
        let pixel3 = |x: i32, y: i32| -> [u8; 4] {
            let idx = ((y * size.w + x) * 4) as usize;
            [
                pixels3[idx],
                pixels3[idx + 1],
                pixels3[idx + 2],
                pixels3[idx + 3],
            ]
        };
        // Under output_transform = _270 on transformed_size (48, 64),
        // rect (6, 10, 8, 12) maps to framebuffer (10, 48 - 6 - 8 = 34, 12, 8).
        assert_eq!(
            pixel3(15, 38),
            [255, 255, 0, 255],
            "rotated partial patch must land at exact transformed framebuffer pixel"
        );
        assert_eq!(
            pixel3(1, 1),
            [255, 0, 0, 255],
            "pixels outside rotated partial patch must remain untouched"
        );
    }
}