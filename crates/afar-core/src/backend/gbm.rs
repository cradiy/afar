use std::{
    cell::Cell,
    fmt, io,
    os::fd::{AsFd, BorrowedFd},
    rc::Rc,
};

use smithay::{
    backend::{
        allocator::{
            Buffer, Fourcc, Slot, Swapchain,
            dmabuf::AsDmabuf,
            gbm::{GbmBuffer, GbmConvertError},
        },
        renderer::{
            Bind, Color32F,
            damage::{Error as DamageError, RenderOutputResult},
            element::{RenderElement, RenderElementStates},
            gles::{GlesError, GlesRenderer},
            sync::SyncPoint,
        },
    },
    reexports::drm::{
        self,
        control::{self, Device as _, FbCmd2Flags, framebuffer},
    },
    utils::DeviceFd,
};

use super::{
    DeviceAllocator, DeviceRenderer, DrmProbe, KmsDevice, KmsError, KmsFramebuffer, KmsOutputId,
    KmsSubmitError,
};
use crate::composition::{OutputCompositor, OutputGeometry};

#[derive(Debug)]
pub enum GbmOutputError {
    Kms(KmsError),
    DeviceMismatch,
    GeometryMismatch,
    NoCompatibleFormat,
    BuffersBusy,
    ForeignFrame,
    FrameAlreadyRendered,
    Allocate(io::Error),
    Framebuffer(io::Error),
    Export(GbmConvertError),
    Bind(GlesError),
    Render(DamageError<GlesError>),
}

impl fmt::Display for GbmOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kms(error) => error.fmt(f),
            Self::DeviceMismatch => {
                f.write_str("GBM renderer and KMS output must share the opened device")
            }
            Self::GeometryMismatch => f.write_str("composition size does not match the KMS mode"),
            Self::NoCompatibleFormat => {
                f.write_str("renderer and primary plane share no supported output format")
            }
            Self::BuffersBusy => {
                f.write_str("output buffer is still acquired or swapchain is exhausted")
            }
            Self::ForeignFrame => {
                f.write_str("frame does not belong to this output's pending rendering")
            }
            Self::FrameAlreadyRendered => {
                f.write_str("rendered frame must be submitted or discarded before another draw")
            }
            Self::Allocate(error) => write!(f, "GBM allocation failed: {error}"),
            Self::Framebuffer(error) => write!(f, "KMS framebuffer export failed: {error}"),
            Self::Export(error) => write!(f, "DMA-BUF export failed: {error}"),
            Self::Bind(error) => write!(f, "output target binding failed: {error}"),
            Self::Render(error) => write!(f, "output rendering failed: {error}"),
        }
    }
}

impl std::error::Error for GbmOutputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Kms(error) => Some(error),
            Self::Allocate(error) | Self::Framebuffer(error) => Some(error),
            Self::Export(error) => Some(error),
            Self::Bind(error) => Some(error),
            Self::Render(error) => Some(error),
            _ => None,
        }
    }
}

impl GbmOutputError {
    /// Retain both the target frame and scene until this signals after a failed
    /// draw. Export/bind failures precede drawing and are already complete.
    /// Without a completion point, quiesce the renderer before retirement.
    pub fn completion_sync(&self) -> Option<SyncPoint> {
        match self {
            Self::Render(DamageError::RenderingAborted { sync, .. }) => Some(sync.clone()),
            Self::Export(_) | Self::Bind(_) => Some(SyncPoint::signaled()),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct FramebufferDevice(DeviceFd);

impl AsFd for FramebufferDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for FramebufferDevice {}
impl control::Device for FramebufferDevice {}

#[derive(Debug)]
struct CachedFramebuffer {
    handle: framebuffer::Handle,
    device: FramebufferDevice,
}

impl Drop for CachedFramebuffer {
    fn drop(&mut self) {
        if let Err(error) = self.device.destroy_framebuffer(self.handle) {
            log::warn!(
                "failed to destroy KMS framebuffer {:?}: {error}",
                self.handle
            );
        }
    }
}

#[derive(Debug)]
struct PoolState {
    probe: DrmProbe,
    acquired: Cell<bool>,
    discarded: Cell<bool>,
}

/// Owns one swapchain slot throughout rendering and scanout. Keep it and the
/// scene alive through GPU completion, including failed or discarded draws.
#[derive(Debug)]
pub struct GbmFrame {
    slot: Slot<GbmBuffer>,
    framebuffer: framebuffer::Handle,
    pool: Rc<PoolState>,
    submitted: Cell<bool>,
    rendered: Cell<bool>,
    sync: SyncPoint,
    activation: u64,
}

impl AsRef<framebuffer::Handle> for GbmFrame {
    fn as_ref(&self) -> &framebuffer::Handle {
        &self.framebuffer
    }
}

impl KmsFramebuffer for GbmFrame {
    fn probe(&self) -> &DrmProbe {
        &self.pool.probe
    }
}

impl GbmFrame {
    /// Extend sampled-resource retention to later work on the same GPU queue.
    pub(super) fn retain_until(&mut self, sync: SyncPoint) {
        self.sync = sync;
    }

    /// Read-only buffer access for inspection or readback. Rendering and
    /// submission use GbmOutput so damage history follows accepted frames.
    pub fn buffer(&self) -> &GbmBuffer {
        &self.slot
    }
}

impl Drop for GbmFrame {
    fn drop(&mut self) {
        // Cancellation is a teardown path. Normal retirement is driven by
        // FrameCompletion or a page flip, after this fence has signalled.
        if !self.sync.is_reached() {
            while self.sync.wait().is_err() {}
        }
        if !self.submitted.get() {
            if self.rendered.get() {
                self.pool.discarded.set(true);
            }
            self.pool.acquired.set(false);
        }
    }
}

#[derive(Debug)]
pub struct GbmRendered {
    pub damaged: bool,
    pub sync: SyncPoint,
    pub states: RenderElementStates,
}

/// A same-device GBM swapchain and composition history for one KMS output.
/// Cached framebuffers retain the raw device lease, not the DRM-master owner;
/// the pool may outlive KmsSource while displayed slots remain held by KMS.
#[derive(Debug)]
pub struct GbmOutput {
    swapchain: Swapchain<DeviceAllocator>,
    composition: OutputCompositor,
    output: KmsOutputId,
    pool: Rc<PoolState>,
    activation: u64,
}

impl GbmOutput {
    pub fn new(
        kms: &KmsDevice<GbmFrame>,
        output: &KmsOutputId,
        graphics: &mut DeviceRenderer,
        geometry: OutputGeometry,
    ) -> Result<Self, GbmOutputError> {
        let surface = kms.surface(output).map_err(GbmOutputError::Kms)?;
        if graphics.allocator().device() != &kms.device_fd().device_fd() {
            return Err(GbmOutputError::DeviceMismatch);
        }
        let (width, height) = surface.pending_mode().size();
        if geometry.size != (i32::from(width), i32::from(height)).into() {
            return Err(GbmOutputError::GeometryMismatch);
        }
        let formats = graphics
            .renderer()
            .egl_context()
            .display()
            .dmabuf_render_formats();
        let plane_formats = &surface.plane_info().formats;
        let (format, modifiers) = [Fourcc::Xrgb8888, Fourcc::Argb8888]
            .into_iter()
            .find_map(|code| {
                let modifiers: Vec<_> = formats
                    .iter()
                    .filter(|format| format.code == code && plane_formats.contains(format))
                    .map(|format| format.modifier)
                    .collect();
                (!modifiers.is_empty()).then_some((code, modifiers))
            })
            .ok_or(GbmOutputError::NoCompatibleFormat)?;
        let mut result = Self {
            swapchain: Swapchain::new(
                graphics.allocator().clone(),
                u32::from(width),
                u32::from(height),
                format,
                modifiers,
            ),
            composition: OutputCompositor::new(geometry),
            output: output.clone(),
            pool: Rc::new(PoolState {
                probe: kms.probe().clone(),
                acquired: Cell::new(false),
                discarded: Cell::new(false),
            }),
            activation: kms.activation(),
        };
        let frame = result.acquire(kms)?;
        kms.test_output(output, *frame.as_ref())
            .map_err(GbmOutputError::Kms)?;
        drop(frame);
        Ok(result)
    }

    pub fn acquire(&mut self, kms: &KmsDevice<GbmFrame>) -> Result<GbmFrame, GbmOutputError> {
        kms.surface(&self.output).map_err(GbmOutputError::Kms)?;
        if kms.probe() != &self.pool.probe {
            return Err(GbmOutputError::DeviceMismatch);
        }
        if kms.activation() != self.activation {
            self.invalidate();
            self.activation = kms.activation();
        }
        if self.pool.acquired.get() {
            return Err(GbmOutputError::BuffersBusy);
        }
        if self.pool.discarded.replace(false) {
            self.invalidate();
        }
        let slot = self
            .swapchain
            .acquire()
            .map_err(GbmOutputError::Allocate)?
            .ok_or(GbmOutputError::BuffersBusy)?;
        if slot.userdata().get::<CachedFramebuffer>().is_none() {
            let device = FramebufferDevice(kms.device_fd().device_fd());
            let flags = if Buffer::format(&*slot).modifier
                == smithay::backend::allocator::Modifier::Invalid
            {
                FbCmd2Flags::empty()
            } else {
                FbCmd2Flags::MODIFIERS
            };
            let handle = device
                .add_planar_framebuffer(&*slot, flags)
                .map_err(GbmOutputError::Framebuffer)?;
            slot.userdata()
                .insert_if_missing(|| CachedFramebuffer { handle, device });
        }
        let framebuffer = slot.userdata().get::<CachedFramebuffer>().unwrap().handle;
        self.pool.acquired.set(true);
        Ok(GbmFrame {
            slot,
            framebuffer,
            pool: self.pool.clone(),
            submitted: Cell::new(false),
            rendered: Cell::new(false),
            sync: SyncPoint::signaled(),
            activation: self.activation,
        })
    }

    pub(super) fn configure_composition(&mut self, geometry: OutputGeometry) {
        self.composition.configure(geometry);
        self.swapchain.reset_buffer_ages();
    }

    pub fn invalidate(&mut self) {
        self.composition.invalidate();
        self.swapchain.reset_buffer_ages();
    }

    /// The caller owns the frame on both success and error. Retain it and the
    /// scene until the returned completion point signals before dropping them.
    pub fn render<E: RenderElement<GlesRenderer>>(
        &mut self,
        graphics: &mut DeviceRenderer,
        frame: &mut GbmFrame,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<GbmRendered, GbmOutputError> {
        if !Rc::ptr_eq(&frame.pool, &self.pool) || frame.submitted.get() {
            return Err(GbmOutputError::ForeignFrame);
        }
        if frame.rendered.get() {
            return Err(GbmOutputError::FrameAlreadyRendered);
        }
        if graphics.allocator().device() != self.swapchain.allocator.device() {
            return Err(GbmOutputError::DeviceMismatch);
        }
        let result: Result<GbmRendered, GbmOutputError> = (|| {
            let mut dmabuf = frame.slot.export().map_err(GbmOutputError::Export)?;
            let renderer = graphics.renderer();
            let mut target = renderer.bind(&mut dmabuf).map_err(GbmOutputError::Bind)?;
            frame.rendered.set(true);
            let RenderOutputResult {
                sync,
                damage,
                states,
            } = self
                .composition
                .render(
                    renderer,
                    &mut target,
                    usize::from(frame.slot.age()),
                    elements,
                    clear_color,
                )
                .map_err(GbmOutputError::Render)?;
            if damage.is_none() {
                frame.rendered.set(false);
            }
            Ok(GbmRendered {
                damaged: damage.is_some(),
                sync,
                states,
            })
        })();
        match &result {
            Ok(rendered) => frame.sync = rendered.sync.clone(),
            Err(error) => {
                if let Some(sync) = error.completion_sync() {
                    frame.sync = sync;
                }
                self.invalidate();
            }
        }
        result
    }

    pub fn submit(
        &mut self,
        kms: &mut KmsDevice<GbmFrame>,
        frame: GbmFrame,
    ) -> Result<(), KmsSubmitError<GbmFrame>> {
        self.submit_with_planes(kms, frame, None, None, false)
            .map(|_| ())
    }

    pub(crate) fn submit_with_planes(
        &mut self,
        kms: &mut KmsDevice<GbmFrame>,
        frame: GbmFrame,
        cursor: Option<Option<super::kms::CursorPlaneSlot>>,
        overlay: Option<Option<super::kms::OverlayPlaneSlot>>,
        allow_async: bool,
    ) -> Result<bool, KmsSubmitError<GbmFrame>> {
        if !Rc::ptr_eq(&frame.pool, &self.pool) || frame.submitted.get() {
            return Err(KmsSubmitError {
                error: KmsError::DeviceInstance,
                frame,
            });
        }
        if frame.activation != kms.activation() {
            return Err(KmsSubmitError {
                error: KmsError::StaleFrame,
                frame,
            });
        }
        let sync = frame.sync.clone();
        match kms.submit_output_with_planes(
            &self.output,
            frame,
            &sync,
            cursor,
            overlay,
            allow_async,
        ) {
            Ok((frame, tearing)) => {
                self.swapchain.submitted(&frame.slot);
                frame.submitted.set(true);
                self.pool.acquired.set(false);
                Ok(tearing)
            }
            Err(error) => {
                if !matches!(
                    error.error,
                    KmsError::FramePending | KmsError::RenderingPending
                ) {
                    self.invalidate();
                }
                Err(error)
            }
        }
    }
}
