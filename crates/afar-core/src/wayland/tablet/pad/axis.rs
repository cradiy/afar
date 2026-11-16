use super::*;

#[derive(Clone, Copy)]
pub(super) enum AxisControl {
    Ring(u32),
    Strip(u32),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Axis {
    Idle,
    Forwarded,
    Suppressed,
}

impl Pad {
    pub(super) fn busy(&self) -> bool {
        self.buttons.contains(&Button::Forwarded)
            || self.rings.contains(&Axis::Forwarded)
            || self.strips.contains(&Axis::Forwarded)
    }

    pub(super) fn stop_axes(&mut self) {
        for (index, state) in self.rings.iter_mut().enumerate() {
            if *state == Axis::Forwarded {
                self.handle.ring(
                    index as u32,
                    None,
                    TabletPadAxisSource::Finger,
                    InputTime::now(),
                );
                *state = Axis::Suppressed;
            }
        }
        for (index, state) in self.strips.iter_mut().enumerate() {
            if *state == Axis::Forwarded {
                self.handle.strip(
                    index as u32,
                    None,
                    TabletPadAxisSource::Finger,
                    InputTime::now(),
                );
                *state = Axis::Suppressed;
            }
        }
    }
}

impl State {
    #[cfg(test)]
    pub(in super::super::super) fn pad_axis(
        &mut self,
        identity: &TabletDescriptor,
        control: TabletPadControl,
        position: Option<f64>,
        group_mode: (usize, u32),
        finger: bool,
        time: InputTime,
    ) {
        let index = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| &pad.identity == identity)
            .unwrap();
        let control = match control {
            TabletPadControl::Ring(index) => AxisControl::Ring(index),
            TabletPadControl::Strip(index) => AxisControl::Strip(index),
            TabletPadControl::Button(_) => unreachable!("test supplies a pad axis"),
        };
        self.pad_axis_index(index, control, position, group_mode, finger, time);
    }

    pub(super) fn pad_axis_index(
        &mut self,
        index: usize,
        control: AxisControl,
        position: Option<f64>,
        group_mode: (usize, u32),
        finger: bool,
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.refresh_pads();
        let pad = &mut self.tablets.pads.devices[index];
        pad.handle.mode(group_mode.0, group_mode.1, time);
        let axis = match control {
            AxisControl::Ring(i) => &mut pad.rings[i as usize],
            AxisControl::Strip(i) => &mut pad.strips[i as usize],
        };
        if *axis == Axis::Suppressed {
            if position.is_none() {
                *axis = Axis::Idle;
            }
        } else if pad.target.is_some() && (position.is_some() || *axis == Axis::Forwarded) {
            let source = if finger {
                TabletPadAxisSource::Finger
            } else {
                TabletPadAxisSource::Unknown
            };
            match control {
                AxisControl::Ring(i) => pad.handle.ring(i, position, source, time),
                AxisControl::Strip(i) => pad.handle.strip(
                    i,
                    position.map(|value| {
                        assert!(value.is_finite() && (0.0..=1.0).contains(&value));
                        (value * 65535.0).round() as u32
                    }),
                    source,
                    time,
                ),
            }
            *axis = if position.is_some() && finger {
                Axis::Forwarded
            } else {
                Axis::Idle
            };
        } else if position.is_some() && finger {
            *axis = Axis::Suppressed;
        }
        self.refresh_pads();
    }
}
