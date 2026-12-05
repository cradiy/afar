use smithay::{
    input::keyboard::KeymapFile,
    utils::SERIAL_COUNTER,
    wayland::input_method::{InputMethodKeyboardGrab, InputMethodSeat},
};

use super::super::WaylandServer;

impl WaylandServer {
    /// Physical holds and virtual replay releases belong to their original map.
    pub fn keyboard_configuration_ready(&self) -> bool {
        self.state.keyboard.pressed_keys().is_empty()
            && self
                .state
                .input_method
                .devices
                .values()
                .all(|keys| keys.forwarded.is_empty())
    }

    /// Apply a previously compiled map at a quiescent keyboard boundary.
    /// Configuration owners validate repeat values and defer while keys are held.
    pub fn configure_keyboard(&mut self, keymap: KeymapFile, rate: i32, delay: i32) -> bool {
        assert!(rate >= 0 && delay >= 0);
        let changed = keymap.id() != self.state.input_method.physical_keymap.id();
        let repeat_changed = self.state.keyboard_repeat != (rate, delay);
        if !changed && !repeat_changed {
            return false;
        }
        assert!(self.keyboard_configuration_ready());
        let state = &mut self.state;
        let keyboard = state.keyboard.clone();
        if changed {
            state.restore_physical_keyboard();
            keyboard
                .set_keymap_from_keymap_file(state, keymap.clone())
                .expect("configuration keymap was already compiled");
            state.input_method.physical_keymap = keymap;
            state.input_method.physical_modifiers = keyboard.modifier_state();
            state.key_filter.cancel_press();
            let grab = keyboard
                .with_grab(|_, grab| grab.downcast_ref::<InputMethodKeyboardGrab>().cloned())
                .flatten()
                .or_else(|| state.input_method.suspended_grab.clone());
            if let Some(grab) = grab {
                grab.send_modifiers(
                    &keyboard.keymap_file(),
                    keyboard.modifier_state().serialized,
                    SERIAL_COUNTER.next_serial(),
                );
            }
        }
        if repeat_changed {
            keyboard.change_repeat_info(rate, delay);
            state.seat.input_method().send_repeat_info(rate, delay);
            for runtime in state.agent_spaces.runtimes.values() {
                runtime.keyboard.change_repeat_info(rate, delay);
            }
            state.keyboard_repeat = (rate, delay);
        }
        true
    }
}
