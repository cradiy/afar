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
        let Some(selected) = &mut self.device else {
            return false;
        };
        let mut redraw = false;
        for output in selected.outputs.values_mut() {
            let Some(binding) = &output.binding else {
                continue;
            };
            if !binding.desktop_enabled {
                continue;
            }
            let Some(id) = &binding.kms else {
                continue;
            };
            let identity = &binding.identity;
            if let Some(enabled) = server.output_power_request(identity) {
                match device.set_output_enabled(id, enabled) {
                    Ok(changed) => {
                        redraw |= changed;
                        if !enabled {
                            if let Some(token) = output.cursor_timer.take() {
                                self.handle.remove(token);
                            }
                            server.set_output_powered(identity, false);
                        } else if server.output_powered(identity) {
                            server.set_output_powered(identity, true);
                        }
                    }
                    Err(DirectDeviceError::Kms(KmsError::FramePending)) => (),
                    Err(error) => {
                        log::warn!(
                            "Cannot set output {} power {}: {error}",
                            binding.description.name,
                            if enabled { "on" } else { "off" }
                        );
                        server.fail_output_power(identity, !enabled);
                    }
                }
            }
            device.confirm_lock_on_disabled_output(id, server, identity);
        }
        redraw
    }
}
