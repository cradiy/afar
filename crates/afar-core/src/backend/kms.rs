use std::{
    collections::HashMap,
    fmt,
    hash::{Hash, Hasher},
    io,
    num::NonZeroU32,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::Path,
    rc::Rc,
};

use smithay::{
    backend::allocator::{Format, Fourcc, Modifier, format::FormatSet},
    backend::drm::{
        CreateDrmNodeError, DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmError, DrmEvent,
        DrmEventMetadata, DrmNode, DrmSurface, NodeType, PlaneClaim, PlaneConfig, PlaneState,
        VrrSupport, gbm::GbmFramebuffer,
    },
    backend::renderer::{
        element::Id,
        sync::SyncPoint,
        utils::{Buffer as WaylandBuffer, CommitCounter},
    },
    reexports::{
        calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        drm::{
            Device as DrmBasicDevice, DriverCapability,
            control::{
                AtomicCommitFlags, Device as _, Mode, RawResourceHandle, atomic::AtomicModeReq,
                connector, crtc, dumbbuffer::DumbBuffer, framebuffer, plane, property,
            },
        },
    },
    utils::{Buffer as BufferCoord, DeviceFd, Physical, Rectangle, Size, Transform},
};

use super::{CrtcPlan, DrmOutputSnapshot, DrmProbe};
use crate::wayland::{ContentType, OutputVrr};

mod cursor;
mod description;

pub use cursor::HardwareCursorBitmap;
pub(crate) use cursor::{CursorPlaneSlot, PreparedCursor};

#[derive(Debug)]
pub enum KmsError {
    Node(CreateDrmNodeError),
    DeviceInstance,
    Master(io::Error),
    Drm(DrmError),
    Inactive,
    InvalidPlan(connector::Handle),
    ModeUnavailable(connector::Handle),
    OutputInUse {
        connector: connector::Handle,
        crtc: crtc::Handle,
    },
    UnknownOutput,
    FramePending,
    RenderingPending,
    UnexpectedPageFlip(crtc::Handle),
    StaleFrame,
    NoCurrentFrame,
    OutputMetadata(&'static str),
    ModeBuffer(io::Error),
    LeaseUnavailable(&'static str),
    LeaseIo(io::Error),
}

impl fmt::Display for KmsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(error) => write!(f, "invalid KMS device: {error}"),
            Self::DeviceInstance => {
                f.write_str("KMS device, snapshot and plan must belong to the same device instance")
            }
            Self::Master(error) => write!(f, "failed to acquire DRM master: {error}"),
            Self::Drm(error) => write!(f, "KMS operation failed: {error}"),
            Self::Inactive => f.write_str("KMS device is inactive"),
            Self::InvalidPlan(connector) => {
                write!(f, "no compatible planned CRTC for {connector:?}")
            }
            Self::ModeUnavailable(connector) => write!(f, "mode is unavailable for {connector:?}"),
            Self::OutputInUse { connector, crtc } => write!(
                f,
                "connector {connector:?} or CRTC {crtc:?} is already managed"
            ),
            Self::UnknownOutput => f.write_str("output is no longer managed by this KMS device"),
            Self::FramePending => f.write_str("CRTC still has an unacknowledged page flip"),
            Self::RenderingPending => f.write_str("frame rendering has not completed"),
            Self::UnexpectedPageFlip(crtc) => write!(f, "untracked page flip on {crtc:?}"),
            Self::StaleFrame => f.write_str("frame predates the current KMS activation"),
            Self::NoCurrentFrame => f.write_str("output has no current framebuffer to pace"),
            Self::OutputMetadata(reason) => write!(f, "invalid output metadata: {reason}"),
            Self::ModeBuffer(error) => write!(f, "could not allocate modeset framebuffer: {error}"),
            Self::LeaseUnavailable(reason) => write!(f, "DRM lease unavailable: {reason}"),
            Self::LeaseIo(error) => write!(f, "DRM lease ioctl failed: {error}"),
        }
    }
}

impl std::error::Error for KmsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Node(error) => Some(error),
            Self::Master(error) => Some(error),
            Self::Drm(error) => Some(error),
            Self::ModeBuffer(error) | Self::LeaseIo(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct OutputIdentity {
    connector: connector::Handle,
    crtc: crtc::Handle,
}

/// An output instance, not a reusable connector or CRTC number.
#[derive(Debug, Clone)]
pub struct KmsOutputId(Rc<OutputIdentity>);

impl PartialEq for KmsOutputId {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for KmsOutputId {}
impl Hash for KmsOutputId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.0).hash(state);
    }
}

impl KmsOutputId {
    pub(super) fn crtc(&self) -> crtc::Handle {
        self.0.crtc
    }
}

#[derive(Debug, Clone, Copy)]
pub struct KmsOutputInfo {
    pub connector: connector::Handle,
    pub crtc: crtc::Handle,
    /// Requested mode. Creation and TEST_ONLY do not establish presentation.
    pub pending_mode: Mode,
}

/// Failed admission or submission returns the frame to its owner for retry or
/// GPU retirement. A failure does not replace the currently displayed frame.
pub struct KmsSubmitError<F> {
    pub error: KmsError,
    pub frame: F,
}

/// A framebuffer owned by one opened device instance. Implementations retain
/// their framebuffer and buffer lease until the frame is retired.
pub trait KmsFramebuffer: AsRef<framebuffer::Handle> {
    fn probe(&self) -> &DrmProbe;
}

impl<F> fmt::Debug for KmsSubmitError<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KmsSubmitError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<F> fmt::Display for KmsSubmitError<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl<F> std::error::Error for KmsSubmitError<F> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

#[derive(Debug)]
struct KmsOutput<F> {
    // Clear scanout before releasing the displayed buffer.
    surface: DrmSurface,
    current: Option<Scanout<F>>,
    cursor_plane: Option<(plane::Handle, PlaneClaim, Size<u32, BufferCoord>)>,
    cursor_cache: Option<cursor::CursorUpload>,
    current_cursor: Option<CursorPlaneSlot>,
    overlay_plane: Option<(plane::Handle, PlaneClaim, FormatSet)>,
    current_overlay: Option<OverlayPlaneSlot>,
    vrr_support: VrrSupport,
    vrr_failed_target: Option<bool>,
    content_type_prop: Option<ContentTypeProperty>,
    current_content_type: Option<u64>,
    failed_content_type: Option<u64>,
    primary_fb_id_prop: Option<property::Handle>,
}

#[derive(Debug)]
struct OverlayPlaneInner {
    fb: GbmFramebuffer,
    _buffer: WaylandBuffer,
    probe: DrmProbe,
    src: Rectangle<f64, BufferCoord>,
    dst: Rectangle<i32, Physical>,
    transform: Transform,
    alpha: f32,
    key: (Id, CommitCounter),
}

/// Retained DRM overlay-plane framebuffer and buffer lease for one promoted
/// foreground surface. Cloning shares ownership across active and pending
/// submissions until the replacement flip retires it.
#[derive(Debug, Clone)]
pub(crate) struct OverlayPlaneSlot(Rc<OverlayPlaneInner>);

impl OverlayPlaneSlot {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        fb: GbmFramebuffer,
        buffer: WaylandBuffer,
        probe: DrmProbe,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        transform: Transform,
        alpha: f32,
        key: (Id, CommitCounter),
    ) -> Self {
        Self(Rc::new(OverlayPlaneInner {
            fb,
            _buffer: buffer,
            probe,
            src,
            dst,
            transform,
            alpha,
            key,
        }))
    }

    pub(crate) fn matches_params(
        &self,
        key: &(Id, CommitCounter),
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        transform: Transform,
        alpha: f32,
    ) -> bool {
        &self.0.key == key
            && self.0.src == src
            && self.0.dst == dst
            && self.0.transform == transform
            && self.0.alpha.to_bits() == alpha.to_bits()
    }

    pub(crate) fn same_state(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
            || self.matches_params(
                &other.0.key,
                other.0.src,
                other.0.dst,
                other.0.transform,
                other.0.alpha,
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentTypeProperty {
    handle: property::Handle,
    no_data: Option<u64>,
    graphics: Option<u64>,
    photo: Option<u64>,
    cinema: Option<u64>,
    game: Option<u64>,
}

impl ContentTypeProperty {
    fn value_for(&self, content_type: ContentType) -> Option<u64> {
        match content_type {
            ContentType::None => self.no_data.or(self.graphics),
            ContentType::Photo => self.photo.or(self.no_data),
            ContentType::Video => self.cinema.or(self.no_data),
            ContentType::Game => self.game.or(self.no_data),
            _ => self.no_data.or(self.graphics),
        }
    }
}

#[derive(Debug)]
pub(crate) struct DirectScanoutFrame {
    fb: GbmFramebuffer,
    _buffer: WaylandBuffer,
    probe: DrmProbe,
}

impl DirectScanoutFrame {
    pub(crate) fn new(fb: GbmFramebuffer, buffer: WaylandBuffer, probe: DrmProbe) -> Self {
        Self {
            fb,
            _buffer: buffer,
            probe,
        }
    }

    pub(crate) fn framebuffer(&self) -> framebuffer::Handle {
        *self.fb.as_ref()
    }
}

#[derive(Debug)]
enum Scanout<F> {
    Rendered(F),
    DirectScanout(DirectScanoutFrame),
    Modeset(ModeBuffer),
}

impl<F: KmsFramebuffer> Scanout<F> {
    fn framebuffer(&self) -> framebuffer::Handle {
        match self {
            Self::Rendered(frame) => *frame.as_ref(),
            Self::DirectScanout(frame) => frame.framebuffer(),
            Self::Modeset(frame) => frame.framebuffer,
        }
    }
}

#[derive(Debug)]
struct ModeBuffer {
    device: DrmDeviceFd,
    buffer: DumbBuffer,
    framebuffer: framebuffer::Handle,
}

impl ModeBuffer {
    fn black(device: &DrmDeviceFd, mode: Mode) -> io::Result<Self> {
        let (width, height) = mode.size();
        let mut buffer =
            device.create_dumb_buffer((width.into(), height.into()), Fourcc::Xrgb8888, 32)?;
        let result = (|| {
            device.map_dumb_buffer(&mut buffer)?.fill(0);
            device.add_framebuffer(&buffer, 24, 32)
        })();
        match result {
            Ok(framebuffer) => Ok(Self {
                device: device.clone(),
                buffer,
                framebuffer,
            }),
            Err(error) => {
                let _ = device.destroy_dumb_buffer(buffer);
                Err(error)
            }
        }
    }
}

impl Drop for ModeBuffer {
    fn drop(&mut self) {
        let _ = self.device.destroy_framebuffer(self.framebuffer);
        let _ = self.device.destroy_dumb_buffer(self.buffer);
    }
}

#[derive(Debug)]
struct Submission<F> {
    output: KmsOutputId,
    frame: Option<F>,
    direct_scanout: Option<DirectScanoutFrame>,
    cursor: Option<Option<CursorPlaneSlot>>,
    overlay: Option<Option<OverlayPlaneSlot>>,
    presentable: bool,
}

/// Owns every surface on one atomic device. Surface destruction precedes device
/// restoration and master release; callers cannot retain a surface past its
/// event source or bypass its instance/activation checks.
/// `F` owns the framebuffer and retains its underlying buffer or swapchain slot.
/// It must not permit that buffer to be reused while this owner holds the frame.
#[derive(Debug)]
struct ActiveDrmLease {
    drm: DrmDeviceFd,
    lease_id: NonZeroU32,
    connectors: Vec<connector::Handle>,
    crtcs: Vec<crtc::Handle>,
    _planes: Vec<PlaneClaim>,
}

impl Drop for ActiveDrmLease {
    fn drop(&mut self) {
        if let Err(error) = self.drm.revoke_lease(self.lease_id) {
            log::debug!("Revoking DRM lease {} returned {error}", self.lease_id);
        }
    }
}

struct NonMasterDrmFd(OwnedFd);

impl AsFd for NonMasterDrmFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl DrmBasicDevice for NonMasterDrmFd {}

/// Opens a fresh non-master file descriptor for a primary DRM node, suitable
/// for advertising via `wp_drm_lease_device_v1::drm_fd`.
pub fn open_non_master_drm_fd(path: &Path) -> io::Result<OwnedFd> {
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let device = NonMasterDrmFd(fd);
    match device.release_master_lock() {
        Ok(()) => {}
        Err(error)
            if error.kind() == io::ErrorKind::InvalidInput
                || error.kind() == io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error),
    }
    Ok(device.0)
}

#[derive(Debug)]
pub struct KmsDevice<F> {
    outputs: HashMap<KmsOutputId, KmsOutput<F>>,
    leases: HashMap<u64, ActiveDrmLease>,
    // A cancelled submission keeps its CRTC occupied until its event is read.
    // Smithay events carry a CRTC, not a submission cookie.
    pending: HashMap<crtc::Handle, Option<Submission<F>>>,
    retired: Vec<Scanout<F>>,
    retired_cursors: Vec<CursorPlaneSlot>,
    retired_overlays: Vec<OverlayPlaneSlot>,
    drm: DrmDevice,
    probe: DrmProbe,
    activation: u64,
    atomic_async_flip: bool,
}

impl<F: KmsFramebuffer> KmsDevice<F> {
    pub(super) fn surface(&self, id: &KmsOutputId) -> Result<&DrmSurface, KmsError> {
        self.active()?;
        self.outputs
            .get(id)
            .map(|output| &output.surface)
            .ok_or(KmsError::UnknownOutput)
    }

    /// Borrows the opened DRM instance; clones share its master lease. This
    /// stays tied to the original device even if its card path is reused.
    pub fn device_fd(&self) -> &DrmDeviceFd {
        self.drm.device_fd()
    }

    pub(super) fn probe(&self) -> &DrmProbe {
        &self.probe
    }

    pub(super) fn activation(&self) -> u64 {
        self.activation
    }
    pub fn is_active(&self) -> bool {
        self.drm.is_active()
    }

    /// CRTC handles currently held by active DRM leases (must stay excluded
    /// from desktop CRTC planning).
    pub fn leased_crtcs(&self) -> Vec<crtc::Handle> {
        self.leases
            .values()
            .flat_map(|lease| lease.crtcs.iter().copied())
            .collect()
    }

    /// Creates a DRM lease granting exclusive ownership of `connectors` (each
    /// with an unused compatible CRTC and its primary plane) to a Wayland
    /// `wp_drm_lease_v1` client.
    pub fn create_drm_lease(
        &mut self,
        request_id: u64,
        snapshot: &DrmOutputSnapshot,
        connectors: &[connector::Handle],
    ) -> Result<OwnedFd, KmsError> {
        self.active()?;
        if snapshot.probe() != &self.probe {
            return Err(KmsError::DeviceInstance);
        }
        if connectors.is_empty() {
            return Err(KmsError::LeaseUnavailable("empty lease request"));
        }
        let mut infos = Vec::with_capacity(connectors.len());
        for (index, &handle) in connectors.iter().enumerate() {
            if connectors[..index].contains(&handle) {
                return Err(KmsError::LeaseUnavailable("duplicate connector in lease"));
            }
            let info = snapshot
                .connectors()
                .iter()
                .find(|info| info.handle == handle)
                .ok_or(KmsError::LeaseUnavailable("connector not found"))?;
            if info.state != connector::State::Connected || !info.non_desktop {
                return Err(KmsError::LeaseUnavailable(
                    "connector is not a connected non-desktop display",
                ));
            }
            if self.outputs.keys().any(|id| id.0.connector == handle)
                || self
                    .leases
                    .values()
                    .any(|lease| lease.connectors.contains(&handle))
            {
                return Err(KmsError::LeaseUnavailable("connector is already in use"));
            }
            infos.push(info);
        }

        let mut excluded_crtcs: Vec<crtc::Handle> = self
            .outputs
            .keys()
            .map(|id| id.0.crtc)
            .chain(
                self.leases
                    .values()
                    .flat_map(|lease| lease.crtcs.iter().copied()),
            )
            .collect();
        let possible: Vec<&[crtc::Handle]> = infos
            .iter()
            .map(|info| info.possible_crtcs.as_slice())
            .collect();

        let (crtcs, plane_handles, plane_claims) = loop {
            let Some(candidate_crtcs) = pick_lease_crtcs(&possible, &excluded_crtcs) else {
                return Err(KmsError::LeaseUnavailable("no free CRTC available"));
            };
            let mut plane_handles = Vec::with_capacity(candidate_crtcs.len());
            let mut plane_claims = Vec::with_capacity(candidate_crtcs.len());
            let mut blocked_crtc = None;
            for &crtc in &candidate_crtcs {
                let claimed = self.drm.planes(&crtc).ok().and_then(|planes| {
                    planes.primary.into_iter().find_map(|plane| {
                        self.drm
                            .claim_plane(plane.handle, crtc)
                            .map(|claim| (plane.handle, claim))
                    })
                });
                match claimed {
                    Some((handle, claim)) => {
                        plane_handles.push(handle);
                        plane_claims.push(claim);
                    }
                    None => {
                        blocked_crtc = Some(crtc);
                        break;
                    }
                }
            }
            if let Some(crtc) = blocked_crtc {
                drop(plane_claims);
                excluded_crtcs.push(crtc);
                continue;
            }
            break (candidate_crtcs, plane_handles, plane_claims);
        };

        let objects: Vec<RawResourceHandle> = connectors
            .iter()
            .copied()
            .map(Into::into)
            .chain(crtcs.iter().copied().map(Into::into))
            .chain(plane_handles.into_iter().map(Into::into))
            .collect();
        let (lease_id, fd) = self
            .drm
            .device_fd()
            .create_lease(&objects, rustix::fs::OFlags::CLOEXEC.bits())
            .map_err(KmsError::LeaseIo)?;
        self.leases.insert(
            request_id,
            ActiveDrmLease {
                drm: self.drm.device_fd().clone(),
                lease_id,
                connectors: connectors.to_vec(),
                crtcs,
                _planes: plane_claims,
            },
        );
        Ok(fd)
    }

    pub fn revoke_drm_lease(&mut self, request_id: u64) -> bool {
        self.leases.remove(&request_id).is_some()
    }

    pub fn revoke_drm_leases_for_connector(&mut self, connector: connector::Handle) -> Vec<u64> {
        let doomed: Vec<u64> = self
            .leases
            .iter()
            .filter_map(|(&id, lease)| lease.connectors.contains(&connector).then_some(id))
            .collect();
        for &id in &doomed {
            self.leases.remove(&id);
        }
        doomed
    }

    pub fn revoke_all_drm_leases(&mut self) -> Vec<u64> {
        let doomed: Vec<u64> = self.leases.keys().copied().collect();
        self.leases.clear();
        doomed
    }

    pub fn supports_async_page_flip(&self) -> bool {
        self.atomic_async_flip
    }

    pub fn output_vrr_support(&self, id: &KmsOutputId) -> Option<VrrSupport> {
        self.outputs.get(id).map(|output| output.vrr_support)
    }

    pub fn output_vrr_enabled(&self, id: &KmsOutputId) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|output| output.surface.vrr_enabled())
    }

    /// Synchronize the CRTC's VRR state to `policy` and whether a foreground
    /// fullscreen window currently occupies `id`. Returns `true` when the
    /// hardware VRR state changed and needs a page flip or modeset commit.
    pub(crate) fn sync_output_vrr(
        &mut self,
        id: &KmsOutputId,
        policy: OutputVrr,
        fullscreen: bool,
    ) -> bool {
        if !self.drm.is_active()
            || self
                .pending
                .get(&id.0.crtc)
                .is_some_and(Option::is_some)
        {
            return false;
        }
        let Some(output) = self.outputs.get_mut(id) else {
            return false;
        };
        let target = match (output.vrr_support, policy) {
            (VrrSupport::NotSupported, _) | (_, OutputVrr::Off) => false,
            (_, OutputVrr::On) => true,
            (_, OutputVrr::OnDemand) => fullscreen,
        };
        if output.surface.vrr_enabled() == target {
            output.vrr_failed_target = None;
            return false;
        }
        if output.vrr_failed_target == Some(target) {
            return false;
        }
        match output.surface.use_vrr(target) {
            Ok(()) => {
                output.vrr_failed_target = None;
                true
            }
            Err(error) => {
                log::debug!(
                    "Cannot set VRR={target} on connector {:?}: {error}",
                    id.0.connector
                );
                output.vrr_failed_target = Some(target);
                false
            }
        }
    }

    /// Synchronize the connector's standard DRM `"content type"` property
    /// (for example, TV/monitor Game Mode or Cinema Mode) to `content_type`.
    pub(crate) fn sync_output_content_type(
        &mut self,
        id: &KmsOutputId,
        content_type: ContentType,
    ) -> bool {
        if !self.drm.is_active()
            || self
                .pending
                .get(&id.0.crtc)
                .is_some_and(Option::is_some)
        {
            return false;
        }
        let Some(output) = self.outputs.get_mut(id) else {
            return false;
        };
        let Some(prop) = output.content_type_prop else {
            return false;
        };
        let Some(raw) = prop.value_for(content_type) else {
            return false;
        };
        if output.current_content_type == Some(raw) || output.failed_content_type == Some(raw) {
            return false;
        }
        match self
            .drm
            .device_fd()
            .set_property(id.0.connector, prop.handle, raw)
        {
            Ok(()) => {
                output.current_content_type = Some(raw);
                output.failed_content_type = None;
                true
            }
            Err(error) => {
                log::debug!(
                    "Cannot set DRM content type={content_type:?} on connector {:?}: {error}",
                    id.0.connector
                );
                output.failed_content_type = Some(raw);
                false
            }
        }
    }

    pub fn cursor_size(&self) -> Size<u32, BufferCoord> {
        self.drm.cursor_size()
    }

    pub fn has_cursor_plane(&self, id: &KmsOutputId) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|output| output.cursor_plane.is_some())
    }

    pub(crate) fn has_active_cursor_plane(&self, id: &KmsOutputId) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|output| output.current_cursor.is_some())
    }

    pub fn has_overlay_plane(&self, id: &KmsOutputId) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|output| output.overlay_plane.is_some())
    }

    pub(crate) fn has_active_overlay_plane(&self, id: &KmsOutputId) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|output| output.current_overlay.is_some())
    }

    pub(crate) fn current_overlay_slot(&self, id: &KmsOutputId) -> Option<&OverlayPlaneSlot> {
        self.outputs
            .get(id)
            .and_then(|output| output.current_overlay.as_ref())
    }

    pub(crate) fn overlay_plane_supports_format(&self, id: &KmsOutputId, format: Format) -> bool {
        self.outputs.get(id).is_some_and(|output| {
            output
                .overlay_plane
                .as_ref()
                .is_some_and(|(_, _, formats)| formats.contains(&format))
        })
    }

    pub(crate) fn test_overlay_plane(
        &self,
        id: &KmsOutputId,
        primary_fb: framebuffer::Handle,
        overlay: &OverlayPlaneSlot,
        cursor: Option<&CursorPlaneSlot>,
    ) -> Result<(), KmsError> {
        self.active()?;
        let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        let (overlay_handle, _, _) = output
            .overlay_plane
            .as_ref()
            .ok_or(KmsError::UnknownOutput)?;
        let mut planes = Vec::with_capacity(3);
        planes.push(primary_plane(&output.surface, primary_fb));
        planes.push(overlay_plane_state(*overlay_handle, Some(overlay)));
        if let Some((handle, _, _)) = &output.cursor_plane {
            planes.push(cursor::cursor_plane_state(*handle, cursor));
        }
        output
            .surface
            .test_state(planes, false)
            .map_err(KmsError::Drm)
    }

    pub(crate) fn current_framebuffer(&self, id: &KmsOutputId) -> Option<framebuffer::Handle> {
        self.outputs
            .get(id)
            .and_then(|output| output.current.as_ref().map(Scanout::framebuffer))
    }

    pub(crate) fn primary_plane_supports_format(&self, id: &KmsOutputId, format: Format) -> bool {
        self.outputs
            .get(id)
            .is_some_and(|output| output.surface.plane_info().formats.contains(&format))
    }

    pub fn output_primary_plane_formats(&self, id: &KmsOutputId) -> Option<(DrmNode, FormatSet)> {
        self.outputs
            .get(id)
            .map(|output| (self.probe.node(), output.surface.plane_info().formats.clone()))
    }

    pub(crate) fn test_direct_scanout(
        &self,
        id: &KmsOutputId,
        fb: framebuffer::Handle,
        cursor: Option<&CursorPlaneSlot>,
    ) -> Result<(), KmsError> {
        self.active()?;
        let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        let mut planes = Vec::with_capacity(3);
        planes.push(primary_plane(&output.surface, fb));
        if let Some((handle, _, _)) = &output.overlay_plane {
            planes.push(overlay_plane_state(*handle, None));
        }
        if let Some((handle, _, _)) = &output.cursor_plane {
            planes.push(cursor::cursor_plane_state(*handle, cursor));
        }
        output
            .surface
            .test_state(planes, false)
            .map_err(KmsError::Drm)
    }

    pub(crate) fn submit_direct_scanout(
        &mut self,
        id: &KmsOutputId,
        frame: DirectScanoutFrame,
        cursor: Option<Option<CursorPlaneSlot>>,
        overlay: Option<Option<OverlayPlaneSlot>>,
        allow_async: bool,
    ) -> Result<bool, KmsSubmitError<DirectScanoutFrame>> {
        let result = (|| {
            self.active()?;
            let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
            if frame.probe != self.probe {
                return Err(KmsError::DeviceInstance);
            }
            if let Some(Some(slot)) = &overlay
                && slot.0.probe != self.probe
            {
                return Err(KmsError::DeviceInstance);
            }
            let pending = self.pending.get(&id.0.crtc).unwrap();
            if pending.is_some() {
                return Err(KmsError::FramePending);
            }
            if allow_async
                && cursor_slot_unchanged(&output.current_cursor, &cursor)
                && overlay_slot_unchanged(&output.current_overlay, &overlay)
                && output.current_overlay.is_none()
                && self.try_atomic_async_flip(output, frame.framebuffer())
            {
                return Ok(true);
            }
            let mut planes = Vec::with_capacity(3);
            planes.push(primary_plane(&output.surface, frame.framebuffer()));
            if let Some((handle, _, _)) = &output.overlay_plane {
                let effective = match &overlay {
                    Some(slot) => slot.as_ref(),
                    None => output.current_overlay.as_ref(),
                };
                planes.push(overlay_plane_state(*handle, effective));
            }
            if let Some((handle, _, _)) = &output.cursor_plane {
                let effective = match &cursor {
                    Some(slot) => slot.as_ref(),
                    None => output.current_cursor.as_ref(),
                };
                planes.push(cursor::cursor_plane_state(*handle, effective));
            }
            if output.surface.commit_pending() {
                output.surface.commit(planes, true)
            } else {
                output.surface.page_flip(planes, true)
            }
            .map(|()| false)
            .map_err(KmsError::Drm)
        })();
        let tearing = match result {
            Ok(tearing) => tearing,
            Err(error) => return Err(KmsSubmitError { error, frame }),
        };
        let pending = self.pending.get_mut(&id.0.crtc).unwrap();
        *pending = Some(Submission {
            output: id.clone(),
            frame: None,
            direct_scanout: Some(frame),
            cursor,
            overlay,
            presentable: true,
        });
        Ok(tearing)
    }

    fn try_atomic_async_flip(&self, output: &KmsOutput<F>, fb: framebuffer::Handle) -> bool {
        if !self.atomic_async_flip
            || output.surface.is_legacy()
            || output.surface.commit_pending()
            || output.surface.vrr_enabled()
            || output.current.is_none()
        {
            return false;
        }
        let Some(fb_prop) = output.primary_fb_id_prop else {
            return false;
        };
        let mut req = AtomicModeReq::new();
        req.add_property(
            output.surface.plane(),
            fb_prop,
            property::Value::Framebuffer(Some(fb)),
        );
        self.drm
            .device_fd()
            .atomic_commit(
                AtomicCommitFlags::PAGE_FLIP_EVENT
                    | AtomicCommitFlags::NONBLOCK
                    | AtomicCommitFlags::PAGE_FLIP_ASYNC,
                req,
            )
            .is_ok()
    }

    /// Clock domain used by this device's DRM page-flip timestamps.
    pub fn presentation_clock(&self) -> io::Result<rustix::time::ClockId> {
        use smithay::reexports::drm::{Device, DriverCapability};
        Ok(
            if self
                .drm
                .device_fd()
                .get_driver_capability(DriverCapability::MonotonicTimestamp)?
                == 1
            {
                rustix::time::ClockId::Monotonic
            } else {
                rustix::time::ClockId::Realtime
            },
        )
    }

    pub fn pause(&mut self) {
        if self.drm.is_active() {
            for submission in self.pending.values_mut().flatten() {
                submission.presentable = false;
            }
            self.drm.pause();
        }
    }

    /// Reacquire the device and reset its planes before restoring outputs.
    /// A failed activation never leaves this owner active.
    pub fn activate(&mut self) -> Result<(), KmsError> {
        if self.drm.is_active() {
            return Ok(());
        }
        if let Err(error) = self.drm.activate(true) {
            if self.drm.is_active() {
                self.drm.pause();
            }
            return Err(KmsError::Drm(error));
        }
        // Successful reset disabled the old scanout. Keep the event records so
        // late completions cannot acknowledge a later frame on the same CRTC.
        for (id, output) in &mut self.outputs {
            output.current = None;
            output.current_cursor = None;
            output.current_overlay = None;
            output.vrr_failed_target = None;
            output.vrr_support = output
                .surface
                .vrr_supported(id.0.connector)
                .unwrap_or(VrrSupport::NotSupported);
            output.content_type_prop =
                lookup_connector_content_type(self.drm.device_fd(), id.0.connector);
            output.current_content_type = None;
            output.failed_content_type = None;
        }
        for submission in self.pending.values_mut().flatten() {
            submission.frame = None;
            submission.direct_scanout = None;
            submission.cursor = None;
            submission.overlay = None;
        }
        self.retired.clear();
        self.retired_cursors.clear();
        self.retired_overlays.clear();
        self.activation = self
            .activation
            .checked_add(1)
            .expect("KMS activation counter exhausted");
        Ok(())
    }

    pub fn create_output(
        &mut self,
        snapshot: &DrmOutputSnapshot,
        plan: &CrtcPlan,
        connector: connector::Handle,
        mode: Mode,
    ) -> Result<KmsOutputId, KmsError> {
        self.active()?;
        if snapshot.probe() != &self.probe || plan.probe() != &self.probe {
            return Err(KmsError::DeviceInstance);
        }
        let info = snapshot
            .connectors()
            .iter()
            .find(|info| info.handle == connector)
            .ok_or(KmsError::InvalidPlan(connector))?;
        let assignment = plan
            .assignments()
            .iter()
            .find(|assignment| assignment.connector == connector)
            .filter(|assignment| info.possible_crtcs.contains(&assignment.crtc))
            .ok_or(KmsError::InvalidPlan(connector))?;
        if info.state != connector::State::Connected || !info.modes.contains(&mode) {
            return Err(KmsError::ModeUnavailable(connector));
        }
        if self
            .outputs
            .keys()
            .any(|id| id.0.connector == connector || id.0.crtc == assignment.crtc)
            || self.leases.values().any(|lease| {
                lease.connectors.contains(&connector) || lease.crtcs.contains(&assignment.crtc)
            })
        {
            return Err(KmsError::OutputInUse {
                connector,
                crtc: assignment.crtc,
            });
        }
        let surface = self
            .drm
            .create_surface(assignment.crtc, mode, &[connector])
            .map_err(KmsError::Drm)?;
        let cursor_size = self.drm.cursor_size();
        let cursor_plane = (cursor_size.w > 0 && cursor_size.h > 0)
            .then(|| {
                surface.planes().cursor.iter().find_map(|plane| {
                    let supports_argb = plane.formats.iter().any(|fmt| {
                        fmt.code == Fourcc::Argb8888
                            && matches!(fmt.modifier, Modifier::Linear | Modifier::Invalid)
                    });
                    supports_argb
                        .then(|| surface.claim_plane(plane.handle).map(|claim| (plane.handle, claim, cursor_size)))
                        .flatten()
                })
            })
            .flatten();
        let primary_zpos = surface.plane_info().zpos;
        let cursor_zpos = cursor_plane.as_ref().and_then(|(handle, _, _)| {
            surface
                .planes()
                .cursor
                .iter()
                .find(|plane| plane.handle == *handle)
                .and_then(|plane| plane.zpos)
        });
        let mut overlay_candidates: Vec<_> = surface
            .planes()
            .overlay
            .iter()
            .filter(|plane| {
                plane.formats.iter().next().is_some()
                    && primary_zpos.zip(plane.zpos).is_none_or(|(p, o)| o > p)
                    && cursor_zpos.zip(plane.zpos).is_none_or(|(c, o)| o < c)
            })
            .cloned()
            .collect();
        overlay_candidates.sort_by_key(|plane| {
            let has_yuv = plane
                .formats
                .iter()
                .any(|fmt| matches!(fmt.code, Fourcc::Nv12 | Fourcc::Yuyv | Fourcc::P010));
            std::cmp::Reverse((has_yuv, plane.formats.iter().count()))
        });
        let overlay_plane = overlay_candidates.into_iter().find_map(|plane| {
            surface
                .claim_plane(plane.handle)
                .map(|claim| (plane.handle, claim, plane.formats))
        });
        let vrr_support = surface
            .vrr_supported(connector)
            .unwrap_or(VrrSupport::NotSupported);
        let content_type_prop = lookup_connector_content_type(self.drm.device_fd(), connector);
        let primary_fb_id_prop =
            lookup_plane_property(self.drm.device_fd(), surface.plane(), "FB_ID");
        let id = KmsOutputId(Rc::new(OutputIdentity {
            connector,
            crtc: assignment.crtc,
        }));
        self.pending.entry(assignment.crtc).or_default();
        self.outputs.insert(
            id.clone(),
            KmsOutput {
                surface,
                current: None,
                cursor_plane,
                cursor_cache: None,
                current_cursor: None,
                overlay_plane,
                current_overlay: None,
                vrr_support,
                vrr_failed_target: None,
                content_type_prop,
                current_content_type: None,
                failed_content_type: None,
                primary_fb_id_prop,
            },
        );
        Ok(id)
    }

    pub fn output(&self, id: &KmsOutputId) -> Option<KmsOutputInfo> {
        self.outputs.get(id).map(|output| KmsOutputInfo {
            connector: id.0.connector,
            crtc: output.surface.crtc(),
            pending_mode: output.surface.pending_mode(),
        })
    }

    /// Validate a complete primary-plane framebuffer with atomic TEST_ONLY.
    /// This does not submit the frame or update presentation state.
    pub fn test_output(&self, id: &KmsOutputId, fb: framebuffer::Handle) -> Result<(), KmsError> {
        self.active()?;
        let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        output
            .surface
            .test_state([primary_plane(&output.surface, fb)], true)
            .map_err(KmsError::Drm)
    }

    pub(super) fn stage_mode(&self, id: &KmsOutputId, mode: Mode) -> Result<(), KmsError> {
        self.active()?;
        let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        if self.pending[&id.crtc()].is_some() {
            return Err(KmsError::FramePending);
        }
        output.surface.use_mode(mode).map_err(KmsError::Drm)
    }

    /// Test or commit the staged mode with a known cleared primary framebuffer.
    /// The old front buffer remains owned until a successful modeset.
    pub(super) fn commit_staged_mode(
        &mut self,
        id: &KmsOutputId,
        same_size: bool,
        test_only: bool,
    ) -> Result<(), KmsError> {
        let output = self.outputs.get_mut(id).unwrap();
        if same_size && let Some(current) = &output.current {
            let mut planes = Vec::with_capacity(2);
            planes.push(primary_plane(&output.surface, current.framebuffer()));
            if let Some((handle, _, _)) = &output.overlay_plane {
                planes.push(overlay_plane_state(*handle, None));
            }
            if test_only {
                return output
                    .surface
                    .test_state(planes, true)
                    .map_err(KmsError::Drm);
            }
            output.surface.commit(planes, false).map_err(KmsError::Drm)?;
            output.current_overlay = None;
            return Ok(());
        }
        let mode = output.surface.pending_mode();
        let frame = ModeBuffer::black(self.drm.device_fd(), mode).map_err(KmsError::ModeBuffer)?;
        let mut planes = Vec::with_capacity(2);
        planes.push(primary_plane(&output.surface, frame.framebuffer));
        if let Some((handle, _, _)) = &output.overlay_plane {
            planes.push(overlay_plane_state(*handle, None));
        }
        if test_only {
            output
                .surface
                .test_state(planes, true)
                .map_err(KmsError::Drm)
        } else {
            output
                .surface
                .commit(planes, false)
                .map_err(KmsError::Drm)?;
            output.current = Some(Scanout::Modeset(frame));
            output.current_overlay = None;
            Ok(())
        }
    }

    pub(super) fn restore_pending_mode(
        &self,
        id: &KmsOutputId,
        previous: Mode,
    ) -> Result<(), DrmError> {
        self.outputs[id].surface.use_mode(previous)
    }

    /// Validate and prepare a hardware cursor plane update for `id`.
    /// Returns `None` when the output has no cursor plane, the bitmap does not fit,
    /// allocation fails, or atomic `TEST_ONLY` rejects the plane configuration.
    pub(crate) fn prepare_hardware_cursor(
        &mut self,
        id: &KmsOutputId,
        bitmap: Option<&HardwareCursorBitmap>,
        test_primary_fb: framebuffer::Handle,
    ) -> Option<PreparedCursor> {
        if !self.drm.is_active() {
            return None;
        }
        let device_fd = self.drm.device_fd().clone();
        let output = self.outputs.get_mut(id)?;
        let (handle, _, cursor_size) = output.cursor_plane.as_ref()?;
        let handle = *handle;
        let cursor_size = *cursor_size;

        let next_slot = match bitmap {
            None => None,
            Some(bitmap) => {
                let scale_bits = bitmap.scale.to_bits();
                let fb = if let Some(cached) = output
                    .cursor_cache
                    .as_ref()
                    .filter(|cached| cached.key == bitmap.key && cached.scale_bits == scale_bits)
                {
                    Rc::clone(&cached.fb)
                } else {
                    let pixels = cursor::rasterize_cursor_argb(
                        &bitmap.argb,
                        bitmap.width,
                        bitmap.height,
                        bitmap.scale,
                        cursor_size.w,
                        cursor_size.h,
                    )?;
                    let fb = Rc::new(
                        cursor::CursorFramebuffer::from_pixels(&device_fd, cursor_size, &pixels)
                            .ok()?,
                    );
                    output.cursor_cache = Some(cursor::CursorUpload {
                        fb: Rc::clone(&fb),
                        key: bitmap.key,
                        scale_bits,
                    });
                    fb
                };
                Some(CursorPlaneSlot {
                    fb,
                    position: bitmap.location,
                })
            }
        };

        let planes = [
            primary_plane(&output.surface, test_primary_fb),
            cursor::cursor_plane_state(handle, next_slot.as_ref()),
        ];
        if output.surface.test_state(planes, false).is_err() {
            return None;
        }

        let changed = match (&output.current_cursor, &next_slot) {
            (None, None) => false,
            (Some(cur), Some(next)) => !cur.same_state(next),
            _ => true,
        };
        Some(PreparedCursor {
            slot: next_slot,
            changed,
        })
    }

    /// Submit one completed frame. This never waits for rendering: an unfinished
    /// sync point returns RenderingPending with ownership intact. Use
    /// FrameCompletion to retry after GPU completion. Successful submission retains the frame
    /// until replacement or output teardown, not merely until its page flip.
    pub fn submit_output(
        &mut self,
        id: &KmsOutputId,
        frame: F,
        sync: &SyncPoint,
    ) -> Result<&F, KmsSubmitError<F>> {
        self.submit_output_with_planes(id, frame, sync, None, None, false)
            .map(|(frame, _)| frame)
    }

    pub(crate) fn submit_output_with_planes(
        &mut self,
        id: &KmsOutputId,
        frame: F,
        sync: &SyncPoint,
        cursor: Option<Option<CursorPlaneSlot>>,
        overlay: Option<Option<OverlayPlaneSlot>>,
        allow_async: bool,
    ) -> Result<(&F, bool), KmsSubmitError<F>> {
        let result = (|| {
            self.active()?;
            let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
            if frame.probe() != &self.probe {
                return Err(KmsError::DeviceInstance);
            }
            if let Some(Some(slot)) = &overlay
                && slot.0.probe != self.probe
            {
                return Err(KmsError::DeviceInstance);
            }
            let pending = self.pending.get(&id.0.crtc).unwrap();
            if pending.is_some() {
                return Err(KmsError::FramePending);
            }
            if !sync.is_reached() {
                return Err(KmsError::RenderingPending);
            }
            if allow_async
                && cursor_slot_unchanged(&output.current_cursor, &cursor)
                && overlay_slot_unchanged(&output.current_overlay, &overlay)
                && output.current_overlay.is_none()
                && self.try_atomic_async_flip(output, *frame.as_ref())
            {
                return Ok(true);
            }
            let primary = primary_plane(&output.surface, *frame.as_ref());
            let mut planes = Vec::with_capacity(3);
            planes.push(primary);
            if let Some((handle, _, _)) = &output.overlay_plane {
                let effective = match &overlay {
                    Some(slot) => slot.as_ref(),
                    None => output.current_overlay.as_ref(),
                };
                planes.push(overlay_plane_state(*handle, effective));
            }
            if let Some((handle, _, _)) = &output.cursor_plane {
                let effective = match &cursor {
                    Some(slot) => slot.as_ref(),
                    None => output.current_cursor.as_ref(),
                };
                planes.push(cursor::cursor_plane_state(*handle, effective));
            }
            if output.surface.commit_pending() {
                output.surface.commit(planes, true)
            } else {
                output.surface.page_flip(planes, true)
            }
            .map(|()| false)
            .map_err(KmsError::Drm)
        })();
        let tearing = match result {
            Ok(tearing) => tearing,
            Err(error) => return Err(KmsSubmitError { error, frame }),
        };
        let pending = self.pending.get_mut(&id.0.crtc).unwrap();
        *pending = Some(Submission {
            output: id.clone(),
            frame: Some(frame),
            direct_scanout: None,
            cursor,
            overlay,
            presentable: true,
        });
        Ok((pending.as_ref().unwrap().frame.as_ref().unwrap(), tearing))
    }

    pub fn remove_output(&mut self, id: &KmsOutputId) -> Result<(), KmsError> {
        let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        if self.drm.is_active() {
            output.surface.clear().map_err(KmsError::Drm)?;
        }
        let output = self.outputs.remove(id).unwrap();
        let pending = self.pending.get_mut(&id.0.crtc).unwrap();
        let (frame, direct_scanout, pending_cursor, pending_overlay) = pending
            .as_mut()
            .map(|submission| {
                submission.presentable = false;
                (
                    submission.frame.take(),
                    submission.direct_scanout.take(),
                    submission.cursor.take().flatten(),
                    submission.overlay.take().flatten(),
                )
            })
            .unwrap_or((None, None, None, None));
        if !self.drm.is_active() {
            // Pausing releases master but does not prove scanout has stopped.
            self.retired.extend(output.current);
            self.retired.extend(frame.map(Scanout::Rendered));
            self.retired
                .extend(direct_scanout.map(Scanout::DirectScanout));
            self.retired_cursors.extend(output.current_cursor);
            self.retired_cursors.extend(pending_cursor);
            self.retired_overlays.extend(output.current_overlay);
            self.retired_overlays.extend(pending_overlay);
        }
        Ok(())
    }

    /// Stop scanout while retaining this output's identity, mode and connector.
    /// Drain a pending page flip before retrying: its event must keep ownership
    /// of the original submission. The next submitted frame re-enables scanout.
    pub fn clear_output(&mut self, id: &KmsOutputId) -> Result<(), KmsError> {
        self.active()?;
        let output = self.outputs.get_mut(id).ok_or(KmsError::UnknownOutput)?;
        if self.pending.get(&id.0.crtc).unwrap().is_some() {
            return Err(KmsError::FramePending);
        }
        output.surface.clear().map_err(KmsError::Drm)?;
        output.current = None;
        output.current_cursor = None;
        output.current_overlay = None;
        Ok(())
    }

    /// Request a completion event for unchanged content without advancing a
    /// swapchain's buffer age. The current framebuffer stays owned throughout.
    pub fn pace_output(&mut self, id: &KmsOutputId) -> Result<(), KmsError> {
        self.pace_output_with_planes(id, None, None)
    }

    pub(crate) fn pace_output_with_planes(
        &mut self,
        id: &KmsOutputId,
        cursor: Option<Option<CursorPlaneSlot>>,
        overlay: Option<Option<OverlayPlaneSlot>>,
    ) -> Result<(), KmsError> {
        self.active()?;
        let output = self.outputs.get(id).ok_or(KmsError::UnknownOutput)?;
        if let Some(Some(slot)) = &overlay
            && slot.0.probe != self.probe
        {
            return Err(KmsError::DeviceInstance);
        }
        let pending = self.pending.get_mut(&id.0.crtc).unwrap();
        if pending.is_some() {
            return Err(KmsError::FramePending);
        }
        let frame = output.current.as_ref().ok_or(KmsError::NoCurrentFrame)?;
        let mut planes = Vec::with_capacity(3);
        planes.push(primary_plane(&output.surface, frame.framebuffer()));
        if let Some((handle, _, _)) = &output.overlay_plane {
            let effective = match &overlay {
                Some(slot) => slot.as_ref(),
                None => output.current_overlay.as_ref(),
            };
            planes.push(overlay_plane_state(*handle, effective));
        }
        if let Some((handle, _, _)) = &output.cursor_plane {
            let effective = match &cursor {
                Some(slot) => slot.as_ref(),
                None => output.current_cursor.as_ref(),
            };
            planes.push(cursor::cursor_plane_state(*handle, effective));
        }
        if output.surface.commit_pending() {
            output.surface.commit(planes, true)
        } else {
            output.surface.page_flip(planes, true)
        }
        .map_err(KmsError::Drm)?;
        *pending = Some(Submission {
            output: id.clone(),
            frame: None,
            direct_scanout: None,
            cursor,
            overlay,
            presentable: true,
        });
        Ok(())
    }

    pub(super) fn complete(&mut self, crtc: crtc::Handle, metadata: DrmEventMetadata) -> KmsEvent {
        let Some(submission) = self.pending.get_mut(&crtc).and_then(Option::take) else {
            return KmsEvent::Error(KmsError::UnexpectedPageFlip(crtc));
        };
        if let Some(frame) = submission.frame {
            // Removal already moved or released the frame. A remaining frame
            // always belongs to a live output, even while the device is paused.
            self.outputs.get_mut(&submission.output).unwrap().current =
                Some(Scanout::Rendered(frame));
        } else if let Some(direct) = submission.direct_scanout {
            self.outputs.get_mut(&submission.output).unwrap().current =
                Some(Scanout::DirectScanout(direct));
        }
        if let Some(cursor) = submission.cursor
            && let Some(output) = self.outputs.get_mut(&submission.output)
        {
            output.current_cursor = cursor;
        }
        if let Some(overlay) = submission.overlay
            && let Some(output) = self.outputs.get_mut(&submission.output)
        {
            output.current_overlay = overlay;
        }
        if submission.presentable && self.drm.is_active() {
            KmsEvent::Presented {
                output: submission.output,
                metadata,
            }
        } else {
            KmsEvent::Discarded {
                output: submission.output,
            }
        }
    }

    fn active(&self) -> Result<(), KmsError> {
        if self.drm.is_active() {
            Ok(())
        } else {
            Err(KmsError::Inactive)
        }
    }
}

fn lookup_plane_property(
    fd: &DrmDeviceFd,
    plane: plane::Handle,
    name: &str,
) -> Option<property::Handle> {
    let props = fd.get_properties(plane).ok()?;
    for (handle, _) in props {
        let info = fd.get_property(handle).ok()?;
        if info.name().to_str().ok() == Some(name) {
            return Some(handle);
        }
    }
    None
}

fn lookup_connector_content_type(
    fd: &DrmDeviceFd,
    connector: connector::Handle,
) -> Option<ContentTypeProperty> {
    let props = fd.get_properties(connector).ok()?;
    for (handle, _) in props {
        let info = fd.get_property(handle).ok()?;
        if info.name().to_str().ok() != Some("content type") {
            continue;
        }
        let property::ValueType::Enum(values) = info.value_type() else {
            return None;
        };
        let mut parsed = ContentTypeProperty {
            handle,
            no_data: None,
            graphics: None,
            photo: None,
            cinema: None,
            game: None,
        };
        for item in values.values().1 {
            match item.name().to_str().ok() {
                Some("No Data") => parsed.no_data = Some(item.value()),
                Some("Graphics") => parsed.graphics = Some(item.value()),
                Some("Photo") => parsed.photo = Some(item.value()),
                Some("Cinema") => parsed.cinema = Some(item.value()),
                Some("Game") => parsed.game = Some(item.value()),
                _ => {}
            }
        }
        return (parsed.no_data.is_some()
            || parsed.graphics.is_some()
            || parsed.photo.is_some()
            || parsed.cinema.is_some()
            || parsed.game.is_some())
        .then_some(parsed);
    }
    None
}

fn cursor_slot_unchanged(
    current: &Option<CursorPlaneSlot>,
    next: &Option<Option<CursorPlaneSlot>>,
) -> bool {
    match next {
        None => true,
        Some(None) => current.is_none(),
        Some(Some(next)) => current.as_ref().is_some_and(|cur| cur.same_state(next)),
    }
}

fn overlay_slot_unchanged(
    current: &Option<OverlayPlaneSlot>,
    next: &Option<Option<OverlayPlaneSlot>>,
) -> bool {
    match next {
        None => true,
        Some(None) => current.is_none(),
        Some(Some(next)) => current.as_ref().is_some_and(|cur| cur.same_state(next)),
    }
}

fn overlay_plane_state(
    handle: plane::Handle,
    slot: Option<&OverlayPlaneSlot>,
) -> PlaneState<'static> {
    PlaneState {
        handle,
        config: slot.map(|slot| PlaneConfig {
            src: slot.0.src,
            dst: slot.0.dst,
            transform: slot.0.transform,
            alpha: slot.0.alpha,
            damage_clips: None,
            fb: *slot.0.fb.as_ref(),
            fence: None,
        }),
    }
}

fn primary_plane(surface: &DrmSurface, fb: framebuffer::Handle) -> PlaneState<'static> {
    let (width, height) = surface.pending_mode().size();
    PlaneState {
        handle: surface.plane(),
        config: Some(PlaneConfig {
            src: Rectangle::from_size((f64::from(width), f64::from(height)).into()),
            dst: Rectangle::from_size((i32::from(width), i32::from(height)).into()),
            transform: Transform::Normal,
            alpha: 1.,
            damage_clips: None,
            fb,
            fence: None,
        }),
    }
}

#[derive(Debug)]
pub enum KmsEvent {
    Presented {
        output: KmsOutputId,
        metadata: DrmEventMetadata,
    },
    Discarded {
        output: KmsOutputId,
    },
    Error(KmsError),
}

/// Opening this source acquires DRM master and resets the owned device. The
/// caller owns device access, normally through an active seat lease, and must
/// register the source before submitting frames. It must never be opened over
/// another live desktop.
#[derive(Debug)]
pub struct KmsSource<F> {
    device: KmsDevice<F>,
    notifier: DrmDeviceNotifier,
}

impl<F: KmsFramebuffer> KmsSource<F> {
    pub fn new(fd: DeviceFd, probe: DrmProbe) -> Result<Self, KmsError> {
        let node = DrmNode::from_file(&fd).map_err(KmsError::Node)?;
        if node.ty() != NodeType::Primary || node != probe.node() {
            return Err(KmsError::DeviceInstance);
        }
        let fd = DrmDeviceFd::new_master(fd).map_err(KmsError::Master)?;
        let (drm, notifier) = DrmDevice::new_atomic(fd, true).map_err(KmsError::Drm)?;
        let atomic_async_flip = drm
            .device_fd()
            .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
            .is_ok_and(|value| value != 0);
        Ok(Self {
            device: KmsDevice {
                outputs: HashMap::new(),
                leases: HashMap::new(),
                pending: HashMap::new(),
                retired: Vec::new(),
                retired_cursors: Vec::new(),
                retired_overlays: Vec::new(),
                drm,
                probe,
                activation: 0,
                atomic_async_flip,
            },
            notifier,
        })
    }

    pub fn device(&self) -> &KmsDevice<F> {
        &self.device
    }
    pub fn device_mut(&mut self) -> &mut KmsDevice<F> {
        &mut self.device
    }

    pub(super) fn into_parts(self) -> (KmsDevice<F>, DrmDeviceNotifier) {
        (self.device, self.notifier)
    }
}

impl<F: KmsFramebuffer> EventSource for KmsSource<F> {
    type Event = KmsEvent;
    type Metadata = KmsDevice<F>;
    type Ret = ();
    type Error = io::Error;

    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: C,
    ) -> Result<PostAction, io::Error>
    where
        C: FnMut(KmsEvent, &mut Self::Metadata),
    {
        self.notifier
            .process_events(readiness, token, |event, metadata| {
                let event = match event {
                    DrmEvent::VBlank(crtc) => self.device.complete(
                        crtc,
                        metadata.expect("page flip events carry timing metadata"),
                    ),
                    DrmEvent::Error(error) => KmsEvent::Error(KmsError::Drm(error)),
                };
                callback(event, &mut self.device);
            })
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.notifier.register(poll, factory)
    }
    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.notifier.reregister(poll, factory)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.notifier.unregister(poll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drm_content_type_property_maps_wayland_hints_and_falls_back_cleanly() {
        let prop = ContentTypeProperty {
            handle: property::Handle::from(std::num::NonZeroU32::new(1).unwrap()),
            no_data: Some(0),
            graphics: Some(1),
            photo: Some(2),
            cinema: Some(3),
            game: Some(4),
        };
        assert_eq!(prop.value_for(ContentType::None), Some(0));
        assert_eq!(prop.value_for(ContentType::Photo), Some(2));
        assert_eq!(prop.value_for(ContentType::Video), Some(3));
        assert_eq!(prop.value_for(ContentType::Game), Some(4));

        // Partial enum (driver omits Game) falls back to No Data instead of guessing.
        let partial = ContentTypeProperty {
            game: None,
            ..prop
        };
        assert_eq!(partial.value_for(ContentType::Game), Some(0));
    }

    #[test]
    fn lease_crtc_selection_avoids_desktop_and_leased_crtcs_across_multi_connector_requests() {
        let c1 = crtc::Handle::from(NonZeroU32::new(10).unwrap());
        let c2 = crtc::Handle::from(NonZeroU32::new(20).unwrap());
        let c3 = crtc::Handle::from(NonZeroU32::new(30).unwrap());

        // Single connector skips desktop-occupied CRTC c1 and selects free c2.
        assert_eq!(pick_lease_crtcs(&[&[c1, c2]], &[c1]), Some(vec![c2]));

        // Multi-connector headset needs backtracking: connector 0 can use c2 or c3,
        // connector 1 can only use c2 -> connector 0 must take c3 so connector 1 gets c2.
        assert_eq!(
            pick_lease_crtcs(&[&[c1, c2, c3], &[c1, c2]], &[c1]),
            Some(vec![c3, c2])
        );

        // When no distinct free CRTCs remain, selection fails cleanly.
        assert_eq!(pick_lease_crtcs(&[&[c1, c2], &[c2]], &[c1]), None);
    }
}

fn pick_lease_crtcs(
    possible_per_connector: &[&[crtc::Handle]],
    excluded_crtcs: &[crtc::Handle],
) -> Option<Vec<crtc::Handle>> {
    fn search(
        possible_per_connector: &[&[crtc::Handle]],
        excluded_crtcs: &[crtc::Handle],
        chosen: &mut Vec<crtc::Handle>,
    ) -> bool {
        let index = chosen.len();
        if index == possible_per_connector.len() {
            return true;
        }
        for &crtc in possible_per_connector[index] {
            if excluded_crtcs.contains(&crtc) || chosen.contains(&crtc) {
                continue;
            }
            chosen.push(crtc);
            if search(possible_per_connector, excluded_crtcs, chosen) {
                return true;
            }
            chosen.pop();
        }
        false
    }
    let mut chosen = Vec::with_capacity(possible_per_connector.len());
    search(possible_per_connector, excluded_crtcs, &mut chosen).then_some(chosen)
}
