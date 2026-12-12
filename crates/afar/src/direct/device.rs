use std::{collections::HashMap, ffi::OsString, fs, io, path::PathBuf, time::Duration};

use rustix::fs::Dev;

use afar_core::{
    backend::{
        DrmConnector, DrmDeviceProbes, DrmDeviceSource, DrmOutputError, DrmOutputEvent,
        DrmOutputSnapshot, DrmProbeKind,
    },
    composition::OutputGeometry,
    wayland::{OutputConfiguration, OutputDescription},
};
use calloop::Dispatcher;
use smithay::{
    backend::{
        drm::{DrmNode, NodeType},
        input::InputTime,
        udev::primary_gpu,
    },
    reexports::{drm::control::ModeTypeFlags, udev},
    utils::Transform,
};

use super::{Device, DeviceState, OutputBinding, Session};
use crate::Result;

pub(super) enum ConnectorSelection {
    Automatic,
    Requested(Vec<String>),
    Named(Vec<String>),
    Single,
}

impl ConnectorSelection {
    pub(super) fn new(names: Vec<String>) -> io::Result<Self> {
        if names.is_empty() {
            return Ok(Self::Automatic);
        }
        for (index, name) in names.iter().enumerate() {
            if names[..index].contains(name) {
                return Err(io::Error::other(format!(
                    "connector {name} was requested twice"
                )));
            }
        }
        Ok(Self::Requested(names))
    }

    fn select<'a>(&mut self, snapshot: &'a DrmOutputSnapshot) -> io::Result<Vec<&'a DrmConnector>> {
        match self {
            Self::Automatic => Ok(snapshot
                .connectors()
                .iter()
                .filter(|connector| !connector.non_desktop)
                .collect()),
            Self::Requested(names) => {
                let mut selected = Vec::with_capacity(names.len());
                for name in names.iter() {
                    selected.push(
                        snapshot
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
                            })?,
                    );
                }
                // Kernel connector names can change when the only connector is
                // re-enumerated. Multiple explicitly selected heads keep their names.
                *self = if snapshot.connectors().len() == 1 && names.len() == 1 {
                    Self::Single
                } else {
                    Self::Named(std::mem::take(names))
                };
                Ok(selected)
            }
            Self::Named(names) => Ok(names
                .iter()
                .filter_map(|name| {
                    snapshot
                        .connectors()
                        .iter()
                        .find(|connector| &connector.name == name)
                })
                .collect()),
            Self::Single => Ok(if snapshot.connectors().len() == 1 {
                snapshot.connectors().iter().collect()
            } else {
                Vec::new()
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
        gpu_devices: Vec<afar_core::backend::GpuDeviceInfo>,
    ) -> Result<()> {
        let gpu_config = self.policy.gpu_config();
        let effective_gpu = self.gpu_state.effective_config(&gpu_config);
        let selection = afar_core::backend::select_render_device(
            effective_gpu.mode,
            effective_gpu.render_device.as_deref(),
            &path,
            &gpu_devices,
        );
        let render_path = selection
            .cross_gpu
            .then_some(selection.render_node.as_deref())
            .flatten();
        let (probe, discovery, graphics) = probes.open_device_with_renderer(
            &mut self.seat,
            device_id,
            &path,
            render_path,
        )?;
        let actual_render_node = graphics
            .device()
            .render_node()
            .dev_path_with_type(NodeType::Render)
            .or_else(|| graphics.device().render_node().dev_path());
        let actual_cross_gpu = graphics.device().is_cross_gpu();
        log::info!(
            "Attached DRM display={} render={} cross_gpu={} gpu_mode={}",
            path.display(),
            actual_render_node
                .as_deref()
                .map_or_else(|| "none".to_owned(), |p| p.display().to_string()),
            actual_cross_gpu,
            effective_gpu.mode
        );
        self.gpu_state.active_mode = effective_gpu.mode;
        self.gpu_state.active_render_device = actual_render_node;
        self.gpu_state.display_device = Some(path);
        self.gpu_state.cross_gpu = actual_cross_gpu;
        self.gpu_state.devices = gpu_devices;
        self.launcher
            .as_source_mut()
            .set_gpu_policy(self.gpu_state.launch_policy(&gpu_config));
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
                if progress.redraw
                    || redraw
                    || session.lid_pending
                    || server.pending_output_change().is_some()
                    || session.has_pending_configured_output_enabled()
                {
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
            snapshot: None,
            plan: None,
            order: Vec::new(),
            graphics,
            graphics_token,
            discovery_token,
            outputs: Default::default(),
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
        graphics.device().sync_tearing_control(server);
        if let Some(primary_path) = probe.node().dev_path_with_type(NodeType::Primary) {
            match afar_core::backend::open_non_master_drm_fd(&primary_path) {
                Ok(_) => {
                    server.enable_drm_lease(move || {
                        afar_core::backend::open_non_master_drm_fd(&primary_path)
                    });
                }
                Err(error) => {
                    log::warn!(
                        "DRM lease unavailable on {}: {error}",
                        primary_path.display()
                    );
                }
            }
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
            let device_list: Vec<(Dev, PathBuf)> = devices
                .as_source_ref()
                .device_list()
                .map(|(dev_id, dev_path)| (dev_id, dev_path.to_path_buf()))
                .collect();
            let gpu_devices = afar_core::backend::discover_gpu_devices(&device_list);
            self.attach(
                devices.as_source_mut().probes_mut(),
                id,
                path,
                gpu_devices,
            )?;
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
            self.device.as_ref().unwrap().frames_pending()
        );
        self.active = false;
        self.gpu_state.display_device = None;
        self.gpu_state.active_render_device = None;
        self.gpu_state.cross_gpu = false;
        self.cancel_cursor_timers();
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
        device
            .graphics
            .as_source_mut()
            .device_mut()
            .revoke_all_drm_leases();
        device.graphics.as_source_mut().device_mut().unplug();
        let mut source = self.wayland.as_source_mut();
        let server = source.server_mut();
        server.disable_drm_lease();
        server.set_input_active(false);
        self.bindings.reset(server.physical_keyboard_modifiers());
        self.policy.set_keyboard_owner_busy(false);
        server.set_rendering_active(false);
        for output in device.outputs.values_mut() {
            if let Some(binding) = output.binding.take() {
                if binding.desktop_enabled {
                    server.remove_output(&binding.identity);
                } else {
                    server.retire_disabled_output(&binding.identity);
                }
            }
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
                        device.outputs.values().all(|output| {
                            output.binding.as_ref().is_none_or(|binding| {
                                !binding.desktop_enabled || binding.kms.is_none()
                            })
                        }) && device.graphics.as_source_ref().device().kms().is_active()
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
            && !self.device.as_ref().unwrap().frames_pending()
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
        if self.device.as_ref().is_some_and(|device| {
            device.state == DeviceState::Connected && &device.probe == snapshot.probe()
        }) && self.seat.is_active()
        {
            self.sync_lid_state_flag();
        }
        let Some(selected) = self.device.as_mut() else {
            return Ok(());
        };
        if selected.state != DeviceState::Connected || &selected.probe != snapshot.probe() {
            return Ok(());
        }
        selected.snapshot = Some(snapshot.clone());
        let connectors = self.connector.select(snapshot)?;
        let requested: Vec<_> = connectors
            .iter()
            .map(|connector| connector.handle)
            .collect();
        let mut priority = requested.clone();
        if matches!(self.connector, ConnectorSelection::Automatic) {
            // A newly connected head must not displace a working one when
            // the device cannot drive both independently.
            priority.sort_by_key(|port| {
                !selected
                    .outputs
                    .get(port)
                    .is_some_and(|output| output.binding.is_some())
            });
        }
        let graphics = selected.graphics.clone();
        let mut graphics = graphics.as_source_mut();
        let device = graphics.device_mut();
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        for ended in server.take_ended_drm_leases() {
            let _ = device.revoke_drm_lease(ended);
            server.notify_drm_lease_revoked(ended);
        }
        let lease_connectors: Vec<afar_core::wayland::DrmLeaseConnectorInfo> = snapshot
            .connectors()
            .iter()
            .filter(|connector| {
                connector.non_desktop
                    && connector.state
                        == smithay::reexports::drm::control::connector::State::Connected
                    && !requested.contains(&connector.handle)
            })
            .map(|connector| afar_core::wayland::DrmLeaseConnectorInfo {
                handle: connector.handle,
                name: connector.name.clone(),
                description: format!("Afar DRM connector {}", connector.name),
            })
            .collect();
        for finished in server.sync_drm_lease_connectors(lease_connectors) {
            let _ = device.revoke_drm_lease(finished);
        }
        let leased_crtcs = device.leased_crtcs();
        let plan =
            snapshot.plan_crtcs_excluding(&priority, selected.plan.as_ref(), &leased_crtcs)?;
        for unavailable in plan.unavailable() {
            if matches!(
                unavailable.reason,
                afar_core::backend::CrtcUnavailableReason::NoCrtc
            ) {
                log::warn!(
                    "DRM connector {:?} has no independent CRTC",
                    unavailable.connector
                );
            }
        }
        let mut previous = HashMap::new();
        let mut added = Vec::new();
        // Retire every invalid mapping before admitting replacements: a single
        // connector change can require exchanging CRTCs between multiple heads.
        for (port, output) in &mut selected.outputs {
            let Some(binding) = &output.binding else {
                continue;
            };
            let connector = connectors
                .iter()
                .find(|connector| connector.handle == *port);
            let assignment = plan
                .assignments()
                .iter()
                .find(|assignment| assignment.connector == *port);
            let valid = connector
                .zip(assignment)
                .is_some_and(|(connector, assignment)| {
                    binding
                        .kms
                        .as_ref()
                        .and_then(|id| device.kms().output(id))
                        .is_some_and(|output| {
                            output.crtc == assignment.crtc
                                && connector.modes.contains(&output.pending_mode)
                        })
                });
            if valid {
                continue;
            }
            if let Some(token) = output.cursor_timer.take() {
                self.handle.remove(token);
            }
            let mut binding = output.binding.take().unwrap();
            let retained = assignment.is_some() && binding.desktop_enabled;
            if !binding.desktop_enabled {
                server.retire_disabled_output(&binding.identity);
            } else if !retained {
                server.remove_output(&binding.identity);
            }
            if let Some(id) = binding.kms.take() {
                device.remove_output(&id)?;
            }
            if retained {
                previous.insert(*port, binding);
            } else {
                server.confirm_removed_output_lock(&binding.identity);
            }
        }
        for connector in &connectors {
            if !plan
                .assignments()
                .iter()
                .any(|assignment| assignment.connector == connector.handle)
            {
                continue;
            }
            let output = selected.outputs.entry(connector.handle).or_default();
            if output.binding.is_none() && self.seat.is_active() && device.kms().is_active() {
                let output_name = format!(
                    "drm-{}-{}-{}",
                    snapshot.node().major(),
                    snapshot.node().minor(),
                    connector.name
                );
                let preferred_drm = connector
                    .modes
                    .iter()
                    .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
                    .copied()
                    .unwrap_or(connector.modes[0]);
                let mode = if let Some(preference) =
                    self.policy.configured_output(&output_name).mode
                {
                    let advertised: Vec<_> = connector
                        .modes
                        .iter()
                        .filter(|mode| mode.hsync().2 != 0 && mode.vsync().2 != 0)
                        .copied()
                        .map(smithay::output::Mode::from)
                        .collect();
                    let preferred = connector
                        .modes
                        .iter()
                        .find(|mode| {
                            mode.mode_type().contains(ModeTypeFlags::PREFERRED)
                                && mode.hsync().2 != 0
                                && mode.vsync().2 != 0
                        })
                        .copied()
                        .map(smithay::output::Mode::from);
                    if let Some(selected) = preference.select(&advertised, preferred) {
                        connector
                            .modes
                            .iter()
                            .copied()
                            .find(|mode| smithay::output::Mode::from(*mode) == selected)
                            .unwrap_or(preferred_drm)
                    } else {
                        log::warn!(
                            "Configured mode unavailable on {output_name}; using connector default"
                        );
                        preferred_drm
                    }
                } else {
                    preferred_drm
                };
                let geometry = OutputGeometry {
                    size: (i32::from(mode.size().0), i32::from(mode.size().1)).into(),
                    scale: 1.0.into(),
                    transform: Transform::Normal,
                };
                let id =
                    device.configure_output(snapshot, &plan, connector.handle, mode, geometry)?;
                let (description, mode) = device.kms().describe_output(snapshot, &id)?;
                let configuration = OutputConfiguration {
                    transform: smithay::utils::Transform::Normal,
                    size: mode.size,
                    refresh_millihertz: mode.refresh,
                    scale: 1.,
                    location: (0, 0).into(),
                };
                let replacement = previous.remove(&connector.handle);
                if let Some(previous) = &replacement {
                    let previous_configuration = server
                        .outputs()
                        .find(|(output, _)| *output == &previous.identity)
                        .unwrap()
                        .1;
                    assert!(server.replace_output(
                        &previous.identity,
                        description.clone(),
                        OutputConfiguration {
                            location: previous_configuration.location,
                            transform: previous_configuration.transform,
                            ..configuration
                        }
                    ));
                } else {
                    server.publish_output(description.clone(), configuration);
                }
                let identity = server
                    .outputs()
                    .find_map(|(output, _)| {
                        (output.name() == description.name).then(|| output.downgrade())
                    })
                    .expect("configured output is published");
                let configured_enabled = self.policy.configured_output(&description.name).enabled;
                let mut desktop_enabled = true;
                let mut applied_configured_enabled = configured_enabled;
                if configured_enabled == Some(false) {
                    match device.set_output_enabled(&id, false) {
                        Ok(_) => {
                            if server.park_output(&identity) {
                                desktop_enabled = false;
                            } else {
                                applied_configured_enabled = None;
                            }
                        }
                        Err(error) => {
                            log::warn!(
                                "Cannot disable configured output {} on attach: {error}",
                                description.name
                            );
                            applied_configured_enabled = None;
                        }
                    }
                }
                if replacement.is_none() && desktop_enabled {
                    added.push(identity.clone());
                }
                output.binding = Some(OutputBinding {
                    kms: Some(id),
                    description,
                    identity,
                    desktop_enabled,
                    internal: connector.is_internal(),
                    lid_disabled: false,
                    configured_enabled: applied_configured_enabled,
                });
                if self.lid_closed && connector.is_internal() && desktop_enabled {
                    self.lid_pending = true;
                }
            } else if let Some(binding) = &mut output.binding {
                let (current, mode) = device
                    .kms()
                    .describe_output(snapshot, binding.kms.as_ref().unwrap())?;
                if !binding.desktop_enabled {
                    binding.description = current;
                } else if !same_description(&binding.description, &current) {
                    if let Some(token) = output.cursor_timer.take() {
                        self.handle.remove(token);
                    }
                    let previous_configuration = server
                        .outputs()
                        .find(|(output, _)| *output == &binding.identity)
                        .unwrap()
                        .1;
                    assert!(server.replace_output(
                        &binding.identity,
                        current.clone(),
                        OutputConfiguration {
                            size: mode.size,
                            refresh_millihertz: mode.refresh,
                            scale: 1.,
                            ..previous_configuration
                        }
                    ));
                    binding.identity = server
                        .outputs()
                        .find_map(|(output, _)| {
                            (output.name() == current.name).then(|| output.downgrade())
                        })
                        .expect("replacement output is published");
                    binding.description = current;
                }
            } else {
                output.binding = previous.remove(&connector.handle);
            }
            if let Some(binding) = &output.binding
                && binding.desktop_enabled
                && let Some(id) = &binding.kms
            {
                device.sync_output_scanout_feedback(id, &binding.identity, server);
                if let Err(error) = device.enable_gamma_control(id, server) {
                    log::warn!("Output gamma control unavailable: {error}");
                }
            }
        }
        selected.order = requested;
        if self.seat.is_active() && device.kms().is_active() {
            selected.plan = Some(plan);
        }
        selected
            .outputs
            .retain(|_, output| output.binding.is_some() || output.flight.is_some());
        drop(graphics);
        self.policy.configure_outputs_on_attach(server)?;
        self.arrange_outputs(server, &added)?;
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

pub(super) fn select_device(
    devices: &DrmDeviceSource,
    seat: &str,
    explicit: Option<PathBuf>,
) -> Result<(Dev, PathBuf)> {
    if let Some(path) = explicit {
        if !path.is_absolute() {
            return Err(io::Error::other("--drm-device requires an absolute path").into());
        }
        let node = DrmNode::from_path(&path)?;
        if node.ty() != NodeType::Primary {
            return Err(io::Error::other("--drm-device requires a primary DRM node").into());
        }
        if !devices.device_list().any(|(id, _)| id == node.dev_id()) {
            return Err(io::Error::other(format!(
                "{} is not a DRM device on seat {seat}",
                path.display()
            ))
            .into());
        }
        return Ok((node.dev_id(), path));
    }

    let primary = primary_gpu(seat)?;
    let selected = devices.device_list().min_by_key(|(id, path)| {
        (
            !has_connected_display(*id),
            primary.as_deref() != Some(*path),
            *id,
        )
    });
    selected
        .map(|(id, path)| (id, path.to_owned()))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("No primary DRM device found on seat {seat}"),
            )
            .into()
        })
}

fn has_connected_display(device_id: Dev) -> bool {
    let Ok(device) = udev::Device::from_devnum(udev::DeviceType::Character, device_id) else {
        return false;
    };
    // Connector status is a selection hint. KMS probes the actual modes after
    // the seat grants access, including when no connector is currently online.
    fs::read_dir(device.syspath()).is_ok_and(|mut entries| {
        entries.any(|entry| {
            entry.is_ok_and(|entry| {
                fs::read_to_string(entry.path().join("status"))
                    .is_ok_and(|value| value.trim() == "connected")
            })
        })
    })
}

#[derive(PartialEq, Eq)]
pub(super) enum Identity {
    BusPath(OsString),
    SysfsPath(PathBuf),
}

pub(super) fn identity(device_id: Dev) -> io::Result<Identity> {
    let device = udev::Device::from_devnum(udev::DeviceType::Character, device_id)?;
    Ok(match device.property_value("ID_PATH") {
        Some(path) => Identity::BusPath(path.to_os_string()),
        None => Identity::SysfsPath(device.syspath().to_owned()),
    })
}
