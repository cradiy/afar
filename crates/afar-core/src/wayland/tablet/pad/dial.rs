use super::*;

impl Pad {
    pub(super) fn mode(&mut self, group: usize, mode: u32, time: InputTime) {
        if self.modes[group] != mode {
            self.modes[group] = mode;
            for (remainder, owner) in self.dial_remainders.iter_mut().zip(&self.dial_groups) {
                if *owner == group {
                    *remainder = 0.0;
                }
            }
        }
        self.handle.mode(group, mode, time);
    }
}

impl State {
    #[cfg(test)]
    pub(in super::super::super) fn pad_dial(
        &mut self,
        identity: &TabletDescriptor,
        dial: u32,
        value120: f64,
        group_mode: (usize, u32),
        time: InputTime,
    ) {
        let index = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| &pad.identity == identity)
            .unwrap();
        self.pad_dial_index(index, dial, value120, group_mode, time);
    }

    pub(super) fn pad_dial_index(
        &mut self,
        index: usize,
        dial: u32,
        value120: f64,
        group_mode: (usize, u32),
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.refresh_pads();
        let pad = &mut self.tablets.pads.devices[index];
        pad.mode(group_mode.0, group_mode.1, time);
        if pad.target.is_none() {
            return;
        }
        let remainder = &mut pad.dial_remainders[dial as usize];
        *remainder += value120;
        assert!(
            remainder.is_finite()
                && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(remainder),
            "native dial delta must fit the wire type"
        );
        let delta = remainder.trunc() as i32;
        *remainder -= f64::from(delta);
        if delta != 0 {
            pad.handle.dial(dial, delta, time);
        }
    }
}
