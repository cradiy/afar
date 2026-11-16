use super::*;
use crate::wayland::keyboard::KeyInput;

impl State {
    #[cfg(test)]
    pub(in super::super::super) fn pad_key(
        &mut self,
        identity: &TabletDescriptor,
        key: Keycode,
        state: KeyState,
        time: InputTime,
    ) {
        let index = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| &pad.identity == identity)
            .unwrap();
        self.pad_key_index(index, key, state, time);
    }

    pub(super) fn pad_key_index(
        &mut self,
        index: usize,
        key: Keycode,
        state: KeyState,
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        let pad = &mut self.tablets.pads.devices[index];
        match state {
            KeyState::Pressed => {
                if pad.keys.contains(&key) {
                    return;
                }
                pad.keys.push(key);
            }
            KeyState::Released => {
                let Some(index) = pad.keys.iter().position(|held| *held == key) else {
                    return;
                };
                pad.keys.swap_remove(index);
            }
        }
        let source = pad.key_source;
        self.keyboard_input(KeyInput {
            source,
            key,
            state,
            time,
        });
    }

    pub(super) fn remove_pad_keys(&mut self, index: usize) {
        let source = self.tablets.pads.devices[index].key_source;
        if let Some(pending) = &mut self.x11_keys {
            pending.events.retain(|input| input.source != source);
        }
        let pad = &mut self.tablets.pads.devices[index];
        for key in std::mem::take(&mut pad.keys) {
            self.apply_keyboard_input(KeyInput {
                source,
                key,
                state: KeyState::Released,
                time: InputTime::now(),
            });
        }
    }

    pub(in super::super::super) fn release_pad_keys(&mut self) {
        // Use the shared filter for releases so consumed shortcuts never leak
        // to clients or IME grabs. Retired sources cannot replay queued presses.
        for index in 0..self.tablets.pads.devices.len() {
            self.remove_pad_keys(index);
        }
    }
}
