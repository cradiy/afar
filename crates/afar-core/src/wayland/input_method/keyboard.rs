use smithay::{
    backend::input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
    input::keyboard::Keycode,
    utils::SERIAL_COUNTER,
    wayland::{
        input_method::{InputMethodKeyboardGrab, InputMethodSeat},
        virtual_keyboard::{
            VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler,
            VirtualKeyboardSpecialEvent,
        },
    },
};

use super::*;

#[derive(Default)]
pub(in super::super) struct VirtualKeys {
    pub(in super::super) forwarded: Vec<Keycode>,
    modifiers: Option<[u32; 4]>,
}

impl State {
    pub(in super::super) fn sync_input_method_grab(&mut self) {
        let keyboard = self.keyboard.clone();
        let x11 = self
            .focused_window()
            .is_some_and(|id| self.windows[&id.surface].x11().is_some());
        if x11 || self.session_lock.active() {
            let grab = keyboard
                .with_grab(|_, grab| grab.downcast_ref::<InputMethodKeyboardGrab>().cloned())
                .flatten();
            if let Some(grab) = grab {
                self.prepare_input_focus_change();
                self.input_method.suspended_grab = Some(grab);
                keyboard.unset_grab(self);
            }
        } else if !self.seat.input_method().keyboard_grabbed() {
            self.input_method.suspended_grab = None;
        } else if self.keyboard_focus.is_some()
            && let Some(grab) = self.input_method.suspended_grab.take()
            && !keyboard.is_grabbed()
        {
            self.release_forwarded_physical_keys();
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.set_grab(self, grab.clone(), serial);
            grab.send_modifiers(
                &keyboard.keymap_file(),
                keyboard.modifier_state().serialized,
                serial,
            );
        }
    }

    pub(in super::super) fn input_method_grabbed(&self) -> bool {
        self.keyboard
            .with_grab(|_, grab| grab.is::<InputMethodKeyboardGrab>())
            .unwrap_or(false)
    }

    pub(in super::super) fn restore_physical_keyboard(&mut self) {
        if !std::mem::take(&mut self.input_method.virtual_state) {
            return;
        }
        let keyboard = self.keyboard.clone();
        let keymap = self.input_method.physical_keymap.clone();
        if keyboard.keymap_file().id() != keymap.id() {
            keyboard
                .set_keymap_from_keymap_file(self, keymap)
                .expect("physical keymap was already compiled");
        }
        let mods = self.input_method.physical_modifiers.serialized;
        keyboard.with_xkb_state(self, |mut state| {
            state.set_modifier_mask(
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            )
        });
    }

    pub(in super::super) fn release_forwarded_physical_keys(&mut self) {
        let keyboard = self.keyboard.clone();
        let mut pressed: Vec<_> = keyboard.pressed_keys().into_iter().collect();
        pressed.sort_unstable_by_key(|key| key.raw());
        for key in pressed {
            keyboard.input_forward_bypassing_grab(
                self,
                key,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
                false,
            );
        }
    }

    pub(in super::super) fn prepare_input_focus_change(&mut self) {
        self.key_filter.cancel_press();
        let mut keys = Vec::new();
        for device in self.input_method.devices.values_mut() {
            device.modifiers = None;
            keys.append(&mut device.forwarded);
        }
        let keyboard = self.keyboard.clone();
        for key in keys {
            keyboard.input_forward_bypassing_grab(
                self,
                key,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
                true,
            );
        }
        self.restore_physical_keyboard();
    }

    fn virtual_keyboard_allowed(&self, device: &VirtualKeyboardDevice) -> bool {
        let seat = Seat::<Self>::from_resource(device.wl_seat())
            .expect("virtual device belongs to a live seat");
        seat.get_keyboard().as_ref() == Some(&self.keyboard)
            && !self.session_lock.active()
            && self.input_activity == super::super::InputActivity::Enabled
            && self.input_method.focus.is_some()
            && self.input_method_grabbed()
            && seat.input_method().keyboard_grab_client() == device.client()
    }

    fn activate_virtual_keymap(&mut self, device: &VirtualKeyboardDevice) {
        let keyboard = self.keyboard.clone();
        let keymap = device
            .keymap()
            .unwrap_or_else(|| self.input_method.physical_keymap.clone());
        self.input_method.virtual_state = true;
        if keyboard.keymap_file().id() != keymap.id() {
            keyboard
                .set_keymap_from_keymap_file(self, keymap)
                .expect("virtual keymap was already compiled");
        }
        if let Some(mods) = self.input_method.devices[device].modifiers {
            keyboard.with_xkb_state(self, |mut state| {
                state.set_modifier_mask(mods[0], mods[1], mods[2], mods[3])
            });
        }
    }
}

impl VirtualKeyboardHandler for State {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        if self.handle_transient_keyboard_event(&event) {
            return;
        }
        match event {
            InputEvent::DeviceAdded { device } => {
                self.input_method
                    .devices
                    .insert(device, VirtualKeys::default());
            }
            InputEvent::DeviceRemoved { device } => {
                if let Some(keys) = self.input_method.devices.remove(&device) {
                    let keyboard = self.keyboard.clone();
                    for key in keys.forwarded {
                        keyboard.input_forward_bypassing_grab(
                            self,
                            key,
                            KeyState::Released,
                            SERIAL_COUNTER.next_serial(),
                            InputTime::now(),
                            true,
                        );
                    }
                }
                self.restore_physical_keyboard();
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                device,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            }) => {
                self.input_method
                    .devices
                    .get_mut(&device)
                    .unwrap()
                    .modifiers = Some([mods_depressed, mods_latched, mods_locked, group]);
                if self.virtual_keyboard_allowed(&device) {
                    let before = self.keyboard.modifier_state().serialized;
                    self.activate_virtual_keymap(&device);
                    if self.keyboard.modifier_state().serialized == before {
                        let keyboard = self.keyboard.clone();
                        keyboard.advertise_modifier_state(self);
                    }
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device }) => {
                if self.virtual_keyboard_allowed(&device) {
                    self.activate_virtual_keymap(&device);
                }
            }
            InputEvent::Keyboard { event } => {
                let device = event.device();
                if !self.virtual_keyboard_allowed(&device) {
                    return;
                }
                let key = event.key_code();
                let forwarded = &mut self
                    .input_method
                    .devices
                    .get_mut(&device)
                    .unwrap()
                    .forwarded;
                match event.state() {
                    KeyState::Pressed if !forwarded.contains(&key) => forwarded.push(key),
                    KeyState::Released if forwarded.contains(&key) => {
                        forwarded.retain(|held| *held != key)
                    }
                    _ => return,
                }
                self.activate_virtual_keymap(&device);
                let keyboard = self.keyboard.clone();
                let serial = SERIAL_COUNTER.next_serial();
                let focus = keyboard.current_focus();
                if let Some(surface) = &focus {
                    self.input_serials.record(
                        usize::from(event.state() == KeyState::Released),
                        serial,
                        surface.id(),
                    );
                }
                if event.state() == KeyState::Pressed {
                    self.keyboard_trigger =
                        focus.map(|surface| super::super::input_activity::Trigger {
                            serial,
                            release: None,
                            surface: surface.id(),
                        });
                } else if let Some(trigger) = &mut self.keyboard_trigger
                    && focus
                        .as_ref()
                        .is_some_and(|surface| surface.id() == trigger.surface)
                {
                    trigger.release = Some(serial);
                }
                keyboard.input_forward_bypassing_grab(
                    self,
                    key,
                    event.state(),
                    serial,
                    event.time(),
                    true,
                );
            }
            _ => unreachable!("virtual keyboards only emit keyboard and device events"),
        }
    }
}
