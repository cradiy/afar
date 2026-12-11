use afar_core::{
    backend::{DirectDevice, DirectDeviceError, KmsError},
    wayland::{OutputHardwareChange, WaylandServer},
};

use super::{DeviceState, Session};
use crate::Result;

impl Session {
    pub(super) fn finish_pending_outputs(&mut self) -> Result<()> {
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        if server.pending_output_change().is_some()
            || server.has_pending_configured_output_modes()
            || self.has_pending_configured_output_enabled()
            || self.lid_pending
        {
            self.update(server, false, false)?;
        }
        Ok(())
    }

    pub(super) fn has_pending_configured_output_enabled(&self) -> bool {
        let Some(selected) = self
            .device
            .as_ref()
            .filter(|device| device.state == DeviceState::Connected)
        else {
            return false;
        };
        selected.outputs.values().any(|output| {
            output.binding.as_ref().is_some_and(|binding| {
                binding.kms.is_some()
                    && self
                        .policy
                        .configured_output(&binding.description.name)
                        .enabled
                        != binding.configured_enabled
            })
        })
    }

    pub(super) fn apply_configured_output_enabled(
        &mut self,
        device: &mut DirectDevice,
        server: &mut WaylandServer,
    ) -> Result<bool> {
        if !self.seat.is_active() || !device.kms().is_active() || server.session_locked() {
            return Ok(false);
        }
        let Some(selected) = self
            .device
            .as_mut()
            .filter(|device| device.state == DeviceState::Connected)
        else {
            return Ok(false);
        };
        let mut changed = false;
        let mut redraw = false;
        let mut reenabled = false;
        for output in selected.outputs.values_mut() {
            let Some(binding) = output.binding.as_mut() else {
                continue;
            };
            let Some(id) = binding.kms.as_ref() else {
                continue;
            };
            let desired = self
                .policy
                .configured_output(&binding.description.name)
                .enabled;
            if desired == binding.configured_enabled {
                continue;
            }
            let want_enabled = desired.unwrap_or(true);
            if !want_enabled {
                if binding.desktop_enabled {
                    match device.set_output_enabled(id, false) {
                        Ok(_) => {
                            if let Some(token) = output.cursor_timer.take() {
                                self.handle.remove(token);
                            }
                            if server.park_output(&binding.identity) {
                                binding.desktop_enabled = false;
                                binding.lid_disabled = false;
                                binding.configured_enabled = desired;
                                changed = true;
                            }
                        }
                        Err(DirectDeviceError::Kms(KmsError::FramePending)) => {}
                        Err(error) => {
                            log::warn!(
                                "Cannot disable configured output {}: {error}",
                                binding.description.name
                            );
                            binding.configured_enabled = desired;
                        }
                    }
                } else {
                    binding.lid_disabled = false;
                    binding.configured_enabled = desired;
                }
            } else if binding.internal && self.lid_closed {
                binding.configured_enabled = desired;
                binding.lid_disabled = !binding.desktop_enabled;
            } else if !binding.desktop_enabled {
                match device.set_output_enabled(id, true) {
                    Ok(needs_redraw) => {
                        if let Some(identity) =
                            server.unpark_output(&binding.identity, &binding.description)
                        {
                            binding.identity = identity;
                            binding.desktop_enabled = true;
                            binding.lid_disabled = false;
                            binding.configured_enabled = desired;
                            device.sync_output_scanout_feedback(id, &binding.identity, server);
                            if let Err(error) = device.enable_gamma_control(id, server) {
                                log::warn!("Output gamma control unavailable: {error}");
                            }
                            changed = true;
                            reenabled = true;
                            redraw |= needs_redraw;
                        }
                    }
                    Err(DirectDeviceError::Kms(KmsError::FramePending)) => {}
                    Err(error) => {
                        log::warn!(
                            "Cannot re-enable configured output {}: {error}",
                            binding.description.name
                        );
                        binding.configured_enabled = desired;
                    }
                }
            } else {
                binding.configured_enabled = desired;
            }
        }
        if reenabled {
            self.policy.configure_outputs_on_attach(server)?;
        }
        if redraw {
            self.queue_render();
        }
        Ok(changed)
    }

    pub(super) fn apply_configured_output_modes(
        &mut self,
        device: &mut DirectDevice,
        server: &mut WaylandServer,
    ) -> Result<bool> {
        let mut changed = false;
        while let Some((identity, mode)) = server.pending_configured_output_mode() {
            if !self.seat.is_active() || !device.kms().is_active() || server.session_locked() {
                break;
            }
            let Some(selected) = self
                .device
                .as_ref()
                .filter(|device| device.state == DeviceState::Connected)
            else {
                break;
            };
            let Some(binding) = selected
                .outputs
                .values()
                .filter_map(|output| output.binding.as_ref())
                .find(|binding| binding.desktop_enabled && binding.identity == identity)
            else {
                server.clear_pending_configured_output_mode(&identity);
                continue;
            };
            let Some(id) = binding.kms.as_ref() else {
                server.clear_pending_configured_output_mode(&identity);
                continue;
            };
            let snapshot = selected.snapshot.as_ref().unwrap();
            match device.configure_output_mode(id, snapshot, mode, false) {
                Ok(()) => {
                    server.clear_pending_configured_output_mode(&identity);
                    let current = server
                        .outputs()
                        .find_map(|(output, current)| (output == &identity).then_some(current));
                    if let Some(current) = current {
                        changed |= server.configure_output(
                            &identity,
                            afar_core::wayland::OutputConfiguration {
                                size: mode.size,
                                refresh_millihertz: mode.refresh,
                                ..current
                            },
                        );
                    }
                    self.queue_render();
                }
                Err(DirectDeviceError::Kms(KmsError::FramePending)) => break,
                Err(error @ DirectDeviceError::ModeRollback(_)) => {
                    server.clear_pending_configured_output_mode(&identity);
                    return Err(error.into());
                }
                Err(error) => {
                    log::warn!(
                        "Cannot apply configured mode on {}: {error}",
                        binding.description.name
                    );
                    server.clear_pending_configured_output_mode(&identity);
                }
            }
        }
        Ok(changed)
    }

    pub(super) fn apply_output_change(
        &mut self,
        device: &mut DirectDevice,
        server: &mut WaylandServer,
    ) -> Result<bool> {
        let Some((identity, change, test_only)) = server.pending_output_change() else {
            return Ok(false);
        };
        let restoring_output =
            matches!(change, OutputHardwareChange::Enabled(true)) && server.outputs().len() == 0;
        if !self.seat.is_active()
            || !device.kms().is_active()
            || server.session_locked()
            || !(server.input_active() || restoring_output)
        {
            server.reject_output_change();
            return Ok(false);
        }
        let selected = self
            .device
            .as_mut()
            .filter(|device| device.state == DeviceState::Connected)
            .expect("output configuration requires a connected DRM device");
        let output = selected
            .outputs
            .values_mut()
            .find(|output| {
                output
                    .binding
                    .as_ref()
                    .is_some_and(|binding| &binding.identity == identity)
            })
            .expect("advertised head has a DRM binding");
        let binding = output.binding.as_mut().unwrap();
        let id = binding.kms.as_ref().unwrap();
        let result = match change {
            OutputHardwareChange::Enabled(enabled) => device.set_output_enabled(id, enabled),
            OutputHardwareChange::Mode(mode) => device
                .configure_output_mode(id, selected.snapshot.as_ref().unwrap(), mode, test_only)
                .map(|()| !test_only),
        };
        let redraw = match result {
            Ok(redraw) => redraw,
            Err(DirectDeviceError::Kms(KmsError::FramePending)) => return Ok(false),
            Err(error @ DirectDeviceError::ModeRollback(_)) => {
                return Err(error.into());
            }
            Err(error) => {
                log::warn!(
                    "Cannot change desktop output {}: {error}",
                    binding.description.name
                );
                server.reject_output_change();
                return Ok(false);
            }
        };
        if test_only {
            server.finish_output_change(&binding.description);
            return Ok(false);
        }
        if let Some(token) = output.cursor_timer.take() {
            self.handle.remove(token);
        }
        if let Some(identity) = server.finish_output_change(&binding.description) {
            binding.identity = identity;
            device.sync_output_scanout_feedback(id, &binding.identity, server);
            if let Err(error) = device.enable_gamma_control(id, server) {
                log::warn!("Output gamma control unavailable: {error}");
            }
        }
        if let OutputHardwareChange::Enabled(enabled) = change {
            binding.desktop_enabled = enabled;
            binding.lid_disabled = false;
        }
        if redraw {
            self.queue_render();
        }
        Ok(true)
    }

    pub(super) fn apply_lid_outputs(
        &mut self,
        device: &mut DirectDevice,
        server: &mut WaylandServer,
    ) -> Result<bool> {
        if !self.lid_pending || !self.seat.is_active() || !device.kms().is_active() {
            return Ok(false);
        }
        let Some(selected) = self
            .device
            .as_mut()
            .filter(|device| device.state == DeviceState::Connected)
        else {
            return Ok(false);
        };
        let mut changed = false;
        let mut redraw = false;
        let mut still_pending = false;
        for output in selected.outputs.values_mut() {
            let Some(binding) = output.binding.as_mut() else {
                continue;
            };
            if !binding.internal {
                continue;
            }
            let Some(id) = binding.kms.as_ref() else {
                continue;
            };
            if self.lid_closed && binding.desktop_enabled {
                match device.set_output_enabled(id, false) {
                    Ok(_) => {
                        if let Some(token) = output.cursor_timer.take() {
                            self.handle.remove(token);
                        }
                        if server.park_output(&binding.identity) {
                            binding.desktop_enabled = false;
                            binding.lid_disabled = true;
                            changed = true;
                        }
                    }
                    Err(DirectDeviceError::Kms(KmsError::FramePending)) => {
                        still_pending = true;
                    }
                    Err(error) => {
                        log::warn!(
                            "Cannot disable internal output {} on lid close: {error}",
                            binding.description.name
                        );
                    }
                }
            } else if !self.lid_closed
                && binding.lid_disabled
                && !binding.desktop_enabled
                && binding.configured_enabled != Some(false)
            {
                match device.set_output_enabled(id, true) {
                    Ok(needs_redraw) => {
                        if let Some(identity) =
                            server.unpark_output(&binding.identity, &binding.description)
                        {
                            binding.identity = identity;
                            binding.desktop_enabled = true;
                            binding.lid_disabled = false;
                            device.sync_output_scanout_feedback(id, &binding.identity, server);
                            if let Err(error) = device.enable_gamma_control(id, server) {
                                log::warn!("Output gamma control unavailable: {error}");
                            }
                            changed = true;
                            redraw |= needs_redraw;
                        }
                    }
                    Err(DirectDeviceError::Kms(KmsError::FramePending)) => {
                        still_pending = true;
                    }
                    Err(error) => {
                        log::warn!(
                            "Cannot re-enable internal output {} on lid open: {error}",
                            binding.description.name
                        );
                    }
                }
            }
        }
        self.lid_pending = still_pending;
        if redraw {
            self.queue_render();
        }
        Ok(changed)
    }
}
