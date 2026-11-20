use afar_core::{
    backend::{DirectDevice, DirectDeviceError, KmsError},
    wayland::WaylandServer,
};

use super::{DeviceState, Session};
use crate::Result;

impl Session {
    pub(super) fn finish_pending_outputs(&mut self) -> Result<()> {
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        if server.pending_output_toggle().is_some() {
            self.update(server, false, false)?;
        }
        Ok(())
    }

    pub(super) fn apply_output_toggle(
        &mut self,
        device: &mut DirectDevice,
        server: &mut WaylandServer,
    ) -> bool {
        let Some((identity, enabled)) = server.pending_output_toggle() else {
            return false;
        };
        if !self.seat.is_active()
            || !device.kms().is_active()
            || server.session_locked()
            || !(server.input_active() || enabled && server.outputs().len() == 0)
        {
            server.reject_output_toggle();
            return false;
        }
        let selected = self
            .device
            .as_mut()
            .filter(|device| device.state == DeviceState::Connected)
            .expect("output toggling requires a connected DRM device");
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
        let redraw = match device.set_output_enabled(id, enabled) {
            Ok(redraw) => redraw,
            Err(DirectDeviceError::Kms(KmsError::FramePending)) => return false,
            Err(error) => {
                log::warn!(
                    "Cannot change desktop output {}: {error}",
                    binding.description.name
                );
                server.reject_output_toggle();
                return false;
            }
        };
        if let Some(token) = output.cursor_timer.take() {
            self.handle.remove(token);
        }
        if let Some(identity) = server.finish_output_toggle(&binding.description) {
            binding.identity = identity;
            if let Err(error) = device.enable_gamma_control(id, server) {
                log::warn!("Output gamma control unavailable: {error}");
            }
        }
        binding.desktop_enabled = enabled;
        if redraw {
            self.queue_render();
        }
        true
    }
}
