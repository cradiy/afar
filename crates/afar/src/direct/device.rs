use std::{ffi::OsString, io, path::PathBuf, time::Duration};

use rustix::fs::Dev;

use afar_core::{
    backend::{
        DrmConnector, DrmDeviceProbes, DrmOutputError, DrmOutputEvent, DrmOutputSnapshot,
        DrmProbeKind,
    },
    composition::OutputGeometry,
    wayland::{OutputConfiguration, OutputDescription},
};
use calloop::Dispatcher;
use smithay::{
    backend::input::InputTime,
    reexports::{
        drm::control::{ModeTypeFlags, connector},
        udev,
    },
    utils::Transform,
};

use super::{Device, DeviceState, Session};
use crate::Result;

pub(super) enum ConnectorSelection {
    Requested(String),
    Named(String),
    Single,
}

impl ConnectorSelection {
    fn select<'a>(&mut self, snapshot: &'a DrmOutputSnapshot) -> Result<Option<&'a DrmConnector>> {
        match self {
            Self::Requested(name) => {
                let connector = snapshot
                    .connectors()
                    .iter()
                    .find(|connector| &connector.name == name)
                    .ok_or_else(|| {
                        io::Error::other(format!(
                            "connector {name} not found; available: {}",
                            snapshot
                                .connectors()
                                .iter()
                                .map(|connector| connector.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    })?;
                // Kernel connector names can change on re-enumeration. Only a
                // one-port device permits selection without a stable port ID.
                *self = if snapshot.connectors().len() == 1 {
                    Self::Single
                } else {
                    Self::Named(name.clone())
                };
                Ok(Some(connector))
            }
            Self::Named(name) => Ok(snapshot
                .connectors()
                .iter()
                .find(|connector| &connector.name == name)),
            Self::Single => Ok(if snapshot.connectors().len() == 1 {
                snapshot.connectors().first()
            } else {
                None
            }),
        }
    }
}

impl Session {
    pub(super) fn attach(
        &mut self,
        probes: &mut DrmDeviceProbes,
        device_id: Dev,
        path: PathBuf,
    ) -> Result<()> {
        let (probe, discovery, graphics) = probes.open_device(&mut self.seat, device_id, &path)?;
        let fd = graphics.device().kms().device_fd().clone();
        let graphics = Dispatcher::new(graphics, |event, device, session: &mut Session| {
            if session.closing
                || session
                    .device
                    .as_ref()
                    .is_none_or(|device| device.state != DeviceState::Connected)
            {
                return;
            }
            let source = session.wayland.clone();
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            let result = (|| -> Result<()> {
                let progress = device.kms_event(
                    event,
                    server,
                    Duration::from_micros(InputTime::now().micros()),
                )?;
                if let Some(error) = &progress.capture_error {
                    log::warn!("Output capture failed: {error}");
                }
                let redraw = session.apply_output_power(device, server);
                if progress.redraw || redraw {
                    session.queue_render();
                }
                server.flush()?;
                Ok(())
            })();
            if let Err(error) = result {
                session.graphics_failed(error);
            }
        });
        let graphics_token = match self.handle.register_dispatcher(graphics.clone()) {
            Ok(token) => token,
            Err(error) => {
                probes.retire(&probe);
                return Err(error.into());
            }
        };
        let discovery_token =
            match self
                .handle
                .insert_source(discovery, |event, snapshot, session| {
                    if session.closing
                        || session.device.as_ref().is_none_or(|device| {
                            device.state != DeviceState::Connected
                                || &device.probe != snapshot.probe()
                        })
                    {
                        return;
                    }
                    match event {
                        DrmOutputEvent::Updated(_) => {
                            if let Err(error) = session.outputs(snapshot) {
                                session.fail(error);
                            }
                        }
                        DrmOutputEvent::Failed(DrmOutputError::WorkerStopped)
                        | DrmOutputEvent::Stopped => session
                            .fail(io::Error::other("selected DRM output worker stopped").into()),
                        DrmOutputEvent::Failed(error) => {
                            log::warn!("DRM output discovery: {error}")
                        }
                    }
                }) {
                Ok(token) => token,
                Err(error) => {
                    self.handle.remove(graphics_token);
                    probes.retire(&probe);
                    return Err(error.error.into());
                }
            };
        self.device = Some(Device {
            probe: probe.clone(),
            graphics,
            graphics_token,
            discovery_token,
            output: None,
            state: DeviceState::Connected,
            fd,
        });
        let device = self.device.as_ref().unwrap();
        let mut graphics = device.graphics.as_source_mut();
        let mut source = self.wayland.as_source_mut();
        let server = source.server_mut();
        if !server.enable_background_blur(graphics.device_mut().renderer())? {
            log::warn!(
                "Background blur unavailable: renderer requires GPU blits and exportable fences"
            );
        }
        let clock = graphics.device().kms().presentation_clock()?;
        if let Some(previous) = self.presentation_clock {
            if previous != clock {
                return Err(io::Error::other(
                    "replacement DRM device changed the presentation clock",
                )
                .into());
            }
        } else {
            server.enable_presentation(clock);
            self.presentation_clock = Some(clock);
        }
        match graphics.device_mut().enable_output_capture(server) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                server.disable_output_capture();
                log::warn!("Output capture unavailable: {error}");
            }
            Err(error) => return Err(error.into()),
        }
        match graphics.device_mut().dmabuf_capabilities() {
            Ok(capabilities) => {
                server.enable_dmabuf(capabilities);
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                log::warn!("DMA-BUF unavailable: {error}")
            }
            Err(error) => return Err(error.into()),
        }
        match graphics.device_mut().explicit_sync_capabilities() {
            Ok(capabilities) => {
                server.enable_explicit_sync(capabilities);
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                log::warn!("Explicit synchronization unavailable: {error}")
            }
            Err(error) => return Err(error.into()),
        }
        probe.request(DrmProbeKind::Refresh);
        Ok(())
    }

    pub(super) fn attach_available(&mut self) -> Result<()> {
        if self.device.is_some() || !self.seat.is_active() {
            return Ok(());
        }
        if let Some((id, path)) = self.candidate.take() {
            let devices = self.devices.as_ref().unwrap().0.clone();
            self.attach(devices.as_source_mut().probes_mut(), id, path)?;
        }
        Ok(())
    }

    pub(super) fn graphics_failed(&mut self, error: Box<dyn std::error::Error>) {
        let mut cause: Option<&dyn std::error::Error> = Some(error.as_ref());
        while let Some(current) = cause {
            if current.downcast_ref::<io::Error>().is_some_and(|error| {
                rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::NODEV)
            }) && self.device.is_some()
            {
                self.request_detach();
                return;
            }
            cause = current.source();
        }
        // EGL may lose the device errno. Probe the owned fd without borrowing
        // the currently dispatched graphics source. Unfenced frames still need
        // fatal-path quiescence before their resources can be retired.
        if self.failed_frame.is_none()
            && let Some(device) = &self.device
            && device.state == DeviceState::Connected
        {
            use smithay::reexports::drm::{Device as _, DriverCapability};
            match device
                .fd
                .get_driver_capability(DriverCapability::MonotonicTimestamp)
            {
                Err(probe)
                    if probe.raw_os_error() == Some(rustix::io::Errno::NODEV.raw_os_error()) =>
                {
                    log::info!(
                        "Selected DRM device disappeared during a graphics operation: {error}"
                    );
                    self.request_detach();
                    return;
                }
                Err(probe) => log::warn!("Cannot probe DRM device after graphics failure: {probe}"),
                Ok(_) => (),
            }
        }
        self.fail(error);
    }

    pub(super) fn request_detach(&mut self) {
        self.device.as_mut().unwrap().state = DeviceState::Removed;
        self.active = false;
        self.redraw_ping.ping();
    }

    fn detach(&mut self) -> Result<()> {
        log::debug!(
            "Retiring DRM device {:?}; frame completion pending: {}",
            self.device.as_ref().unwrap().probe.node(),
            self.flight.is_some()
        );
        self.active = false;
        self.cancel_cursor_timer();
        self.render_waiting = false;
        let device = self.device.as_mut().unwrap();
        device.state = DeviceState::Retiring;
        self.devices
            .as_ref()
            .unwrap()
            .0
            .as_source_mut()
            .probes_mut()
            .retire(&device.probe);
        self.handle.remove(device.discovery_token);
        self.handle.remove(device.graphics_token);
        device.graphics.as_source_mut().device_mut().unplug();
        let mut source = self.wayland.as_source_mut();
        let server = source.server_mut();
        server.set_input_active(false);
        self.bindings.reset(server.physical_keyboard_modifiers());
        self.policy.set_keyboard_owner_busy(false);
        server.set_rendering_active(false);
        if let Some(identity) = server.output_identity() {
            server.remove_output(&identity);
        }
        server.disable_output_capture();
        server.suspend_background_blur();
        server.disable_dmabuf();
        server.flush()?;
        self.redraw_ping.ping();
        Ok(())
    }

    pub(super) fn has_no_scanout(&self) -> bool {
        self.seat.is_active()
            && self.candidate.is_none()
            && self
                .device
                .as_ref()
                .is_none_or(|device| match device.state {
                    DeviceState::Retiring => true,
                    DeviceState::Removed => false,
                    DeviceState::Connected => {
                        // Active KMS opens and resumes reset all planes. Removing
                        // the last output also clears it before retiring ownership.
                        device.output.is_none()
                            && device.graphics.as_source_ref().device().kms().is_active()
                    }
                })
    }

    pub(super) fn maintain_device(&mut self) -> Result<()> {
        if self
            .device
            .as_ref()
            .is_some_and(|device| device.state == DeviceState::Removed)
        {
            self.detach()?;
        }
        if self
            .device
            .as_ref()
            .is_some_and(|device| device.state == DeviceState::Retiring)
            && self.flight.is_none()
        {
            let device = self.device.take().unwrap();
            log::debug!("Releasing completed DRM device {:?}", device.probe.node());
            let mut graphics = device.graphics.as_source_mut();
            let mut source = self.wayland.as_source_mut();
            source
                .server_mut()
                .clear_render_cache(graphics.device_mut().renderer())?;
            source.server_mut().release_explicit_sync_device();
            self.cursor.as_mut().unwrap().clear_render_cache();
            drop(graphics);
            drop(device);
        }
        self.attach_available()?;
        if self.has_no_scanout() {
            let mut source = self.wayland.as_source_mut();
            if source.server().output_configuration().is_none()
                && source.server_mut().confirm_headless_session_lock()
            {
                source.server_mut().flush()?;
            }
        }
        Ok(())
    }

    pub(super) fn outputs(&mut self, snapshot: &DrmOutputSnapshot) -> Result<()> {
        let Some(selected) = self.device.as_mut() else {
            return Ok(());
        };
        if selected.state != DeviceState::Connected || &selected.probe != snapshot.probe() {
            return Ok(());
        }
        let connector = self.connector.select(snapshot)?;
        let graphics = selected.graphics.clone();
        let mut graphics = graphics.as_source_mut();
        let device = graphics.device_mut();
        let valid = selected.output.as_ref().is_some_and(|(id, _)| {
            connector.is_some_and(|connector| {
                connector.state == connector::State::Connected
                    && device
                        .kms()
                        .output(id)
                        .is_some_and(|output| connector.modes.contains(&output.pending_mode))
            })
        });
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        let connected = connector.filter(|connector| {
            connector.state == connector::State::Connected && !connector.modes.is_empty()
        });
        let retired_output = connected
            .is_none()
            .then(|| server.output_identity())
            .flatten();
        if connected.is_none() && server.output_configuration().is_some() {
            server.set_input_active(false);
            self.active = false;
            server.remove_output(&server.output_identity().unwrap());
        }
        if !valid && let Some((id, _)) = &selected.output {
            device.remove_output(id)?;
            selected.output = None;
            if let Some(output) = retired_output {
                server.confirm_removed_output_lock(&output);
            }
        }
        if let Some(connector) = connected {
            if selected.output.is_none() && self.seat.is_active() && device.kms().is_active() {
                let mode = *connector
                    .modes
                    .iter()
                    .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
                    .unwrap_or(&connector.modes[0]);
                let plan = snapshot.plan_crtcs(&[connector.handle], None)?;
                let geometry = OutputGeometry {
                    size: (i32::from(mode.size().0), i32::from(mode.size().1)).into(),
                    scale: 1.0.into(),
                    transform: Transform::Normal,
                };
                let id =
                    device.configure_output(snapshot, &plan, connector.handle, mode, geometry)?;
                let (description, mode) = device.kms().describe_output(snapshot, &id)?;
                let configuration = OutputConfiguration {
                    size: mode.size,
                    refresh_millihertz: mode.refresh,
                    scale: 1.,
                    location: (0, 0).into(),
                };
                if server.output_configuration().is_some() {
                    server.replace_output(
                        &server.output_identity().unwrap(),
                        description.clone(),
                        configuration,
                    );
                } else {
                    server.publish_output(description.clone(), configuration);
                }
                selected.output = Some((id, description));
            } else if let Some((id, description)) = &mut selected.output {
                let (current, mode) = device.kms().describe_output(snapshot, id)?;
                if !same_description(description, &current) {
                    server.replace_output(
                        &server.output_identity().unwrap(),
                        current.clone(),
                        OutputConfiguration {
                            size: mode.size,
                            refresh_millihertz: mode.refresh,
                            scale: 1.,
                            location: (0, 0).into(),
                        },
                    );
                    *description = current;
                }
            }
            if let Some((id, _)) = &selected.output
                && let Err(error) = device.enable_gamma_control(id, server)
            {
                log::warn!("Output gamma control unavailable: {error}");
            }
        }
        drop(graphics);
        self.policy.configure_output_scale(server)?;
        self.activate_input(server);
        if server.output_configuration().is_some() {
            self.launcher.as_source_mut().ready()?;
        }
        self.update(server, true, true)
    }
}

fn same_description(a: &OutputDescription, b: &OutputDescription) -> bool {
    a.name == b.name
        && a.description == b.description
        && a.modes == b.modes
        && a.physical.size == b.physical.size
        && a.physical.subpixel == b.physical.subpixel
        && a.physical.make == b.physical.make
        && a.physical.model == b.physical.model
        && a.physical.serial_number == b.physical.serial_number
}

pub(super) fn identity(device_id: Dev) -> io::Result<OsString> {
    udev::Device::from_devnum(udev::DeviceType::Character, device_id)?
        .property_value("ID_PATH")
        .map(OsString::from)
        .ok_or_else(|| io::Error::other("selected DRM device has no udev ID_PATH"))
}
