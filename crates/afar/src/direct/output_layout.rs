use std::io;

use afar_core::wayland::WaylandServer;

use super::Session;
use crate::Result;

impl Session {
    pub(super) fn arrange_outputs(&self, server: &mut WaylandServer) -> Result<bool> {
        let Some(device) = &self.device else {
            return Ok(false);
        };
        let mut positions = Vec::new();
        let mut x = 0i64;
        for port in &device.order {
            let Some(binding) = device
                .outputs
                .get(port)
                .and_then(|output| output.binding.as_ref())
            else {
                continue;
            };
            let configuration = server
                .outputs()
                .find(|(output, _)| *output == &binding.identity)
                .expect("bound output is published")
                .1;
            let width = configuration.bounds().size.w.round();
            if width > f64::from(i32::MAX) || x + width as i64 > i64::from(i32::MAX) {
                return Err(io::Error::other(
                    "combined DRM output layout exceeds logical coordinate range",
                )
                .into());
            }
            positions.push((binding.identity.clone(), (x as i32, 0).into()));
            x += width as i64;
        }
        Ok(server.place_outputs(&positions))
    }
}
