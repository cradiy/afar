use std::collections::{HashMap, HashSet};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, ButtonState, Event, InputEvent, InputTime, KeyState,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        Seat,
        keyboard::{KeyboardHandle, Keycode, XkbConfig},
        pointer::{ButtonEvent, MotionEvent, PointerHandle, RelativeMotionEvent},
    },
    reexports::{
        wayland_protocols::ext::transient_seat::v1::server::{
            ext_transient_seat_manager_v1::{self as manager, ExtTransientSeatManagerV1},
            ext_transient_seat_v1::{self as transient, ExtTransientSeatV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientId, GlobalId},
            protocol::{wl_seat::WlSeat, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        virtual_keyboard::{
            VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardSpecialEvent,
        },
        virtual_pointer::{VirtualPointerBackend, VirtualPointerSpecialEvent},
    },
};

use super::{
    ClientState, InputActivity, ObjectId, OutputConfiguration, State, pointer::axis_frame,
};

const MAX_TRANSIENT_SEATS: usize = 32;

struct TransientSeat {
    seat: Seat<State>,
    global: GlobalId,
    pointer: Option<PointerHandle<State>>,
    pointer_devices: usize,
    pointer_location: Point<f64, Logical>,
    pointer_buttons: HashSet<u32>,
    keyboard: Option<KeyboardHandle<State>>,
    keyboard_devices: usize,
    keyboard_focus: Option<WlSurface>,
    keyboard_forwarded: HashMap<VirtualKeyboardDevice, Vec<Keycode>>,
    keyboard_modifiers: HashMap<VirtualKeyboardDevice, [u32; 4]>,
}

pub(super) struct TransientSeats {
    _global: GlobalId,
    next_id: u64,
    entries: HashMap<ObjectId, TransientSeat>,
    retired_globals: Vec<GlobalId>,
}

impl TransientSeats {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<State, ExtTransientSeatManagerV1, _>(1, ()),
            next_id: 0,
            entries: HashMap::new(),
            retired_globals: Vec::new(),
        }
    }

    pub(super) fn take_retired_globals(&mut self) -> Vec<GlobalId> {
        std::mem::take(&mut self.retired_globals)
    }
}

impl State {
    fn transient_seat_key_for_seat(&self, seat: &Seat<State>) -> Option<ObjectId> {
        self.transient_seats
            .entries
            .iter()
            .find_map(|(id, entry)| (entry.seat == *seat).then(|| id.clone()))
    }

    fn transient_seat_key_for_resource(&self, seat: &WlSeat) -> Option<ObjectId> {
        let seat = Seat::<State>::from_resource(seat)?;
        self.transient_seat_key_for_seat(&seat)
    }

    pub(super) fn is_transient_seat(&self, seat: &WlSeat) -> bool {
        self.transient_seat_key_for_resource(seat).is_some()
    }

    pub(super) fn transient_seat_pointer_added(&mut self, seat: &WlSeat) -> bool {
        let Some(key) = self.transient_seat_key_for_resource(seat) else {
            return false;
        };
        let entry = self.transient_seats.entries.get_mut(&key).unwrap();
        entry.pointer_devices += 1;
        if entry.pointer.is_none() {
            entry.pointer = Some(entry.seat.add_pointer());
        }
        true
    }

    pub(super) fn transient_seat_pointer_removed(&mut self, seat: &WlSeat) -> bool {
        let Some(key) = self.transient_seat_key_for_resource(seat) else {
            return false;
        };
        let (pointer, held_buttons, remove_cap) = {
            let entry = self.transient_seats.entries.get_mut(&key).unwrap();
            entry.pointer_devices = entry.pointer_devices.saturating_sub(1);
            let remove_cap = entry.pointer_devices == 0;
            let held = if remove_cap {
                entry.pointer_buttons.drain().collect()
            } else {
                Vec::new()
            };
            (entry.pointer.clone(), held, remove_cap)
        };
        if let Some(pointer) = pointer {
            let now = InputTime::now();
            for button in held_buttons {
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: now,
                        button,
                        state: ButtonState::Released,
                    },
                );
            }
            if remove_cap {
                let location = self.transient_seats.entries[&key].pointer_location;
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: now,
                    },
                );
                pointer.frame(self);
                if let Some(entry) = self.transient_seats.entries.get_mut(&key) {
                    entry.pointer = None;
                    entry.seat.remove_pointer();
                }
            } else {
                pointer.frame(self);
            }
        }
        true
    }

    pub(super) fn dispatch_transient_pointer_event(
        &mut self,
        seat: &WlSeat,
        event: InputEvent<VirtualPointerBackend>,
        mapped_output: Option<OutputConfiguration>,
    ) -> bool {
        let Some(key) = self.transient_seat_key_for_resource(seat) else {
            return false;
        };
        if self.input_activity != InputActivity::Enabled
            || self.session_lock.active()
            || self.outputs.is_empty()
        {
            return true;
        }
        let Some(pointer) = self.transient_seats.entries[&key].pointer.clone() else {
            return true;
        };
        match event {
            InputEvent::PointerMotion { event } => {
                let delta = event.delta();
                let current = self.transient_seats.entries[&key].pointer_location;
                let next = current + delta;
                let location = mapped_output
                    .map(|output| output.clamp_input(next))
                    .or_else(|| self.outputs.clamp_input(next))
                    .unwrap_or(next);
                self.transient_seats.entries.get_mut(&key).unwrap().pointer_location = location;
                let focus = self
                    .pointer_hit(location)
                    .filter(|hit| self.popup_pointer_allowed(&hit.surface.id()))
                    .map(|hit| {
                        let origin = hit.transform().input_origin(location);
                        (hit.surface, origin)
                    });
                pointer.motion(
                    self,
                    focus.clone(),
                    &MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time(),
                    },
                );
                pointer.relative_motion(
                    self,
                    focus,
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        time: event.time(),
                    },
                );
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let Some(output) = mapped_output
                    .or_else(|| self.outputs.focused().map(|output| output.configuration))
                else {
                    return true;
                };
                let size = output.oriented_size();
                let location = output.oriented_location(
                    (event.x_transformed(size.w), event.y_transformed(size.h)).into(),
                );
                self.transient_seats.entries.get_mut(&key).unwrap().pointer_location = location;
                let focus = self
                    .pointer_hit(location)
                    .filter(|hit| self.popup_pointer_allowed(&hit.surface.id()))
                    .map(|hit| {
                        let origin = hit.transform().input_origin(location);
                        (hit.surface, origin)
                    });
                pointer.motion(
                    self,
                    focus,
                    &MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time(),
                    },
                );
            }
            InputEvent::PointerButton { event } => {
                let button = event.button_code();
                let state = event.state();
                let changed = {
                    let buttons = &mut self
                        .transient_seats
                        .entries
                        .get_mut(&key)
                        .unwrap()
                        .pointer_buttons;
                    match state {
                        ButtonState::Pressed => buttons.insert(button),
                        ButtonState::Released => buttons.remove(&button),
                    }
                };
                if !changed {
                    return true;
                }
                let location = self.transient_seats.entries[&key].pointer_location;
                let focus = self
                    .pointer_hit(location)
                    .filter(|hit| self.popup_pointer_allowed(&hit.surface.id()))
                    .map(|hit| {
                        let origin = hit.transform().input_origin(location);
                        (hit.surface, origin)
                    });
                if pointer.current_focus() != focus.as_ref().map(|(s, _)| s.clone()) {
                    pointer.motion(
                        self,
                        focus.clone(),
                        &MotionEvent {
                            location,
                            serial: SERIAL_COUNTER.next_serial(),
                            time: event.time(),
                        },
                    );
                }
                if state == ButtonState::Pressed
                    && let Some((surface, _)) = &focus
                    && let Some(entry) = self.transient_seats.entries.get_mut(&key)
                {
                    entry.keyboard_focus = Some(surface.clone());
                }
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time(),
                        button,
                        state,
                    },
                );
            }
            InputEvent::PointerAxis { event } => {
                let mut frame = axis_frame::<VirtualPointerBackend>(&event);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    if event.amount(axis) == Some(0.) && event.amount_v120(axis).is_none() {
                        frame = frame.stop(axis);
                    }
                }
                pointer.axis(self, frame);
            }
            InputEvent::Special(VirtualPointerSpecialEvent::Frame { .. }) => {
                pointer.frame(self);
            }
            _ => {}
        }
        true
    }

    pub(super) fn handle_transient_keyboard_event(
        &mut self,
        event: &InputEvent<VirtualKeyboardBackend>,
    ) -> bool {
        let device = match event {
            InputEvent::DeviceAdded { device } | InputEvent::DeviceRemoved { device } => {
                device.clone()
            }
            InputEvent::Keyboard { event } => event.device(),
            InputEvent::Special(
                VirtualKeyboardSpecialEvent::Modifiers { device, .. }
                | VirtualKeyboardSpecialEvent::KeymapChanged { device },
            ) => device.clone(),
            _ => return false,
        };
        let Some(key) = self.transient_seat_key_for_resource(device.wl_seat()) else {
            return false;
        };
        match event {
            InputEvent::DeviceAdded { .. } => {
                let physical_keymap = self.input_method.physical_keymap.clone();
                let new_kbd = {
                    let entry = self.transient_seats.entries.get_mut(&key).unwrap();
                    entry.keyboard_devices += 1;
                    entry.keyboard_forwarded.insert(device, Vec::new());
                    if entry.keyboard.is_none() {
                        entry.seat.add_keyboard(XkbConfig::default(), 600, 25).ok()
                    } else {
                        None
                    }
                };
                if let Some(kbd) = new_kbd {
                    let _ = kbd.set_keymap_from_keymap_file(self, physical_keymap);
                    if let Some(entry) = self.transient_seats.entries.get_mut(&key) {
                        entry.keyboard = Some(kbd);
                    }
                }
            }
            InputEvent::DeviceRemoved { .. } => {
                let (kbd, forwarded, remove_cap) = {
                    let entry = self.transient_seats.entries.get_mut(&key).unwrap();
                    let forwarded = entry
                        .keyboard_forwarded
                        .remove(&device)
                        .unwrap_or_default();
                    entry.keyboard_modifiers.remove(&device);
                    entry.keyboard_devices = entry.keyboard_devices.saturating_sub(1);
                    let remove_cap = entry.keyboard_devices == 0;
                    (entry.keyboard.clone(), forwarded, remove_cap)
                };
                if let Some(kbd) = kbd {
                    let now = InputTime::now();
                    for code in forwarded {
                        kbd.input_forward_bypassing_grab(
                            self,
                            code,
                            KeyState::Released,
                            SERIAL_COUNTER.next_serial(),
                            now,
                            true,
                        );
                    }
                    if remove_cap {
                        kbd.set_focus(self, None, SERIAL_COUNTER.next_serial());
                        if let Some(entry) = self.transient_seats.entries.get_mut(&key) {
                            entry.keyboard = None;
                            entry.seat.remove_keyboard();
                        }
                    }
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { .. }) => {
                if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
                    return true;
                }
                if let Some(keymap) = device.keymap()
                    && let Some(kbd) = self.transient_seats.entries[&key].keyboard.clone()
                    && kbd.keymap_file().id() != keymap.id()
                {
                    let _ = kbd.set_keymap_from_keymap_file(self, keymap);
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            }) => {
                if let Some(entry) = self.transient_seats.entries.get_mut(&key) {
                    entry.keyboard_modifiers.insert(
                        device,
                        [*mods_depressed, *mods_latched, *mods_locked, *group],
                    );
                }
                if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
                    return true;
                }
                if let Some(kbd) = self.transient_seats.entries[&key].keyboard.clone() {
                    let before = kbd.modifier_state().serialized;
                    kbd.with_xkb_state(self, |mut state| {
                        state.set_modifier_mask(
                            *mods_depressed,
                            *mods_latched,
                            *mods_locked,
                            *group,
                        );
                    });
                    if kbd.modifier_state().serialized == before {
                        kbd.advertise_modifier_state(self);
                    }
                }
            }
            InputEvent::Keyboard { event } => {
                if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
                    return true;
                }
                let code = event.key_code();
                let state = event.state();
                let accepted = {
                    let forwarded = self
                        .transient_seats
                        .entries
                        .get_mut(&key)
                        .unwrap()
                        .keyboard_forwarded
                        .entry(device.clone())
                        .or_default();
                    match state {
                        KeyState::Pressed if !forwarded.contains(&code) => {
                            forwarded.push(code);
                            true
                        }
                        KeyState::Released if forwarded.contains(&code) => {
                            forwarded.retain(|held| *held != code);
                            true
                        }
                        _ => false,
                    }
                };
                if !accepted {
                    return true;
                }
                let Some(kbd) = self.transient_seats.entries[&key].keyboard.clone() else {
                    return true;
                };
                if let Some(keymap) = device.keymap()
                    && kbd.keymap_file().id() != keymap.id()
                {
                    let _ = kbd.set_keymap_from_keymap_file(self, keymap);
                }
                if let Some(mods) = self.transient_seats.entries[&key]
                    .keyboard_modifiers
                    .get(&device)
                    .copied()
                {
                    kbd.with_xkb_state(self, |mut state| {
                        state.set_modifier_mask(mods[0], mods[1], mods[2], mods[3]);
                    });
                }
                let target = self.transient_seats.entries[&key]
                    .keyboard_focus
                    .clone()
                    .filter(|surface| {
                        surface.is_alive() && self.surface_origin(surface).is_some()
                    })
                    .or_else(|| {
                        self.keyboard.current_focus().filter(|surface| {
                            surface.is_alive()
                                && self.lock_surface(surface).is_none()
                                && self.surface_origin(surface).is_some()
                        })
                    });
                if kbd.current_focus() != target {
                    kbd.set_focus(self, target, SERIAL_COUNTER.next_serial());
                }
                kbd.input_forward_bypassing_grab(
                    self,
                    code,
                    state,
                    SERIAL_COUNTER.next_serial(),
                    event.time(),
                    true,
                );
            }
            _ => {}
        }
        true
    }

    pub(super) fn cancel_transient_seats_input(&mut self) {
        let keys: Vec<ObjectId> = self.transient_seats.entries.keys().cloned().collect();
        let now = InputTime::now();
        for key in keys {
            let (pointer, buttons, location, kbd, forwarded) = {
                let Some(entry) = self.transient_seats.entries.get_mut(&key) else {
                    continue;
                };
                let buttons: Vec<u32> = entry.pointer_buttons.drain().collect();
                let mut keys_down = Vec::new();
                for list in entry.keyboard_forwarded.values_mut() {
                    keys_down.append(list);
                }
                (
                    entry.pointer.clone(),
                    buttons,
                    entry.pointer_location,
                    entry.keyboard.clone(),
                    keys_down,
                )
            };
            if let Some(pointer) = pointer {
                for button in buttons {
                    pointer.button(
                        self,
                        &ButtonEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time: now,
                            button,
                            state: ButtonState::Released,
                        },
                    );
                }
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: now,
                    },
                );
                pointer.frame(self);
            }
            if let Some(kbd) = kbd {
                for code in forwarded {
                    kbd.input_forward_bypassing_grab(
                        self,
                        code,
                        KeyState::Released,
                        SERIAL_COUNTER.next_serial(),
                        now,
                        true,
                    );
                }
                kbd.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
    }

    pub(super) fn retire_transient_seat_surface(&mut self, surface_id: &ObjectId) {
        let keys: Vec<ObjectId> = self.transient_seats.entries.keys().cloned().collect();
        let now = InputTime::now();
        for key in keys {
            let (clear_ptr, clear_kbd, location) = {
                let Some(entry) = self.transient_seats.entries.get_mut(&key) else {
                    continue;
                };
                if entry
                    .keyboard_focus
                    .as_ref()
                    .is_some_and(|surface| surface.id() == *surface_id)
                {
                    entry.keyboard_focus = None;
                }
                let clear_ptr = entry.pointer.clone().filter(|ptr| {
                    ptr.current_focus()
                        .is_some_and(|surface| surface.id() == *surface_id)
                });
                let clear_kbd = entry.keyboard.clone().filter(|kbd| {
                    kbd.current_focus()
                        .is_some_and(|surface| surface.id() == *surface_id)
                });
                (clear_ptr, clear_kbd, entry.pointer_location)
            };
            if let Some(pointer) = clear_ptr {
                pointer.motion(
                    self,
                    None,
                    &MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: now,
                    },
                );
                pointer.frame(self);
            }
            if let Some(kbd) = clear_kbd {
                kbd.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
    }

    fn destroy_transient_seat(&mut self, id: &ObjectId) {
        let Some(mut entry) = self.transient_seats.entries.remove(id) else {
            return;
        };
        let now = InputTime::now();
        if let Some(pointer) = entry.pointer.take() {
            for button in entry.pointer_buttons.drain() {
                pointer.button(
                    self,
                    &ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: now,
                        button,
                        state: ButtonState::Released,
                    },
                );
            }
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: entry.pointer_location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time: now,
                },
            );
            pointer.frame(self);
            entry.seat.remove_pointer();
        }
        if let Some(kbd) = entry.keyboard.take() {
            for keys in entry.keyboard_forwarded.values_mut() {
                for code in keys.drain(..) {
                    kbd.input_forward_bypassing_grab(
                        self,
                        code,
                        KeyState::Released,
                        SERIAL_COUNTER.next_serial(),
                        now,
                        true,
                    );
                }
            }
            kbd.set_focus(self, None, SERIAL_COUNTER.next_serial());
            entry.seat.remove_keyboard();
        }
        self.transient_seats.retired_globals.push(entry.global);
    }
}

impl GlobalDispatch<ExtTransientSeatManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtTransientSeatManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_unrestricted(&client)
    }
}

impl Dispatch<ExtTransientSeatManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &ExtTransientSeatManagerV1,
        request: manager::Request,
        _: &(),
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::Create { seat: new_seat } => {
                let resource = data_init.init(new_seat, ());
                if state.transient_seats.entries.len() >= MAX_TRANSIENT_SEATS
                    || state.session_lock.active()
                    || state.input_activity == InputActivity::Closed
                {
                    resource.denied();
                    return;
                }
                state.transient_seats.next_id = state
                    .transient_seats
                    .next_id
                    .checked_add(1)
                    .expect("transient seat identity exhausted");
                let seat_name = format!("afar-transient-{}", state.transient_seats.next_id);
                let seat = state.seats.new_wl_seat_with_filter(
                    display,
                    seat_name,
                    ClientState::is_desktop,
                );
                let global = seat.global().expect("new_wl_seat always creates a global");
                let Some(global_name) = display
                    .backend_handle()
                    .global_name(global.clone(), client.id())
                else {
                    state.transient_seats.retired_globals.push(global);
                    resource.denied();
                    return;
                };
                state.transient_seats.entries.insert(
                    resource.id(),
                    TransientSeat {
                        seat,
                        global,
                        pointer: None,
                        pointer_devices: 0,
                        pointer_location: Point::from((0.0, 0.0)),
                        pointer_buttons: HashSet::new(),
                        keyboard: None,
                        keyboard_devices: 0,
                        keyboard_focus: None,
                        keyboard_forwarded: HashMap::new(),
                        keyboard_modifiers: HashMap::new(),
                    },
                );
                resource.ready(global_name);
            }
            manager::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ExtTransientSeatV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ExtTransientSeatV1,
        request: transient::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, transient::Request::Destroy) {
            state.destroy_transient_seat(&resource.id());
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &ExtTransientSeatV1, _: &()) {
        state.destroy_transient_seat(&resource.id());
    }
}
