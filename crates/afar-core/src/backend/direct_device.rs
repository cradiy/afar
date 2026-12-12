use std::{collections::HashMap, fmt, io, time::Duration};

use smithay::{
    backend::{
        drm::{DrmDeviceNotifier, DrmError, DrmEvent},
        renderer::{Color32F, gles::GlesRenderer},
        session::Event as SeatEvent,
    },
    reexports::{
        calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        drm::control::{Mode, connector},
    },
    utils::DeviceFd,
};

use super::{
    CrtcPlan, DeviceRenderer, DeviceRendererError, DirectFrame, DirectOutput, DirectOutputError,
    DirectProgress, DrmOutputSnapshot, DrmProbe, DrmProbeKind, GbmFrame, KmsDevice, KmsError,
    KmsEvent, KmsOutputId, KmsSource,
};
use crate::{composition::OutputGeometry, wayland::WaylandServer};

#[derive(Debug)]
pub enum DirectDeviceError {
    Kms(KmsError),
    Renderer(DeviceRendererError),
    Output(DirectOutputError),
    ModeRollback(DrmError),
}

impl fmt::Display for DirectDeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kms(error) => error.fmt(f),
            Self::Renderer(error) => error.fmt(f),
            Self::Output(error) => error.fmt(f),
            Self::ModeRollback(error) => write!(f, "could not restore pending DRM mode: {error}"),
        }
    }
}

impl std::error::Error for DirectDeviceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Kms(error) => Some(error),
            Self::Renderer(error) => Some(error),
            Self::Output(error) => Some(error),
            Self::ModeRollback(error) => Some(error),
        }
    }
}

/// Outputs sharing one DRM device and renderer. Output retirement precedes KMS
/// restoration, then renderer destruction. The seat source outlives this owner
/// and any asynchronous discovery or GPU work retaining its device lease.
pub struct DirectDevice {
    outputs: HashMap<KmsOutputId, DirectOutput>,
    kms: KmsDevice<GbmFrame>,
    graphics: DeviceRenderer,
}

pub struct DirectDeviceSource {
    device: DirectDevice,
    notifier: DrmDeviceNotifier,
}

impl DirectDeviceSource {
    /// fd comes from the seat; discovery and rendering share this open device.
    pub fn new(fd: DeviceFd, probe: DrmProbe) -> Result<Self, DirectDeviceError> {
        Self::new_with_render_node(fd, probe, None)
    }

    /// Opens KMS on `fd` while optionally using a separate `render_fd` for
    /// primary GLES rendering and Wayland DMA-BUF advertisement.
    pub fn new_with_render_node(
        fd: DeviceFd,
        probe: DrmProbe,
        render_fd: Option<DeviceFd>,
    ) -> Result<Self, DirectDeviceError> {
        let kms = KmsSource::new(fd.clone(), probe).map_err(DirectDeviceError::Kms)?;
        let graphics = DeviceRenderer::new_with_render_node(fd, render_fd)
            .map_err(DirectDeviceError::Renderer)?;
        let (kms, notifier) = kms.into_parts();
        Ok(Self {
            device: DirectDevice {
                outputs: HashMap::new(),
                kms,
                graphics,
            },
            notifier,
        })
    }

    pub fn device(&self) -> &DirectDevice {
        &self.device
    }

    pub fn device_mut(&mut self) -> &mut DirectDevice {
        &mut self.device
    }
}

impl DirectDevice {
    /// Install hardware gamma for this CRTC without emulating unsupported devices.
    pub fn enable_gamma_control(
        &self,
        id: &KmsOutputId,
        server: &mut WaylandServer,
    ) -> io::Result<bool> {
        let output = self
            .kms
            .output(id)
            .ok_or_else(|| io::Error::other("gamma output has been retired"))?;
        let Some(device) = super::GammaDevice::new(self.kms.device_fd(), output.crtc)? else {
            return Ok(false);
        };
        server.enable_gamma_control(device)?;
        Ok(true)
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.graphics.renderer()
    }

    pub fn is_cross_gpu(&self) -> bool {
        self.graphics.is_cross_gpu()
    }

    pub fn render_node(&self) -> smithay::backend::drm::DrmNode {
        self.graphics.node()
    }

    /// Install native capture only when readback and real monotonic presentation are available.
    pub fn enable_output_capture(&mut self, server: &mut WaylandServer) -> io::Result<()> {
        if self.kms.presentation_clock()? != rustix::time::ClockId::Monotonic {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "capture requires monotonic DRM presentation timestamps",
            ));
        }
        super::capture::probe(self.renderer())?;
        server.enable_output_capture();
        super::capture::enable_dma(self.renderer(), server);
        Ok(())
    }

    /// Advertise `wp_tearing_control_manager_v1` only when the active DRM
    /// device supports atomic asynchronous page flips.
    pub fn sync_tearing_control(&self, server: &mut WaylandServer) {
        if self.kms.supports_async_page_flip() {
            server.enable_tearing_control();
        } else {
            server.disable_tearing_control();
        }
    }

    /// Register this output's primary-plane scanout formats and VRR hardware
    /// capability with `server` for DMA-BUF `SCANOUT` feedback and
    /// `zwlr_output_management_v1` v4 `adaptive_sync`.
    pub fn sync_output_scanout_feedback(
        &self,
        id: &KmsOutputId,
        identity: &smithay::output::WeakOutput,
        server: &mut WaylandServer,
    ) {
        if !self.graphics.is_cross_gpu()
            && let Some((node, formats)) = self.kms.output_primary_plane_formats(id)
        {
            server.set_output_scanout_formats(identity, node, formats);
        }
        let vrr_supported = self
            .kms
            .output_vrr_support(id)
            .is_some_and(|support| !matches!(support, smithay::backend::drm::VrrSupport::NotSupported));
        server.set_output_vrr_supported(identity, vrr_supported);
    }

    pub fn dmabuf_capabilities(&mut self) -> io::Result<crate::wayland::DmabufCapabilities> {
        self.graphics.dmabuf_capabilities()
    }

    pub fn explicit_sync_capabilities(
        &mut self,
    ) -> io::Result<crate::wayland::ExplicitSyncCapabilities> {
        self.graphics.explicit_sync_capabilities()
    }

    /// Standard output metadata remains available without exposing mutable KMS
    /// state that could bypass the device's admission and suspension ordering.
    pub fn kms(&self) -> &KmsDevice<GbmFrame> {
        &self.kms
    }

    pub fn leased_crtcs(&self) -> Vec<smithay::reexports::drm::control::crtc::Handle> {
        self.kms.leased_crtcs()
    }

    pub fn create_drm_lease(
        &mut self,
        request_id: u64,
        snapshot: &DrmOutputSnapshot,
        connectors: &[connector::Handle],
    ) -> Result<std::os::fd::OwnedFd, DirectDeviceError> {
        self.kms
            .create_drm_lease(request_id, snapshot, connectors)
            .map_err(DirectDeviceError::Kms)
    }

    pub fn revoke_drm_lease(&mut self, request_id: u64) -> bool {
        self.kms.revoke_drm_lease(request_id)
    }

    pub fn revoke_drm_leases_for_connector(&mut self, connector: connector::Handle) -> Vec<u64> {
        self.kms.revoke_drm_leases_for_connector(connector)
    }

    pub fn revoke_all_drm_leases(&mut self) -> Vec<u64> {
        self.kms.revoke_all_drm_leases()
    }

    pub fn configure_output(
        &mut self,
        snapshot: &DrmOutputSnapshot,
        plan: &CrtcPlan,
        connector: connector::Handle,
        mode: Mode,
        geometry: OutputGeometry,
    ) -> Result<KmsOutputId, DirectDeviceError> {
        let id = self
            .kms
            .create_output(snapshot, plan, connector, mode)
            .map_err(DirectDeviceError::Kms)?;
        let output = match DirectOutput::new(&self.kms, &id, &mut self.graphics, geometry) {
            Ok(output) => output,
            Err(error) => {
                self.kms
                    .remove_output(&id)
                    .map_err(DirectDeviceError::Kms)?;
                return Err(DirectDeviceError::Output(DirectOutputError::Output(error)));
            }
        };
        self.outputs.insert(id.clone(), output);
        Ok(id)
    }

    /// Physical removal ends scanout ownership. Keep this device and any GPU
    /// completion alive until rendering finishes; do not restore vanished CRTCs.
    pub fn unplug(&mut self) {
        for output in self.outputs.values_mut() {
            output.close();
        }
        self.kms.pause();
    }

    pub fn remove_output(&mut self, id: &KmsOutputId) -> Result<(), DirectDeviceError> {
        let output = self
            .outputs
            .get_mut(id)
            .ok_or(DirectDeviceError::Kms(KmsError::UnknownOutput))?;
        output.close();
        self.kms.remove_output(id).map_err(DirectDeviceError::Kms)?;
        self.outputs.remove(id);
        Ok(())
    }

    /// Validate an advertised timing and its swapchain, then perform a synchronous
    /// modeset for this CRTC. A test never changes the visible mode.
    pub fn configure_output_mode(
        &mut self,
        id: &KmsOutputId,
        snapshot: &DrmOutputSnapshot,
        requested: smithay::output::Mode,
        test_only: bool,
    ) -> Result<(), DirectDeviceError> {
        let kms_error = DirectDeviceError::Kms;
        let previous = self
            .kms
            .output(id)
            .ok_or(kms_error(KmsError::UnknownOutput))?;
        if snapshot.probe() != self.kms.probe() {
            return Err(kms_error(KmsError::DeviceInstance));
        }
        let next = snapshot
            .connectors()
            .iter()
            .find(|connector| connector.handle == previous.connector)
            .and_then(|connector| {
                connector
                    .modes
                    .iter()
                    .copied()
                    .find(|mode| smithay::output::Mode::from(*mode) == requested)
            })
            .ok_or(kms_error(KmsError::ModeUnavailable(previous.connector)))?;
        let output = self.outputs.get_mut(id).unwrap();
        output.check_mode_change().map_err(kms_error)?;
        self.kms.stage_mode(id, next).map_err(kms_error)?;
        let geometry = OutputGeometry {
            size: requested.size,
            scale: 1.0.into(),
            transform: smithay::utils::Transform::Normal,
        };
        let candidate = (|| {
            let buffers = super::GbmOutput::new(&self.kms, id, &mut self.graphics, geometry)
                .map_err(|error| DirectDeviceError::Output(DirectOutputError::Output(error)))?;
            self.kms
                .commit_staged_mode(id, next.size() == previous.pending_mode.size(), test_only)
                .map_err(kms_error)?;
            Ok(buffers)
        })();
        if test_only || candidate.is_err() {
            self.kms
                .restore_pending_mode(id, previous.pending_mode)
                .map_err(DirectDeviceError::ModeRollback)?;
        }
        let buffers = candidate?;
        if !test_only {
            output.install_mode(buffers, geometry);
        }
        Ok(())
    }

    /// Change rendering admission for this output. Disabling completes
    /// the KMS clear before releasing its displayed buffer. A pending page flip
    /// must be dispatched before retrying. Enabling requires a fresh repaint.
    pub fn set_output_enabled(
        &mut self,
        id: &KmsOutputId,
        enabled: bool,
    ) -> Result<bool, DirectDeviceError> {
        let output = self
            .outputs
            .get_mut(id)
            .ok_or(DirectDeviceError::Kms(KmsError::UnknownOutput))?;
        output
            .set_enabled(&mut self.kms, enabled)
            .map_err(DirectDeviceError::Kms)
    }

    /// Confirm an outstanding lock without waking an output whose scanout is
    /// already cleared and whose rendering admission remains disabled.
    pub fn confirm_lock_on_disabled_output(
        &self,
        id: &KmsOutputId,
        server: &mut WaylandServer,
        identity: &smithay::output::WeakOutput,
    ) {
        if let Some(output) = self.outputs.get(id) {
            output.confirm_lock_on_disabled_output(&self.kms, server, identity);
        }
    }

    /// Call synchronously from SeatSource, before it acknowledges disable.
    /// Outstanding GPU work still retires through its completion source.
    pub fn seat_event(&mut self, event: SeatEvent) -> Result<bool, DirectDeviceError> {
        match event {
            SeatEvent::PauseSession => {
                for output in self.outputs.values_mut() {
                    output.suspend();
                }
                self.kms.pause();
                Ok(false)
            }
            SeatEvent::ActivateSession => {
                self.kms.activate().map_err(DirectDeviceError::Kms)?;
                self.kms.probe().request(DrmProbeKind::Refresh);
                let mut redraw = false;
                for output in self.outputs.values_mut() {
                    redraw |= output.resume();
                }
                Ok(redraw)
            }
        }
    }

    #[must_use]
    pub fn request_update(&mut self, id: &KmsOutputId) -> bool {
        self.outputs
            .get_mut(id)
            .is_some_and(DirectOutput::request_update)
    }

    pub fn frame_requested(&self, id: &KmsOutputId) -> bool {
        self.outputs
            .get(id)
            .is_some_and(DirectOutput::frame_requested)
    }

    pub fn render(
        &mut self,
        id: &KmsOutputId,
        identity: Option<&smithay::output::WeakOutput>,
        server: &mut WaylandServer,
        clear: Color32F,
        cursor: super::CursorElements,
    ) -> Result<Option<DirectFrame>, DirectDeviceError> {
        let output = self
            .outputs
            .get_mut(id)
            .ok_or(DirectDeviceError::Kms(KmsError::UnknownOutput))?;
        output
            .render(
                &mut self.kms,
                &mut self.graphics,
                identity,
                server,
                clear,
                cursor,
            )
            .map_err(DirectDeviceError::Output)
    }

    pub fn gpu_ready(&mut self, frame: DirectFrame) -> Result<DirectProgress, DirectDeviceError> {
        let Some(output) = self.outputs.get_mut(frame.output_id()) else {
            // The output can disappear while its GPU completion is registered.
            return Ok(DirectProgress::default());
        };
        output
            .gpu_ready(frame, &mut self.kms)
            .map_err(DirectDeviceError::Output)
    }

    pub fn kms_event(
        &mut self,
        event: KmsEvent,
        server: &mut WaylandServer,
        time: Duration,
    ) -> Result<DirectProgress, DirectDeviceError> {
        if let KmsEvent::Error(error) = event {
            for output in self.outputs.values_mut() {
                output.close();
            }
            return Err(DirectDeviceError::Kms(error));
        }
        let crtc = match &event {
            KmsEvent::Presented { output, .. } | KmsEvent::Discarded { output } => output.crtc(),
            KmsEvent::Error(_) => unreachable!(),
        };
        // A retired output's completion can unblock its replacement on the same CRTC.
        let Some(output) = self
            .outputs
            .iter_mut()
            .find_map(|(id, output)| (id.crtc() == crtc).then_some(output))
        else {
            return Ok(DirectProgress::default());
        };
        output
            .kms_event(event, &mut self.kms, server, &mut self.graphics, time)
            .map_err(DirectDeviceError::Output)
    }
}

impl EventSource for DirectDeviceSource {
    type Event = KmsEvent;
    type Metadata = DirectDevice;
    type Ret = ();
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, io::Error>
    where
        F: FnMut(KmsEvent, &mut DirectDevice),
    {
        self.notifier
            .process_events(readiness, token, |event, metadata| {
                let event = match event {
                    DrmEvent::VBlank(crtc) => self.device.kms.complete(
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
