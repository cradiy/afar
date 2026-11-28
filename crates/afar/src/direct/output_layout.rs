use std::io;

use afar_core::wayland::WaylandServer;
use smithay::output::WeakOutput;

use super::Session;
use crate::Result;

impl Session {
    pub(super) fn arrange_outputs(
        &self,
        server: &mut WaylandServer,
        added: &[WeakOutput],
    ) -> Result<bool> {
        let Some(device) = &self.device else {
            return Ok(false);
        };
        let manual = server.output_positions_are_manual();
        if manual && added.is_empty() {
            return Ok(false);
        }
        let (mut x, y) = if manual {
            server
                .outputs()
                .filter(|(output, _)| !added.contains(&output.downgrade()))
                .map(|(_, configuration)| {
                    let bounds = configuration.bounds();
                    (
                        (bounds.loc.x + bounds.size.w).ceil() as i64,
                        configuration.location.y,
                    )
                })
                .max()
                .unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        let mut positions = Vec::new();
        if manual {
            for port in &device.order {
                let Some(binding) = device
                    .outputs
                    .get(port)
                    .and_then(|output| output.binding.as_ref())
                else {
                    continue;
                };
                if !binding.desktop_enabled || !added.contains(&binding.identity) {
                    continue;
                }
                if let Some(position) = self
                    .policy
                    .configured_output(&binding.description.name)
                    .and_then(|configured| configured.position)
                {
                    positions.push((binding.identity.clone(), position));
                    continue;
                }
                let configuration = server
                    .outputs()
                    .find(|(output, _)| *output == &binding.identity)
                    .expect("bound output is published")
                    .1;
                let width = configuration.bounds().size.w.ceil();
                if width > f64::from(i32::MAX) || x + width as i64 > i64::from(i32::MAX) {
                    return Err(io::Error::other(
                        "combined DRM output layout exceeds logical coordinate range",
                    )
                    .into());
                }
                positions.push((binding.identity.clone(), (x as i32, y).into()));
                x += width as i64;
            }
        } else {
            let mut max_right = None;
            let mut unpositioned = Vec::new();
            for port in &device.order {
                let Some(binding) = device
                    .outputs
                    .get(port)
                    .and_then(|output| output.binding.as_ref())
                else {
                    continue;
                };
                if !binding.desktop_enabled {
                    continue;
                }
                let configuration = server
                    .outputs()
                    .find(|(output, _)| *output == &binding.identity)
                    .expect("bound output is published")
                    .1;
                if let Some(position) = self
                    .policy
                    .configured_output(&binding.description.name)
                    .and_then(|configured| configured.position)
                {
                    let right = i64::from(position.x) + configuration.bounds().size.w.round() as i64;
                    max_right = Some(max_right.map_or(right, |current: i64| current.max(right)));
                    positions.push((binding.identity.clone(), position));
                } else {
                    unpositioned.push((binding.identity.clone(), configuration));
                }
            }
            let mut x = max_right.unwrap_or(0);
            for (identity, configuration) in unpositioned {
                let width = configuration.bounds().size.w.round();
                if width > f64::from(i32::MAX)
                    || x < i64::from(i32::MIN)
                    || x + width as i64 > i64::from(i32::MAX)
                {
                    return Err(io::Error::other(
                        "combined DRM output layout exceeds logical coordinate range",
                    )
                    .into());
                }
                positions.push((identity, (x as i32, 0).into()));
                x += width as i64;
            }
        }
        Ok(server.place_outputs(&positions))
    }
}
