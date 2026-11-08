use elara_core::{
    backend::{DirectDevice, DirectDeviceError, KmsError},
    wayland::WaylandServer,
};

use super::Session;

impl Session {
    pub(super) fn apply_output_power(
        &mut self,
        device: &mut DirectDevice,
        server: &mut WaylandServer,
    ) -> bool {
        let Some(enabled) = server.output_power_request() else {
            return false;
        };
        if !device.kms().is_active() {
            return false;
        }
        match device.set_output_enabled(enabled) {
            Ok(redraw) => {
                if !enabled {
                    self.cancel_cursor_timer();
                    server.set_output_powered(false);
                } else if server.output_powered() {
                    server.set_output_powered(true);
                }
                redraw
            }
            Err(DirectDeviceError::Kms(KmsError::FramePending)) => false,
            Err(error) => {
                eprintln!(
                    "Cannot set output power {}: {error}",
                    if enabled { "on" } else { "off" }
                );
                server.fail_output_power();
                false
            }
        }
    }
}
