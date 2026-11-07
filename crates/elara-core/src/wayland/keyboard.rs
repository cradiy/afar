use smithay::{
    backend::{
        input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
        winit::WinitEvent,
    },
    input::{
        SeatHandler, SeatState,
        keyboard::{FilterResult, KeyboardSource, Keycode},
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{SERIAL_COUNTER, Serial},
};

use super::{InputActivity, Resource, State, WaylandServer, WindowId, WlSurface};

pub(super) struct Trigger {
    pub serial: Serial,
    pub surface: super::ObjectId,
}

impl WaylandServer {
    /// Focused managed window. An explicit popup grab routes keys to its
    /// topmost mapped popup while keeping this window active.
    pub fn keyboard_focus(&self) -> Option<&WindowId> {
        self.state.keyboard_focus.as_ref()
    }

    /// Changes keyboard focus without changing placement or stacking. Only a
    /// mapped, placed native role is eligible. A stale or ineligible target
    /// leaves the current focus unchanged. Returns whether focus changed. Held keys remain
    /// on the seat and are included in the new client's enter state.
    pub fn set_keyboard_focus(&mut self, target: Option<&WindowId>) -> bool {
        if let Some(id) = target
            && (self.state.keyboard_activity != InputActivity::Enabled
                || !self
                    .window(id)
                    .is_some_and(|window| window.location.is_some() && window.native().is_some()))
        {
            return false;
        }
        let previous = self.state.keyboard_focus.clone();
        if self.state.popup_grab.is_some() && self.state.keyboard_focus.as_ref() != target {
            self.state.dismiss_popup_grab();
            self.state.refresh_pointer(InputTime::now());
        }
        self.state.change_keyboard_focus(target.cloned());
        if self.state.input_method.pointer_dirty {
            self.state.refresh_pointer(InputTime::now());
        }
        self.state.keyboard_focus != previous
    }

    /// Feeds an XKB keycode (evdev + 8) from the owner input backend. XKB state
    /// is updated even without focus; all effective transitions are forwarded.
    /// Clients implement repeat from repeat_info; backend repeat is not injected.
    pub fn keyboard_key(&mut self, key: Keycode, state: KeyState, time: InputTime) {
        if self.state.keyboard_activity == InputActivity::Enabled {
            self.state.restore_physical_keyboard();
            // Escape belongs to the active drag. Its paired release must not
            // reach the client after cancellation restored ordinary routing.
            if key.raw() == 9
                && (self.state.data_device.cancel_key
                    || (state == KeyState::Pressed && self.state.data_device.drag.is_some()))
            {
                self.state.data_device.cancel_key = state == KeyState::Pressed;
                if state == KeyState::Pressed {
                    self.state.cancel_drag();
                    self.state.refresh_pointer(time);
                }
                return;
            }
            let keyboard = self.state.keyboard.clone();
            let grabbed = self.state.input_method_grabbed();
            let serial = SERIAL_COUNTER.next_serial();
            let focus = keyboard.current_focus();
            keyboard.input(
                &mut self.state,
                key,
                state,
                serial,
                time,
                |data, modifiers, _| {
                    let mods = modifiers.serialized;
                    data.input_method.physical_modifiers = [
                        mods.depressed,
                        mods.latched,
                        mods.locked,
                        mods.layout_effective,
                    ];
                    if state == KeyState::Pressed {
                        data.keyboard_trigger =
                            focus.clone().filter(|_| !grabbed).map(|surface| Trigger {
                                serial,
                                surface: surface.id(),
                            });
                    }
                    if !grabbed && let Some(surface) = &focus {
                        data.data_device.input(
                            usize::from(state == KeyState::Released),
                            serial,
                            surface.id(),
                        );
                    }
                    FilterResult::<()>::Forward
                },
            );
        }
    }

    /// Routes nested host keyboard and focus events on the owner event loop.
    /// Regaining host focus enables input but does not select a client. Losing
    /// focus or closing releases held keys and clears client activation/focus.
    pub fn handle_keyboard_event(&mut self, event: &WinitEvent) {
        match event {
            WinitEvent::Input(InputEvent::Keyboard { event }) => {
                self.keyboard_key(event.key_code(), event.state(), event.time());
            }
            WinitEvent::Focus(true) if self.state.keyboard_activity != InputActivity::Closed => {
                self.state.keyboard_activity = InputActivity::Enabled;
            }
            WinitEvent::Focus(false) if self.state.keyboard_activity != InputActivity::Closed => {
                self.state.keyboard_activity = InputActivity::Suspended;
                self.state.cancel_keyboard();
                self.state.suspend_popup_grab();
                self.state.refresh_pointer(InputTime::now());
            }
            WinitEvent::CloseRequested => {
                self.state.keyboard_activity = InputActivity::Closed;
                self.state.cancel_keyboard();
                self.state.suspend_popup_grab();
                self.state.refresh_pointer(InputTime::now());
            }
            _ => (),
        }
    }
}

impl State {
    pub(super) fn change_keyboard_focus(&mut self, target: Option<WindowId>) -> bool {
        if self.keyboard_focus == target {
            return false;
        }
        self.keyboard_trigger = None;
        if let Some(old) = self.keyboard_focus.take() {
            self.set_window_activation(&old, false);
        }
        let surface = target.as_ref().map(|id| {
            self.set_window_activation(id, true);
            self.windows[&id.surface].surface().clone()
        });
        self.keyboard_focus = target;
        self.prepare_input_focus_change();
        self.data_device_focus(&self.seat.clone(), surface.as_ref());
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        self.output_update = true;
        true
    }

    fn set_window_activation(&mut self, id: &WindowId, active: bool) {
        let window = &self.windows[&id.surface];
        let native = window.native().expect("keyboard focus owns a native role");
        // Unmapping already resets role state. Destruction can leave a live
        // wl_surface while its role is dead; neither needs another configure.
        if window.surface().is_alive()
            && native.xdg_toplevel().is_alive()
            && native.is_initial_configure_sent()
        {
            native.with_pending_state(|state| {
                if active {
                    state.states.set(xdg_toplevel::State::Activated);
                } else {
                    state.states.unset(xdg_toplevel::State::Activated);
                }
            });
            native.send_pending_configure();
        }
    }

    pub(super) fn cancel_keyboard(&mut self) {
        self.data_device.cancel_key = false;
        self.keyboard_trigger = None;
        self.restore_physical_keyboard();
        let keyboard = self.keyboard.clone();
        keyboard.release_source(self, KeyboardSource::MAIN);
        let mods = keyboard.modifier_state().serialized;
        self.input_method.physical_modifiers = [
            mods.depressed,
            mods.latched,
            mods.locked,
            mods.layout_effective,
        ];
        self.change_keyboard_focus(None);
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn cursor_image(
        &mut self,
        _seat: &smithay::input::Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.change_cursor(image);
    }

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn focus_changed(&mut self, _: &smithay::input::Seat<Self>, focused: Option<&WlSurface>) {
        self.input_method.focus = focused.map(Resource::id);
        self.hide_input_popup();
    }
}

// Smithay requires this for its wl_surface pointer target. No pointer
// constraints global is registered.
impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for State {}
