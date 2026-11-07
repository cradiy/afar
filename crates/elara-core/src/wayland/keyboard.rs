use smithay::{
    backend::{
        input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
        winit::WinitEvent,
    },
    input::{
        SeatHandler, SeatState,
        keyboard::{FilterResult, KeyboardSource, Keycode, KeysymHandle, ModifiersState},
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{SERIAL_COUNTER, Serial},
};

use super::{InputActivity, Resource, State, WaylandServer, WindowId, WlSurface};

pub(super) struct PendingKeys {
    pub window: WindowId,
    pub events: std::collections::VecDeque<(Keycode, KeyState, InputTime)>,
}

pub(super) struct Trigger {
    pub serial: Serial,
    pub surface: super::ObjectId,
}

/// Owner policy decisions for one physical press. The core owns paired release
/// consumption and applies inhibition changes to the current keyboard surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardAction {
    /// Preserve ordinary input-method and application routing.
    Forward,
    /// Consume the press and its release.
    Consume,
    /// Toggle the current surface's inhibitor and consume the pair. Without an
    /// inhibitor, forward the key instead.
    ToggleShortcutInhibition,
}

type Filter =
    dyn FnMut(&ModifiersState, KeysymHandle<'_>, Option<&WindowId>, bool) -> KeyboardAction;

#[derive(Default)]
pub(super) struct KeyFilter {
    callback: Option<Box<Filter>>,
    intercepted: std::collections::HashSet<Keycode>,
}

impl WaylandServer {
    /// Installs the trusted owner's shortcut matcher. It runs once for each
    /// physical press, after XKB updates and drag cancellation, before input
    /// method or application delivery. Consumed releases stay paired across focus
    /// or matcher changes. Virtual keyboard replay never enters this matcher.
    /// The last argument reports effective inhibition for the keyboard surface.
    /// Policy should forward ordinary bindings then, reserving only its explicit
    /// override bindings. No inactive event is sent merely for focus loss.
    ///
    /// During an X11 focus handshake, matching waits with the ordered key queue.
    /// Retiring that queue on cancellation does not invoke the matcher. The
    /// callback should record intent; apply operations outside input dispatch.
    pub fn set_keyboard_filter<F>(&mut self, filter: F)
    where
        F: FnMut(&ModifiersState, KeysymHandle<'_>, Option<&WindowId>, bool) -> KeyboardAction
            + 'static,
    {
        self.state.key_filter.callback = Some(Box::new(filter));
    }

    /// Focused managed window. An explicit popup grab routes keys to its
    /// topmost mapped popup while keeping this window active.
    pub fn keyboard_focus(&self) -> Option<&WindowId> {
        self.state.keyboard_focus.as_ref()
    }

    /// Changes keyboard focus without changing placement or stacking. Only a
    /// mapped, placed role accepting keyboard input is eligible. X11 delivery
    /// waits for its asynchronous XWM handshake. A stale or ineligible target
    /// leaves the current focus unchanged. Returns whether focus changed. Held keys remain
    /// on the seat and are included in the new client's enter state.
    pub fn set_keyboard_focus(&mut self, target: Option<&WindowId>) -> bool {
        if let Some(id) = target
            && (self.state.keyboard_activity != InputActivity::Enabled
                || !self.window(id).is_some_and(|window| {
                    window.is_mapped()
                        && window.location.is_some()
                        && window.x11().is_none_or(|window| {
                            window.input_model() != smithay::xwayland::xwm::WmInputModel::None
                        })
                }))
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
    /// is updated even without focus. A pending X11 handoff temporarily queues
    /// transitions in order until its target is ready. Clients implement repeat
    /// from repeat_info; backend repeat is not injected.
    pub fn keyboard_key(&mut self, key: Keycode, state: KeyState, time: InputTime) {
        self.state.keyboard_key(key, state, time);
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
    pub(super) fn keyboard_key(&mut self, key: Keycode, state: KeyState, time: InputTime) {
        if self.keyboard_activity != InputActivity::Enabled {
            return;
        }
        if let Some(pending) = &mut self.x11_keys {
            // An unresponsive X11 client must not retain unbounded backend input.
            if pending.events.len() == 256 {
                self.cancel_keyboard();
                self.xwm_error = Some("X11 keyboard handoff input queue is full".into());
            } else {
                pending.events.push_back((key, state, time));
            }
            return;
        }
        self.apply_keyboard_key(key, state, time);
    }

    pub(super) fn apply_keyboard_key(&mut self, key: Keycode, state: KeyState, time: InputTime) {
        self.apply_key(key, state, time, true);
    }

    fn apply_key(&mut self, key: Keycode, state: KeyState, time: InputTime, match_shortcut: bool) {
        self.sync_input_method_grab();
        self.restore_physical_keyboard();
        // Escape belongs to the active drag. Its paired release must not
        // reach the client after cancellation restored ordinary routing.
        if key.raw() == 9
            && (self.data_device.cancel_key
                || (state == KeyState::Pressed && self.data_device.drag.is_some()))
        {
            self.data_device.cancel_key = state == KeyState::Pressed;
            if state == KeyState::Pressed {
                self.cancel_drag();
                self.refresh_pointer(time);
            }
            return;
        }
        let keyboard = self.keyboard.clone();
        let grabbed = self.input_method_grabbed();
        let serial = SERIAL_COUNTER.next_serial();
        let focus = keyboard.current_focus();
        let native = focus
            .as_ref()
            .and_then(Resource::client)
            .is_some_and(|client| client.get_data::<super::ClientState>().is_some());
        keyboard.input(self, key, state, serial, time, |data, modifiers, symbol| {
            let mods = modifiers.serialized;
            data.input_method.physical_modifiers = [
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            ];
            let intercepted = match state {
                KeyState::Pressed => {
                    let inhibited = data.shortcuts_inhibited(focus.as_ref());
                    let action = if match_shortcut {
                        data.key_filter
                            .callback
                            .as_mut()
                            .map(|filter| {
                                filter(modifiers, symbol, data.keyboard_focus.as_ref(), inhibited)
                            })
                            .unwrap_or(KeyboardAction::Forward)
                    } else {
                        KeyboardAction::Forward
                    };
                    let consumed = match action {
                        KeyboardAction::Forward => false,
                        KeyboardAction::Consume => true,
                        KeyboardAction::ToggleShortcutInhibition => focus
                            .as_ref()
                            .is_some_and(|surface| data.toggle_shortcut_inhibition(surface)),
                    };
                    if consumed {
                        data.key_filter.intercepted.insert(key);
                        true
                    } else {
                        false
                    }
                }
                KeyState::Released => data.key_filter.intercepted.remove(&key),
            };
            if intercepted {
                data.keyboard_trigger = None;
                return FilterResult::Intercept(());
            }
            if state == KeyState::Pressed {
                data.keyboard_trigger =
                    focus
                        .clone()
                        .filter(|_| !grabbed && native)
                        .map(|surface| Trigger {
                            serial,
                            surface: surface.id(),
                        });
            }
            if !grabbed
                && native
                && let Some(surface) = &focus
            {
                data.data_device.input(
                    usize::from(state == KeyState::Released),
                    serial,
                    surface.id(),
                );
            }
            FilterResult::<()>::Forward
        });
    }

    fn discard_pending_keys(&mut self) {
        if let Some(pending) = self.x11_keys.take() {
            // The Wayland seat has no target during a pending handoff. Retire
            // its events into physical state without sending them to a new client.
            for (key, state, time) in pending.events {
                self.apply_key(key, state, time, false);
            }
        }
    }

    pub(super) fn change_keyboard_focus(&mut self, target: Option<WindowId>) -> bool {
        if self.keyboard_focus == target {
            return false;
        }
        let keyboard = self.keyboard.clone();
        if self.x11_keys.is_some() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            self.discard_pending_keys();
        }
        self.keyboard_trigger = None;
        self.prepare_input_focus_change();
        let was_x11 = self
            .keyboard_focus
            .as_ref()
            .is_some_and(|id| self.windows[&id.surface].x11().is_some());
        if let Some(old) = self.keyboard_focus.take() {
            self.set_window_activation(&old, false);
        }
        let x11 = target
            .as_ref()
            .and_then(|id| self.windows[&id.surface].x11().cloned());
        let surface = target.as_ref().map(|id| {
            self.set_window_activation(id, true);
            self.windows[&id.surface].surface().clone()
        });
        self.keyboard_focus = target.clone();
        if let Some(x11) = x11 {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            self.data_device_focus(&self.seat.clone(), None);
            self.x11_keys = Some(PendingKeys {
                window: target.unwrap(),
                events: Default::default(),
            });
            let result = self.xwm.as_mut().unwrap().set_keyboard_focus(Some(&x11));
            self.xwm_result(result);
        } else {
            if was_x11 {
                let result = self.xwm.as_mut().unwrap().set_keyboard_focus(None);
                self.xwm_result(result);
            }
            self.data_device_focus(&self.seat.clone(), surface.as_ref());
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
        self.sync_input_method_grab();
        self.output_update = true;
        if self.keyboard_focus.is_none() {
            self.placement_update = true;
        }
        true
    }

    fn set_window_activation(&mut self, id: &WindowId, active: bool) {
        let window = &self.windows[&id.surface];
        if let Some(x11) = window.x11().filter(|window| window.alive()).cloned() {
            self.xwm_result(x11.set_activated(active));
            return;
        }
        let Some(native) = window.native() else {
            return;
        };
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
        let keyboard = self.keyboard.clone();
        if self.x11_keys.is_some() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            self.discard_pending_keys();
        }
        self.restore_physical_keyboard();
        // release_source bypasses filters, including for input-method grabs.
        // Retire consumed keys first so the grab cannot receive orphan releases.
        for key in std::mem::take(&mut self.key_filter.intercepted) {
            keyboard.input(
                self,
                key,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
                |_, _, _| FilterResult::Intercept(()),
            );
        }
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
        self.input_method.focus = focused
            .filter(|surface| {
                surface
                    .client()
                    .is_some_and(|client| client.get_data::<super::ClientState>().is_some())
            })
            .map(Resource::id);
        self.hide_input_popup();
    }
}

// Smithay requires this for its wl_surface pointer target. No pointer
// constraints global is registered.
impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for State {}
