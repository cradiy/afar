use std::{
    cell::Cell,
    fmt, io,
    os::fd::{AsFd, BorrowedFd},
    rc::Rc,
};

use smithay::{
    backend::{
        allocator::{
            Buffer, Format, Fourcc, Modifier, Slot, Swapchain,
            dmabuf::AsDmabuf,
            gbm::{GbmBuffer, GbmConvertError},
        },
        renderer::{
            Bind, Color32F, ExportMem, Frame as _, ImportDma, ImportMem, Renderer as _,
            TextureMapping as _,
            damage::{Error as DamageError, RenderOutputResult},
            element::{RenderElement, RenderElementStates},
            gles::{GlesError, GlesRenderer, GlesTarget, GlesTexture},
            sync::SyncPoint,
        },
    },
    reexports::drm::{
        self,
        control::{self, Device as _, FbCmd2Flags, framebuffer},
    },
    utils::{Buffer as BufferCoord, DeviceFd, Physical, Rectangle, Size, Transform},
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
    transfer: Option<Slot<GbmBuffer>>,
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

    /// Release the intermediate render-GPU transfer slot once the scanout blit
    /// fence has signalled so the transfer swapchain can recycle it immediately.
    pub(super) fn release_transfer(&mut self) {
        if self.sync.is_reached() {
            self.transfer = None;
        }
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

/// Maximum number of individual damage rectangles copied via partial CPU
/// readback before falling back to a single full-frame copy.
const MAX_PARTIAL_COPY_RECTS: usize = 8;

/// Threshold percentage of full-frame pixels above which partial staging copy
/// switches to a full-frame copy to avoid the extra staging blit pass.
const PARTIAL_COPY_AREA_THRESHOLD_PERCENT: i64 = 65;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CrossGpuTransferMode {
    DirectDmabuf,
    CpuCopy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TransferStrategy {
    pub(super) mode: CrossGpuTransferMode,
    pub(super) format: Fourcc,
    pub(super) modifiers: Vec<Modifier>,
}

#[derive(Debug)]
struct CrossGpuTransfer {
    swapchain: Swapchain<DeviceAllocator>,
    mode: CrossGpuTransferMode,
    cpu_staging: Option<GlesTexture>,
}

/// A same-device GBM swapchain and composition history for one KMS output.
/// Cached framebuffers retain the raw device lease, not the DRM-master owner;
/// the pool may outlive KmsSource while displayed slots remain held by KMS.
#[derive(Debug)]
pub struct GbmOutput {
    swapchain: Swapchain<DeviceAllocator>,
    transfer: Option<CrossGpuTransfer>,
    output_size: Size<i32, Physical>,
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
        let formats = graphics.scanout_render_formats();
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
        let transfer = if let Some(transfer_allocator) = graphics.transfer_allocator() {
            let transfer_allocator = transfer_allocator.clone();
            let render_formats = graphics
                .renderer()
                .egl_context()
                .display()
                .dmabuf_render_formats()
                .clone();
            let scanout_import_formats = graphics.scanout_import_formats();
            let strategy =
                select_transfer_strategy(&render_formats, scanout_import_formats.as_ref());
            match strategy.mode {
                CrossGpuTransferMode::DirectDmabuf => log::info!(
                    "Cross-GPU output {:?} using direct DMA-BUF transfer ({:?}, {} shared modifier(s))",
                    output,
                    strategy.format,
                    strategy.modifiers.len(),
                ),
                CrossGpuTransferMode::CpuCopy => log::info!(
                    "Cross-GPU output {:?} has no shared explicit DMA-BUF modifier; using CPU-staged transfer ({:?})",
                    output,
                    strategy.format,
                ),
            }
            Some(CrossGpuTransfer {
                swapchain: Swapchain::new(
                    transfer_allocator,
                    u32::from(width),
                    u32::from(height),
                    strategy.format,
                    strategy.modifiers,
                ),
                mode: strategy.mode,
                cpu_staging: None,
            })
        } else {
            None
        };
        let mut result = Self {
            swapchain: Swapchain::new(
                graphics.allocator().clone(),
                u32::from(width),
                u32::from(height),
                format,
                modifiers,
            ),
            transfer,
            output_size: geometry.size,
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
            transfer: None,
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
        if let Some(transfer) = &mut self.transfer {
            transfer.swapchain.reset_buffer_ages();
            transfer.cpu_staging = None;
        }
    }

    pub fn invalidate(&mut self) {
        self.composition.invalidate();
        self.swapchain.reset_buffer_ages();
        if let Some(transfer) = &mut self.transfer {
            transfer.swapchain.reset_buffer_ages();
            transfer.cpu_staging = None;
        }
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
            if let Some(transfer) = &mut self.transfer {
                let transfer_slot = transfer
                    .swapchain
                    .acquire()
                    .map_err(GbmOutputError::Allocate)?
                    .ok_or(GbmOutputError::BuffersBusy)?;
                let mut transfer_dmabuf = transfer_slot.export().map_err(GbmOutputError::Export)?;
                let mut scanout_dmabuf = frame.slot.export().map_err(GbmOutputError::Export)?;
                let (renderer, blitter) = graphics
                    .render_and_blitter_mut()
                    .ok_or(GbmOutputError::DeviceMismatch)?;
                let import_dmabuf = (transfer.mode == CrossGpuTransferMode::DirectDmabuf)
                    .then(|| transfer_dmabuf.clone());
                let mut render_target = renderer
                    .bind(&mut transfer_dmabuf)
                    .map_err(GbmOutputError::Bind)?;
                let geometry_transform = self.composition.geometry().transform;
                frame.rendered.set(true);
                let RenderOutputResult {
                    sync: render_sync,
                    damage,
                    states,
                } = self
                    .composition
                    .render(
                        renderer,
                        &mut render_target,
                        usize::from(transfer_slot.age()),
                        elements,
                        clear_color,
                    )
                    .map_err(GbmOutputError::Render)?;
                let Some(damage) = damage else {
                    frame.rendered.set(false);
                    return Ok(GbmRendered {
                        damaged: false,
                        sync: render_sync,
                        states,
                    });
                };
                transfer.swapchain.submitted(&transfer_slot);
                let size = self.output_size;

                let direct_texture = match import_dmabuf {
                    Some(ref dmabuf) => match blitter.import_dmabuf(dmabuf, None) {
                        Ok(texture) => Some(texture),
                        Err(error) => {
                            log::warn!(
                                "Cross-GPU DMA-BUF import failed ({error}); latching CPU-staged transfer for output {:?}",
                                self.output,
                            );
                            transfer.mode = CrossGpuTransferMode::CpuCopy;
                            None
                        }
                    },
                    None => None,
                };

                let blit_sync = if let Some(texture) = direct_texture {
                    drop(render_target);
                    let mut scanout_target =
                        blitter.bind(&mut scanout_dmabuf).map_err(|error| {
                            let _ = render_sync.wait();
                            GbmOutputError::Bind(error)
                        })?;
                    let sync = blit_texture_to_target(
                        blitter,
                        &mut scanout_target,
                        &texture,
                        size,
                        Some(&render_sync),
                    )
                    .map_err(|error| {
                        let _ = render_sync.wait();
                        GbmOutputError::Bind(error)
                    })?;
                    frame.transfer = Some(transfer_slot);
                    sync
                } else {
                    copy_framebuffer_to_staging(
                        renderer,
                        &render_target,
                        blitter,
                        &mut transfer.cpu_staging,
                        size,
                        geometry_transform,
                        damage,
                    )
                    .map_err(|error| {
                        let _ = render_sync.wait();
                        GbmOutputError::Bind(error)
                    })?;
                    drop(render_target);
                    let staging = transfer
                        .cpu_staging
                        .as_ref()
                        .expect("CPU staging texture populated after framebuffer copy");
                    let mut scanout_target = blitter
                        .bind(&mut scanout_dmabuf)
                        .map_err(GbmOutputError::Bind)?;
                    // Both GPUs are done with `transfer_slot` once pixels are
                    // staged on the scanout GPU; dropping it here lets the
                    // transfer swapchain reuse slot 0 with age = 1 next frame.
                    blit_texture_to_target(blitter, &mut scanout_target, staging, size, None)
                        .map_err(GbmOutputError::Bind)?
                };
                return Ok(GbmRendered {
                    damaged: true,
                    sync: blit_sync,
                    states,
                });
            }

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

pub(super) fn select_transfer_strategy(
    render_formats: &smithay::backend::allocator::format::FormatSet,
    scanout_import_formats: Option<&smithay::backend::allocator::format::FormatSet>,
) -> TransferStrategy {
    // 1. Prefer a shared explicit Linear modifier for direct cross-GPU DMA-BUF import.
    if let Some((format, modifiers)) =
        [Fourcc::Argb8888, Fourcc::Xrgb8888]
            .into_iter()
            .find_map(|code| {
                let linear = Format {
                    code,
                    modifier: Modifier::Linear,
                };
                let both_support = render_formats.contains(&linear)
                    && scanout_import_formats.is_some_and(|set| set.contains(&linear));
                both_support.then_some((code, vec![Modifier::Linear]))
            })
    {
        return TransferStrategy {
            mode: CrossGpuTransferMode::DirectDmabuf,
            format,
            modifiers,
        };
    }

    // 2. Otherwise accept any shared explicit (non-Invalid) modifier supported by
    // both render output and scanout texture import (e.g. same-vendor dual GPU).
    if let Some((format, modifiers)) =
        [Fourcc::Argb8888, Fourcc::Xrgb8888]
            .into_iter()
            .find_map(|code| {
                let scanout = scanout_import_formats?;
                let modifiers: Vec<_> = render_formats
                    .iter()
                    .filter(|format| {
                        format.code == code
                            && format.modifier != Modifier::Invalid
                            && scanout.contains(format)
                    })
                    .map(|format| format.modifier)
                    .collect();
                (!modifiers.is_empty()).then_some((code, modifiers))
            })
    {
        return TransferStrategy {
            mode: CrossGpuTransferMode::DirectDmabuf,
            format,
            modifiers,
        };
    }

    // 3. No shared explicit modifier exists between the render and scanout GPUs
    // (for example NVIDIA block-linear render with AMD scanout). Select the
    // best render-GPU format and transfer via CPU staging without attempting
    // doomed cross-vendor EGL DMA-BUF imports.
    let (format, modifiers) = [Fourcc::Argb8888, Fourcc::Xrgb8888]
        .into_iter()
        .find_map(|code| {
            let linear = Format {
                code,
                modifier: Modifier::Linear,
            };
            render_formats
                .contains(&linear)
                .then_some((code, vec![Modifier::Linear]))
        })
        .or_else(|| {
            [Fourcc::Argb8888, Fourcc::Xrgb8888]
                .into_iter()
                .find_map(|code| {
                    let modifiers: Vec<_> = render_formats
                        .iter()
                        .filter(|format| {
                            format.code == code && format.modifier != Modifier::Invalid
                        })
                        .map(|format| format.modifier)
                        .collect();
                    (!modifiers.is_empty()).then_some((code, modifiers))
                })
        })
        .or_else(|| {
            [Fourcc::Argb8888, Fourcc::Xrgb8888]
                .into_iter()
                .find_map(|code| {
                    render_formats
                        .iter()
                        .any(|format| format.code == code)
                        .then_some((code, vec![Modifier::Invalid]))
                })
        })
        .unwrap_or((Fourcc::Argb8888, vec![Modifier::Invalid]));

    TransferStrategy {
        mode: CrossGpuTransferMode::CpuCopy,
        format,
        modifiers,
    }
}

/// Converts `OutputDamageTracker` damage rectangles (in output-transformed
/// physical coordinates) into clamped framebuffer rectangles suitable for
/// partial CPU readback, or returns `None` when a full-frame copy is preferable.
pub(super) fn cpu_copy_damage_rects(
    output_size: Size<i32, Physical>,
    geometry_transform: Transform,
    damage: &[Rectangle<i32, Physical>],
) -> Option<Vec<Rectangle<i32, BufferCoord>>> {
    if output_size.w <= 0 || output_size.h <= 0 || damage.is_empty() {
        return None;
    }
    let output_transform = geometry_transform.invert();
    let transformed_size = output_transform.transform_size(output_size);
    let fb_bounds = Rectangle::from_size(output_size);
    let full_area = i64::from(output_size.w) * i64::from(output_size.h);

    let mut rects = Vec::with_capacity(damage.len().min(MAX_PARTIAL_COPY_RECTS));
    let mut dirty_area = 0i64;
    for &rect in damage {
        let fb_rect = output_transform.transform_rect_in(rect, &transformed_size);
        let Some(clamped) = fb_rect.intersection(fb_bounds) else {
            continue;
        };
        if clamped.is_empty() {
            continue;
        }
        if rects.len() >= MAX_PARTIAL_COPY_RECTS {
            return None;
        }
        dirty_area += i64::from(clamped.size.w) * i64::from(clamped.size.h);
        if dirty_area * 100 >= full_area * PARTIAL_COPY_AREA_THRESHOLD_PERCENT {
            return None;
        }
        rects.push(Rectangle::new(
            (clamped.loc.x, clamped.loc.y).into(),
            (clamped.size.w, clamped.size.h).into(),
        ));
    }

    (!rects.is_empty()).then_some(rects)
}

pub(super) fn copy_framebuffer_to_staging(
    renderer: &mut GlesRenderer,
    render_target: &GlesTarget<'_>,
    blitter: &mut GlesRenderer,
    cpu_staging: &mut Option<GlesTexture>,
    output_size: Size<i32, Physical>,
    geometry_transform: Transform,
    damage: &[Rectangle<i32, Physical>],
) -> Result<(), GlesError> {
    let buffer_size: Size<i32, BufferCoord> = (output_size.w, output_size.h).into();
    let full_buffer = Rectangle::from_size(buffer_size);

    if let Some(staging) = cpu_staging.as_mut()
        && let Some(dirty_rects) = cpu_copy_damage_rects(output_size, geometry_transform, damage)
    {
        let patches = {
            // Queue all PBO readbacks on the render GPU before mapping any so
            // multi-rect frames do not stall between regions.
            let mut mappings = Vec::with_capacity(dirty_rects.len());
            for rect in dirty_rects {
                let mapping = renderer.copy_framebuffer(render_target, rect, Fourcc::Abgr8888)?;
                mappings.push((rect, mapping));
            }
            let mut patches = Vec::with_capacity(mappings.len());
            for (rect, mapping) in &mappings {
                let pixels = renderer.map_texture(mapping)?;
                let patch = blitter.import_memory(pixels, mapping.format(), rect.size, false)?;
                patches.push((*rect, patch));
            }
            patches
        };

        let mut staging_target = blitter.bind(staging)?;
        let mut staging_frame =
            blitter.render(&mut staging_target, output_size, Transform::Normal)?;
        for (rect, patch) in &patches {
            let src = Rectangle::from_size(rect.size).to_f64();
            let dst = Rectangle::<i32, Physical>::new(
                (rect.loc.x, rect.loc.y).into(),
                (rect.size.w, rect.size.h).into(),
            );
            let local_full = Rectangle::from_size(dst.size);
            staging_frame.render_texture_from_to(
                patch,
                src,
                dst,
                &[local_full],
                &[local_full],
                Transform::Normal,
                1.0,
                None,
                &[],
            )?;
        }
        // `blitter` consumes `staging` next on the same GLES context, and
        // `finish()` already records the texture write barrier on `staging`.
        let _ = staging_frame.finish()?;
        return Ok(());
    }

    let mapping = renderer.copy_framebuffer(render_target, full_buffer, Fourcc::Abgr8888)?;
    let pixels = renderer.map_texture(&mapping)?;
    *cpu_staging = Some(blitter.import_memory(pixels, mapping.format(), buffer_size, false)?);
    Ok(())
}

pub(super) fn blit_texture_to_target(
    blitter: &mut GlesRenderer,
    scanout_target: &mut GlesTarget<'_>,
    texture: &GlesTexture,
    output_size: Size<i32, Physical>,
    wait_sync: Option<&SyncPoint>,
) -> Result<SyncPoint, GlesError> {
    let buffer_size: Size<i32, BufferCoord> = (output_size.w, output_size.h).into();
    let full_physical = Rectangle::from_size(output_size);
    let full_buffer = Rectangle::from_size(buffer_size);
    let mut gl_frame = blitter.render(scanout_target, output_size, Transform::Normal)?;
    if let Some(sync) = wait_sync {
        gl_frame.wait(sync)?;
    }
    gl_frame.render_texture_from_to(
        texture,
        full_buffer.to_f64(),
        full_physical,
        &[full_physical],
        &[full_physical],
        Transform::Normal,
        1.0,
        None,
        &[],
    )?;
    gl_frame.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[(Fourcc, Modifier)]) -> smithay::backend::allocator::format::FormatSet {
        items
            .iter()
            .map(|&(code, modifier)| Format { code, modifier })
            .collect()
    }

    #[test]
    fn select_transfer_strategy_distinguishes_direct_dmabuf_and_disjoint_cpu_copy() {
        let nvidia_tiled = Modifier::Unrecognized(0x0300_0000_0060_6014);
        let amd_tiled = Modifier::Unrecognized(0x0200_0000_0000_0001);

        // 1. Both GPUs support Linear -> DirectDmabuf with Linear.
        let render = set(&[
            (Fourcc::Argb8888, nvidia_tiled),
            (Fourcc::Xrgb8888, Modifier::Linear),
        ]);
        let scanout = set(&[(Fourcc::Xrgb8888, Modifier::Linear)]);
        assert_eq!(
            select_transfer_strategy(&render, Some(&scanout)),
            TransferStrategy {
                mode: CrossGpuTransferMode::DirectDmabuf,
                format: Fourcc::Xrgb8888,
                modifiers: vec![Modifier::Linear],
            }
        );

        // 2. Shared non-linear explicit modifier (e.g. same-vendor dual GPU) -> DirectDmabuf.
        let shared_tiled = set(&[
            (Fourcc::Argb8888, nvidia_tiled),
            (Fourcc::Argb8888, Modifier::Invalid),
        ]);
        assert_eq!(
            select_transfer_strategy(&shared_tiled, Some(&shared_tiled)),
            TransferStrategy {
                mode: CrossGpuTransferMode::DirectDmabuf,
                format: Fourcc::Argb8888,
                modifiers: vec![nvidia_tiled],
            }
        );

        // 3. Disjoint vendor modifiers (NVIDIA render vs AMD scanout) -> CpuCopy
        // directly so the render loop never attempts doomed EGL DMA-BUF imports.
        let nvidia_render = set(&[
            (Fourcc::Xrgb8888, nvidia_tiled),
            (Fourcc::Xrgb8888, Modifier::Invalid),
        ]);
        let amd_scanout = set(&[
            (Fourcc::Xrgb8888, amd_tiled),
            (Fourcc::Xrgb8888, Modifier::Linear),
            (Fourcc::Xrgb8888, Modifier::Invalid),
        ]);
        assert_eq!(
            select_transfer_strategy(&nvidia_render, Some(&amd_scanout)),
            TransferStrategy {
                mode: CrossGpuTransferMode::CpuCopy,
                format: Fourcc::Xrgb8888,
                modifiers: vec![nvidia_tiled],
            }
        );

        // 4. Render GPU supports Linear but scanout import lacks Linear -> CpuCopy with Linear.
        assert_eq!(
            select_transfer_strategy(&render, Some(&set(&[]))),
            TransferStrategy {
                mode: CrossGpuTransferMode::CpuCopy,
                format: Fourcc::Xrgb8888,
                modifiers: vec![Modifier::Linear],
            }
        );

        // 5. Render GPU advertising only implicit Invalid -> CpuCopy with Invalid.
        let implicit_only = set(&[(Fourcc::Xrgb8888, Modifier::Invalid)]);
        assert_eq!(
            select_transfer_strategy(&implicit_only, Some(&amd_scanout)),
            TransferStrategy {
                mode: CrossGpuTransferMode::CpuCopy,
                format: Fourcc::Xrgb8888,
                modifiers: vec![Modifier::Invalid],
            }
        );
    }

    #[test]
    fn cpu_copy_damage_rects_handles_disjoint_regions_transforms_and_thresholds() {
        let size: Size<i32, Physical> = (1000, 600).into();

        // Two small opposite-corner regions (status bar + IME popup) stay
        // separate instead of merging into a full-screen readback.
        let disjoint = [
            Rectangle::new((900, 0).into(), (100, 30).into()),
            Rectangle::new((20, 500).into(), (200, 60).into()),
        ];
        assert_eq!(
            cpu_copy_damage_rects(size, Transform::Normal, &disjoint),
            Some(vec![
                Rectangle::new((900, 0).into(), (100, 30).into()),
                Rectangle::new((20, 500).into(), (200, 60).into()),
            ])
        );

        // Rotated output (geometry.transform = _90 => output_transform = _270):
        // transformed_size is (600, 1000); rect (10, 20, 30, 40) maps to
        // framebuffer (20, 600 - 10 - 30 = 560, 40, 30) — wait: verify!
        // Under _270 on area (600, 1000): (y, w - x - rect.w) = (20, 560), size (40, 30).
        let rotated = [Rectangle::new((10, 20).into(), (30, 40).into())];
        assert_eq!(
            cpu_copy_damage_rects(size, Transform::_90, &rotated),
            Some(vec![Rectangle::new((20, 560).into(), (40, 30).into())])
        );

        // Damage covering >= 65% of the frame falls back to None (full-frame copy).
        let large = [Rectangle::new((0, 0).into(), (800, 500).into())];
        assert_eq!(cpu_copy_damage_rects(size, Transform::Normal, &large), None);

        // Too many fragments falls back to None (single full-frame copy).
        let many: Vec<_> = (0..=MAX_PARTIAL_COPY_RECTS as i32)
            .map(|i| Rectangle::new((i * 10, 0).into(), (5, 5).into()))
            .collect();
        assert_eq!(cpu_copy_damage_rects(size, Transform::Normal, &many), None);
    }
}
