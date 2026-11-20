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
        if server.pending_output_change().is_some() {
            self.update(server, false, false)?;
        }
        Ok(())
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
            if let Err(error) = device.enable_gamma_control(id, server) {
                log::warn!("Output gamma control unavailable: {error}");
            }
        }
        if let OutputHardwareChange::Enabled(enabled) = change {
            binding.desktop_enabled = enabled;
        }
        if redraw {
            self.queue_render();
        }
        Ok(true)
    }
}
