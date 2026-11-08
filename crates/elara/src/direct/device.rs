use std::{io, path::PathBuf, time::Duration};

use calloop::Dispatcher;
use elara_core::{
    backend::{DrmDeviceProbes, DrmOutputError, DrmOutputEvent, DrmOutputSnapshot, DrmProbeKind},
    composition::OutputGeometry,
    wayland::{OutputConfiguration, OutputDescription},
};
use smithay::{
    backend::input::InputTime,
    reexports::drm::control::{ModeTypeFlags, connector},
    utils::Transform,
};

use super::{Device, Session};
use crate::Result;

impl Session {
    pub(super) fn attach(&mut self, probes: &mut DrmDeviceProbes, path: PathBuf) -> Result<()> {
        let (probe, discovery, graphics) =
            probes.open_device(&mut self.seat, self.target.dev_id(), &path)?;
        let graphics = Dispatcher::new(graphics, |event, device, session: &mut Session| {
            if session.closing {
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
                    eprintln!("Output capture failed: {error}");
                }
                let redraw = session.apply_output_power(device, server);
                if progress.redraw || redraw {
                    session.queue_render();
                }
                server.flush()?;
                Ok(())
            })();
            if let Err(error) = result {
                session.fail(error);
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
                    if session.closing {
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
                        DrmOutputEvent::Failed(error) => eprintln!("DRM output discovery: {error}"),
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
            scanned: false,
        });
        let device = self.device.as_ref().unwrap();
        let mut graphics = device.graphics.as_source_mut();
        let mut source = self.wayland.as_source_mut();
        let server = source.server_mut();
        server.enable_presentation(graphics.device().kms().presentation_clock()?);
        server.enable_relative_pointer();
        server.enable_pointer_gestures();
        server.enable_pointer_constraints();
        server.enable_session_lock();
        server.enable_output_power();
        match graphics.device_mut().enable_output_capture(server) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                server.disable_output_capture();
                eprintln!("Output capture unavailable: {error}");
            }
            Err(error) => return Err(error.into()),
        }
        match graphics.device_mut().dmabuf_capabilities() {
            Ok(capabilities) => {
                server.enable_dmabuf(capabilities);
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                eprintln!("DMA-BUF unavailable: {error}")
            }
            Err(error) => return Err(error.into()),
        }
        match graphics.device_mut().explicit_sync_capabilities() {
            Ok(capabilities) => {
                server.enable_explicit_sync(capabilities);
            }
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                eprintln!("Explicit synchronization unavailable: {error}")
            }
            Err(error) => return Err(error.into()),
        }
        probe.request(DrmProbeKind::Refresh);
        Ok(())
    }

    pub(super) fn outputs(&mut self, snapshot: &DrmOutputSnapshot) -> Result<()> {
        let selected = self.device.as_mut().unwrap();
        if &selected.probe != snapshot.probe() {
            return Ok(());
        }
        let connector = snapshot
            .connectors()
            .iter()
            .find(|connector| connector.name == self.connector);
        if connector.is_none() && !selected.scanned {
            return Err(io::Error::other(format!(
                "connector {} not found; available: {}",
                self.connector,
                snapshot
                    .connectors()
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into());
        }
        selected.scanned = true;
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
        if connected.is_none() && server.output_configuration().is_some() {
            server.set_input_active(false);
            self.active = false;
            server.remove_output();
        }
        if !valid && selected.output.is_some() {
            device.remove_output()?;
            selected.output = None;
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
                    server.replace_output(description.clone(), configuration);
                } else {
                    server.publish_output(description.clone(), configuration);
                }
                selected.output = Some((id, description));
            } else if let Some((id, description)) = &mut selected.output {
                let (current, mode) = device.kms().describe_output(snapshot, id)?;
                if !same_description(description, &current) {
                    server.replace_output(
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
        }
        drop(graphics);
        self.activate_input(server);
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
