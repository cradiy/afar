use afar_core::{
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
        if !device.kms().is_active() {
            return false;
        }
        let Some((id, _)) = self
            .device
            .as_ref()
            .and_then(|device| device.output.as_ref())
        else {
            return false;
        };
        let id = id.clone();
        let Some(output) = server.output_identity() else {
            return false;
        };
        let redraw = if let Some(enabled) = server.output_power_request(&output) {
            match device.set_output_enabled(&id, enabled) {
                Ok(redraw) => {
                    if !enabled {
                        self.cancel_cursor_timer();
                        server.set_output_powered(&output, false);
                    } else if server.output_powered(&output) {
                        server.set_output_powered(&output, true);
                    }
                    redraw
                }
                Err(DirectDeviceError::Kms(KmsError::FramePending)) => false,
                Err(error) => {
                    log::warn!(
                        "Cannot set output power {}: {error}",
                        if enabled { "on" } else { "off" }
                    );
                    // A no-op succeeds. Failure leaves the opposite admission state
                    // intact, even when its first enabled frame is not displayed yet.
                    server.fail_output_power(&output, !enabled);
                    false
                }
            }
        } else {
            false
        };
        device.confirm_lock_on_disabled_output(&id, server, &output);
        redraw
    }
}
