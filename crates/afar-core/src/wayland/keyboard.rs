mod configuration;

use smithay::{
    backend::{
        input::{Event, InputEvent, InputTime, KeyState, KeyboardKeyEvent},
        winit::WinitEvent,
    },
    input::{
        SeatHandler, SeatState,
        keyboard::{
            FilterResult, KeyboardHandle, KeyboardSource, Keycode, KeysymHandle, ModifiersState,
        },
    },
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::SERIAL_COUNTER,
};

use super::{
    InputActivity, Resource, State, WaylandServer, Window, WindowId, WlSurface,
    input_activity::Trigger, scene::SceneOwner,
};

#[derive(Clone, Copy)]
pub(super) struct KeyInput {
    pub source: KeyboardSource,
    pub key: Keycode,
    pub state: KeyState,
    pub time: InputTime,
}

pub(super) struct PendingKeys {
    pub window: WindowId,
    pub events: std::collections::VecDeque<KeyInput>,
}

/// Owner policy decisions for one physical press. The core owns paired release
/// consumption and applies inhibition changes to the current keyboard surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardAction {
    /// Preserve ordinary input-method and application routing.
    Forward,
    /// Consume the press and its release. XKB modifier changes remain visible.
    Consume,
    /// Consume a modifier. An active keyboard window operation retains its held
    /// direction shortcut instead of replacing it with this modifier press.
    ConsumeModifier,
    /// Toggle the current surface's inhibitor and consume the pair. Without an
    /// inhibitor, forward the key instead.
    ToggleShortcutInhibition,
}

type Filter = dyn FnMut(
    &ModifiersState,
    KeysymHandle<'_>,
    Option<&WindowId>,
    bool,
    bool,
    Option<super::KeyboardWindowOperation>,
) -> KeyboardAction;

/// One consumed physical shortcut press in its original input context. Releasing
/// it or leaving that context permanently retires the token. Keyboard window
/// operations may adjust modifiers while keeping the same direction press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardPress {
    key: Keycode,
    generation: u64,
}

#[derive(Default)]
pub(super) struct KeyFilter {
    callback: Option<Box<Filter>>,
    intercepted: std::collections::HashSet<Keycode>,
    press: Option<KeyboardPress>,
    press_generation: u64,
}

impl KeyFilter {
    pub(super) fn cancel_press(&mut self) {
        self.press = None;
    }
}

impl WaylandServer {
    /// Physical transitions awaiting an X11 focus handshake retain their original matcher.
    pub fn keyboard_handoff_pending(&self) -> bool {
        self.state.x11_keys.is_some()
    }

    /// Installs the trusted owner's shortcut matcher. It runs once for each
    /// physical press, after XKB updates and drag cancellation, before input
    /// method or application delivery. Consumed releases stay paired across focus
    /// or matcher changes. Virtual keyboard replay never enters this matcher.
    /// The last arguments report effective shortcut inhibition, whether a
    /// session lock is active, and the current core-owned keyboard window
    /// operation. They are sampled for this press. When locked, no desktop
    /// window target or operation is exposed and shortcut inhibition toggle
    /// is disabled; policy should forward ordinary bindings and reserve only
    /// explicit lock-allowed bindings.
    ///
    /// During an X11 focus handshake, matching waits with the ordered key queue.
    /// Retiring that queue on cancellation does not invoke the matcher. The
    /// callback should record intent; apply operations outside input dispatch.
    pub fn set_keyboard_filter<F>(&mut self, filter: F)
    where
        F: FnMut(
                &ModifiersState,
                KeysymHandle<'_>,
                Option<&WindowId>,
                bool,
                bool,
                Option<super::KeyboardWindowOperation>,
            ) -> KeyboardAction
            + 'static,
    {
        self.state.key_filter.cancel_press();
        self.state.key_filter.callback = Some(Box::new(filter));
    }

    /// Capture the current consumed shortcut press for an owner-held operation.
    /// Keyboard window mode modifier adjustments leave this capture unchanged.
    /// A token cannot become active again after its input context is retired.
    pub fn keyboard_shortcut_press(&self, key: Keycode) -> Option<KeyboardPress> {
        self.state.key_filter.press.filter(|press| press.key == key)
    }

    pub fn keyboard_shortcut_held(&self, press: KeyboardPress) -> bool {
        self.state.key_filter.press == Some(press)
    }

    /// Whether an intercepted physical key remains down in the active session.
    /// Unlike an operation token, this survives ordinary focus changes.
    pub fn keyboard_shortcut_key_held(&self, key: Keycode) -> bool {
        self.input_active()
            && !self.session_locked()
            && self.state.key_filter.intercepted.contains(&key)
    }

    /// The compiled physical keymap used by seat-owner bindings. Input-method
    /// replay can replace the active client keymap without changing this map.
    pub fn physical_keyboard_keymap(&self) -> smithay::input::keyboard::KeymapFile {
        self.state.input_method.physical_keymap.clone()
    }

    /// Physical XKB indicators, independent of the input method's replay keymap.
    /// The authorized device owner applies this snapshot to hardware keyboards.
    pub fn keyboard_leds(&self) -> smithay::input::keyboard::LedState {
        self.state.physical_leds
    }

    /// Physical modifiers for owner bindings, independent of an input method's
    /// virtual keymap and modifier replay. Reading this does not switch keymaps.
    pub fn physical_keyboard_modifiers(&self) -> ModifiersState {
        self.state.input_method.physical_modifiers
    }

    /// Focused managed window. An explicit popup grab routes keys to its
    /// topmost mapped popup while keeping this window active.
    pub fn keyboard_focus(&self) -> Option<&WindowId> {
        self.state.focused_window()
    }

    /// A window handoff, shell surface or delivered protocol focus currently
    /// owns the keyboard. A shell target is not a managed window.
    pub fn has_keyboard_focus(&self) -> bool {
        self.state.keyboard_focus.is_some() || self.state.keyboard.current_focus().is_some()
    }

    /// Resolves an application window (including minimized windows) with committed
    /// surface content. Bufferless or unmapped surfaces and X11 helper, menu, tray,
    /// or skip-taskbar/pager windows are excluded.
    pub fn window_switcher_target(&self, id: &WindowId) -> Option<&super::Window> {
        let target = self.state.switcher_target(id)?;
        let window = self.window(&target)?;
        let geometry = window.geometry()?;
        let has_buffer = smithay::backend::renderer::utils::with_renderer_surface_state(
            window.surface(),
            |state| state.buffer().is_some(),
        )
        .unwrap_or(false);
        if !has_buffer || geometry.size.w <= 0 || geometry.size.h <= 0 {
            return None;
        }
        if let Some(x11) = window.x11() {
            use smithay::xwayland::xwm::WmWindowType;
            let normal_x11 = !x11.is_override_redirect()
                && !x11.is_skip_taskbar()
                && !x11.is_skip_pager()
                && matches!(
                    x11.window_type(),
                    None | Some(WmWindowType::Normal | WmWindowType::Dialog)
                )
                && geometry.size.w > 1
                && geometry.size.h > 1;
            if !normal_x11 {
                return None;
            }
        }
        Some(window)
    }

    /// Changes keyboard focus without changing placement or stacking. Only a
    /// mapped, placed role accepting keyboard input is eligible. X11 delivery
    /// waits for its asynchronous XWM handshake. A stale or ineligible target
    /// leaves the current focus unchanged. Accepted focus selects the owner's output;
    /// clearing focus preserves that output. Returns whether focus or output changed.
    /// Held keys remain on the seat and are included in the new client's enter state.
    /// A parent resolves to its eligible modal descendant.
    pub fn set_keyboard_focus(&mut self, target: Option<&WindowId>) -> bool {
        self.state.set_keyboard_focus(target)
    }

    /// Focus and raise an eligible managed window through the core's shared
    /// activation operation. Rejected focus never changes stacking.
    pub fn activate_window(&mut self, target: &WindowId) -> bool {
        self.state.activate_window(target)
    }

    /// Focus an eligible managed window on the active space without raising or
    /// switching spaces (used for hover / focus-follows-mouse).
    pub fn focus_window_without_raising(&mut self, target: &WindowId) -> bool {
        self.state.focus_window_without_raising(target)
    }

    /// Feeds an XKB keycode (evdev + 8) from the owner input backend. XKB state
    /// is updated even without focus. A pending X11 handoff temporarily queues
    /// transitions in order until its target is ready. Clients implement repeat
    /// from repeat_info; backend repeat is not injected.
    pub fn keyboard_key(&mut self, key: Keycode, state: KeyState, time: InputTime) {
        self.state.keyboard_key(key, state, time);
    }

    /// Routes nested host key transitions on the owner event loop. The owner
    /// handles seat activation and closure through the input lifecycle API.
    pub fn handle_keyboard_event(&mut self, event: &WinitEvent) {
        if let WinitEvent::Input(InputEvent::Keyboard { event }) = event {
            self.keyboard_key(event.key_code(), event.state(), event.time());
        }
    }
}

impl State {
    pub(super) fn keyboard_eligible(&self, window: &Window) -> bool {
        !window.is_minimized() && self.keyboard_focusable(window)
    }

    pub(super) fn keyboard_focusable(&self, window: &Window) -> bool {
        self.window_in_active_space(window)
            && (self.outputs.is_empty() || self.window_output(window).is_some())
            && window.mapped
            && window.location.is_some()
            && window.surface().is_alive()
            && window
                .native()
                .is_none_or(|native| native.xdg_toplevel().is_alive())
            && window.x11().is_none_or(|window| {
                window.alive() && window.input_model() != smithay::xwayland::xwm::WmInputModel::None
            })
    }

    pub(super) fn activate_window(&mut self, target: &WindowId) -> bool {
        if self.session_lock.active()
            || self.exclusive_layer().is_some()
            || self.input_activity != InputActivity::Enabled
        {
            return false;
        }
        if let Some(scratchpad) = self
            .window(target)
            .filter(|window| window.mapped && window.location.is_some())
            .and_then(|window| self.window_scratchpad_name(window).map(str::to_owned))
            && self.active_scratchpad.as_deref() != Some(scratchpad.as_str())
        {
            self.show_scratchpad_named(&scratchpad);
        }
        if let Some(window) = self
            .window(target)
            .filter(|window| window.mapped && window.location.is_some())
        {
            let target_space = window.space;
            if target_space != self.spaces.active() {
                if self.spaces.is_agent(target_space) {
                    return false;
                }
                if !self.switch_space(target_space) {
                    return false;
                }
            }
        }
        if self.window(target).is_some_and(|window| {
            window.mapped && window.location.is_some() && window.is_minimized()
        }) {
            return self.batch_managed_toplevel_updates(|state| {
                state.set_window_minimized(target, false);
                state.activate_visible_window(target)
            });
        }
        self.activate_visible_window(target)
    }

    pub(super) fn focus_window_without_raising(&mut self, target: &WindowId) -> bool {
        if self.session_lock.active()
            || self.exclusive_layer().is_some()
            || self.input_activity != InputActivity::Enabled
        {
            return false;
        }
        let Some(target) = self.keyboard_target(target) else {
            return false;
        };
        self.focus_keyboard_target(Some(target))
    }

    fn activate_visible_window(&mut self, target: &WindowId) -> bool {
        let Some(target) = self.keyboard_target(target) else {
            return false;
        };
        let changed = self.focus_keyboard_target(Some(target.clone()));
        if self.focused_window() != Some(&target) {
            return false;
        }
        self.raise_window(&target) || changed
    }

    pub(super) fn set_keyboard_focus(&mut self, target: Option<&WindowId>) -> bool {
        if self.session_lock.active() || self.exclusive_layer().is_some() {
            return false;
        }
        let target = if let Some(id) = target {
            if self.input_activity != InputActivity::Enabled {
                return false;
            }
            let Some(target) = self.keyboard_target(id) else {
                return false;
            };
            Some(target)
        } else {
            None
        };
        self.focus_keyboard_target(target)
    }

    pub(super) fn focus_keyboard_target(&mut self, target: Option<WindowId>) -> bool {
        let previous = self.keyboard_focus.clone();
        self.layers.restore = None;
        if self.popup_grab.is_some() && self.focused_window() != target.as_ref() {
            self.dismiss_popup_grab();
            self.refresh_pointer(InputTime::now());
        }
        if self.focus_grab_active()
            && target
                .as_ref()
                .is_none_or(|id| !self.focus_grab_contains_owner(&SceneOwner::Window(id.clone())))
        {
            self.clear_focus_grab(false);
            self.refresh_pointer(InputTime::now());
        }
        let changed = self.apply_scene_focus(target.map(SceneOwner::Window));
        self.refresh_keyboard_interaction();
        // A released Top layer may now be below fullscreen. Re-hit only after
        // the complete focus operation, outside surface lifecycle cleanup.
        if self.input_method.pointer_dirty || matches!(previous, Some(SceneOwner::Layer(_))) {
            self.refresh_pointer(InputTime::now());
        }
        changed || self.keyboard_focus != previous
    }

    pub(super) fn keyboard_key(&mut self, key: Keycode, state: KeyState, time: InputTime) {
        self.keyboard_input(KeyInput {
            source: KeyboardSource::MAIN,
            key,
            state,
            time,
        });
    }

    pub(super) fn keyboard_input(&mut self, input: KeyInput) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.notify_activity();
        if let Some(pending) = &mut self.x11_keys {
            // An unresponsive X11 client must not retain unbounded backend input.
            if pending.events.len() == 256 {
                self.cancel_keyboard();
                self.xwm_error = Some("X11 keyboard handoff input queue is full".into());
            } else {
                pending.events.push_back(input);
            }
            return;
        }
        self.apply_keyboard_input(input);
    }

    pub(super) fn apply_keyboard_input(&mut self, input: KeyInput) {
        self.apply_key(input, true);
    }

    fn apply_key(&mut self, input: KeyInput, match_shortcut: bool) {
        let KeyInput {
            source,
            key,
            state,
            time,
        } = input;
        self.sync_input_method_grab();
        self.restore_physical_keyboard();
        self.refresh_keyboard_interaction();
        let keyboard = self.keyboard.clone();
        let grabbed = self.input_method_grabbed();
        let serial = SERIAL_COUNTER.next_serial();
        let focus = keyboard.current_focus();
        let native = !self.session_lock.active()
            && focus
                .as_ref()
                .and_then(Resource::client)
                .is_some_and(|client| client.get_data::<super::ClientState>().is_some());
        let exclusive_layer = !self.session_lock.active() && self.exclusive_layer().is_some();
        let current_view = (!self.session_lock.active())
            .then_some(self.agent_spaces.view.as_ref())
            .flatten()
            .filter(|_| self.resolve_agent_view_layout(None, false).is_some())
            .filter(|view| {
                view.host_window.as_ref().is_none_or(|host| {
                    matches!(
                        self.keyboard_focus.as_ref(),
                        Some(super::scene::SceneOwner::Window(id)) if id == host
                    )
                })
            });
        let takeover_space = (!exclusive_layer)
            .then_some(current_view)
            .flatten()
            .filter(|view| view.mode == super::AgentViewMode::Takeover)
            .map(|view| view.space);
        let observe_detach_on_esc = !exclusive_layer
            && current_view.is_some_and(|view| view.mode == super::AgentViewMode::Observe);
        let mut forward_to_agent = false;
        let mut detach_observe = false;
        let filter = |data: &mut Self, modifiers: &ModifiersState, symbol: KeysymHandle<'_>| {
            let modifiers_changed = data.input_method.physical_modifiers != *modifiers;
            let operation = data
                .keyboard_window_interaction()
                .map(|(_, operation)| operation);
            if state == KeyState::Released
                && ((modifiers_changed && operation.is_none())
                    || data.key_filter.press.is_some_and(|press| press.key == key))
            {
                data.key_filter.cancel_press();
            }
            data.input_method.physical_modifiers = *modifiers;
            // Resolve Escape through the physical keymap, including remaps.
            // Smithay filters only genuine key transitions; an Escape already
            // delivered before the operation cannot cancel it as a repeat.
            let is_escape =
                symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_Escape;
            if match_shortcut
                && state == KeyState::Pressed
                && (data.data_device.drag.is_some() || data.interaction.is_some())
                && is_escape
            {
                data.key_filter.cancel_press();
                data.key_filter.intercepted.insert(key);
                data.keyboard_trigger = None;
                return FilterResult::Intercept((true, modifiers_changed));
            }
            let intercepted = match state {
                KeyState::Pressed => {
                    if data.hide_cursor_when_typing
                        && !data.session_lock.active()
                        && !data.pointer_grabbed()
                        && data.interaction.is_none()
                        && !is_modifier_keysym(symbol.modified_sym().raw())
                        && !data.cursor_hidden_by_typing
                    {
                        data.cursor_hidden_by_typing = true;
                        data.output_update = true;
                    }
                    let locked = data.session_lock.active();
                    let inhibited = !locked && data.shortcuts_inhibited(focus.as_ref());
                    let target = (!locked)
                        .then(|| data.keyboard_focus.as_ref().and_then(SceneOwner::window))
                        .flatten();
                    let operation = (!locked).then_some(operation).flatten();
                    let action = if match_shortcut {
                        data.key_filter
                            .callback
                            .as_mut()
                            .map(|filter| {
                                filter(modifiers, symbol, target, inhibited, locked, operation)
                            })
                            .unwrap_or(KeyboardAction::Forward)
                    } else {
                        KeyboardAction::Forward
                    };
                    let preserve =
                        !locked && action == KeyboardAction::ConsumeModifier && operation.is_some();
                    if !preserve {
                        data.key_filter.cancel_press();
                    }
                    let consumed = match action {
                        KeyboardAction::Forward => false,
                        KeyboardAction::Consume | KeyboardAction::ConsumeModifier => true,
                        KeyboardAction::ToggleShortcutInhibition => {
                            !locked
                                && focus
                                    .as_ref()
                                    .is_some_and(|surface| data.toggle_shortcut_inhibition(surface))
                        }
                    };
                    if consumed {
                        if !preserve {
                            data.key_filter.press_generation = data
                                .key_filter
                                .press_generation
                                .checked_add(1)
                                .expect("keyboard press identity exhausted");
                            data.key_filter.press = Some(KeyboardPress {
                                key,
                                generation: data.key_filter.press_generation,
                            });
                        }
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
                return FilterResult::Intercept((false, modifiers_changed));
            }
            if observe_detach_on_esc
                && match_shortcut
                && state == KeyState::Pressed
                && is_escape
            {
                data.key_filter.cancel_press();
                data.key_filter.intercepted.insert(key);
                data.keyboard_trigger = None;
                detach_observe = true;
                return FilterResult::Intercept((false, modifiers_changed));
            }
            if takeover_space.is_some() {
                forward_to_agent = true;
                data.keyboard_trigger = None;
                return FilterResult::Intercept((false, modifiers_changed));
            }
            if state == KeyState::Pressed {
                data.keyboard_trigger =
                    focus
                        .clone()
                        .filter(|_| !grabbed && native)
                        .map(|surface| Trigger {
                            serial,
                            release: None,
                            surface: surface.id(),
                        });
            } else if !grabbed
                && native
                && let Some(trigger) = &mut data.keyboard_trigger
                && focus
                    .as_ref()
                    .is_some_and(|surface| surface.id() == trigger.surface)
            {
                trigger.release = Some(serial);
            }
            if !grabbed
                && native
                && let Some(surface) = &focus
            {
                data.input_serials.record(
                    usize::from(state == KeyState::Released),
                    serial,
                    surface.id(),
                );
            }
            FilterResult::<(bool, bool)>::Forward
        };
        let filtered = keyboard.input_from_source(source, self, key, state, serial, time, filter);
        if detach_observe {
            self.agent_spaces.clear_view();
            self.output_update = true;
            self.refresh_pointer(time);
        }
        if forward_to_agent && let Some(space) = takeover_space {
            self.forward_key_to_agent_space(space, key, state, serial, time);
        }
        if let Some((cancel, modifiers_changed)) = filtered {
            if modifiers_changed {
                // A consumed key still changes seat modifiers. Keep both the
                // focused client and input-method grab current without key edges.
                keyboard.advertise_modifier_state(self);
                let grab = keyboard
                    .with_grab(|_, grab| {
                        grab.downcast_ref::<smithay::wayland::input_method::InputMethodKeyboardGrab>()
                            .cloned()
                    })
                    .flatten();
                if let Some(grab) = grab {
                    grab.send_modifiers(
                        &keyboard.keymap_file(),
                        keyboard.modifier_state().serialized,
                        serial,
                    );
                }
            }
            if cancel {
                self.cancel_window_interaction(time);
                self.cancel_drag();
                self.refresh_pointer(time);
            }
        }
    }

    fn discard_pending_keys(&mut self) {
        if let Some(pending) = self.x11_keys.take() {
            // The Wayland seat has no target during a pending handoff. Retire
            // its events into physical state without sending them to a new client.
            for input in pending.events {
                self.apply_key(input, false);
            }
        }
    }

    pub(super) fn focused_window(&self) -> Option<&WindowId> {
        self.keyboard_focus.as_ref().and_then(SceneOwner::window)
    }

    pub(super) fn change_keyboard_focus(&mut self, target: Option<WindowId>) -> bool {
        self.change_scene_focus(target.map(SceneOwner::Window))
    }

    pub(super) fn change_scene_focus(&mut self, target: Option<SceneOwner>) -> bool {
        let target = match target {
            Some(SceneOwner::Window(id)) => self.keyboard_target(&id).map(SceneOwner::Window),
            other => other,
        };
        self.apply_scene_focus(target)
    }

    fn apply_scene_focus(&mut self, target: Option<SceneOwner>) -> bool {
        if target.is_some() && self.session_lock.active() {
            return false;
        }
        let output = target
            .as_ref()
            .and_then(|owner| self.scene_owner_output(owner))
            .map(|output| output.output.downgrade());
        let output_changed = output.is_some_and(|output| self.outputs.focus(&output));
        if output_changed {
            self.observe_output();
        }
        if self.keyboard_focus == target {
            return output_changed;
        }
        let previous = self.focused_window().cloned();
        let keyboard = self.keyboard.clone();
        if self.x11_keys.is_some() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            self.discard_pending_keys();
        }
        self.keyboard_trigger = None;
        self.prepare_input_focus_change();
        if matches!(target, Some(SceneOwner::Window(_))) {
            self.layers.restore = None;
        }
        let was_x11 = self
            .focused_window()
            .is_some_and(|id| self.windows[&id.surface].x11().is_some());
        if let Some(SceneOwner::Window(old)) = self.keyboard_focus.take() {
            self.set_window_activation(&old, false);
        }
        let x11 = target
            .as_ref()
            .and_then(SceneOwner::window)
            .and_then(|id| self.windows[&id.surface].x11().cloned());
        let surface = target.as_ref().map(|owner| match owner {
            SceneOwner::Window(id) => {
                self.set_window_activation(id, true);
                self.windows[&id.surface].surface().clone()
            }
            SceneOwner::Layer(id) => self.layer(id).unwrap().native.wl_surface().clone(),
        });
        self.keyboard_focus = target.clone();
        let next = self.focused_window().cloned();
        let global_focus_effect = (!self.client_window_decorations
            && self.appearance.focus_width > 0
            && (self.appearance.focus_color[3] > 0.
                || self.appearance.inactive_focus_color[3] > 0.
                || !self.focus_color_rules.is_empty()))
            || self.appearance.inactive_dim > 0.
            || self.shadow.enabled;
        if self.animate_placements() && previous != next {
            let now = std::time::Instant::now();
            let speed = self.animations.speed();
            let active_space = self.spaces.active();
            if let Some(old_id) = &previous
                && let Some(win) = self.windows.get_mut(&old_id.surface)
                && (global_focus_effect || win.titlebar_height > 0)
                && win.mapped
                && !win.is_minimized()
                && win.space == active_space
                && win.visual.has_frame()
            {
                if let Some(focus) = &mut win.visual.focus {
                    focus.retarget(0.0, now, speed);
                } else {
                    win.visual.focus =
                        Some(super::transition::FocusTransition::new(1.0, 0.0, now));
                }
            }
            if let Some(new_id) = &next
                && let Some(win) = self.windows.get_mut(&new_id.surface)
                && (global_focus_effect || win.titlebar_height > 0)
                && win.mapped
                && !win.is_minimized()
                && win.space == active_space
                && win.visual.opening.is_none()
                && win.visual.has_frame()
            {
                if let Some(focus) = &mut win.visual.focus {
                    focus.retarget(1.0, now, speed);
                } else {
                    win.visual.focus =
                        Some(super::transition::FocusTransition::new(0.0, 1.0, now));
                }
            }
        }
        if let Some(window) = target.as_ref().and_then(SceneOwner::window) {
            self.select_tab(window);
        }
        if let Some(x11) = x11 {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            self.selection_focus(&self.seat.clone(), None);
            self.x11_keys = Some(PendingKeys {
                window: target.unwrap().window().unwrap().clone(),
                events: Default::default(),
            });
            let result = self.xwm.as_mut().unwrap().set_keyboard_focus(Some(&x11));
            self.xwm_result(result);
        } else {
            if was_x11 {
                let result = self.xwm.as_mut().unwrap().set_keyboard_focus(None);
                self.xwm_result(result);
            }
            self.selection_focus(&self.seat.clone(), surface.as_ref());
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
        self.sync_input_method_grab();
        self.output_update = true;
        self.refresh_constraints(true);
        if self.keyboard_focus.is_none() {
            self.placement_update = true;
        }
        for id in [previous, self.focused_window().cloned()]
            .into_iter()
            .flatten()
        {
            self.refresh_managed_toplevel(&id.surface);
            self.refresh_window_suspension(&self.windows[&id.surface]);
        }
        true
    }

    pub(super) fn set_window_activation(&mut self, id: &WindowId, active: bool) {
        let window = &self.windows[&id.surface];
        if let Some(x11) = window.x11().filter(|window| window.alive()).cloned() {
            if active && x11.demands_attention() {
                let result = x11.set_demands_attention(false);
                self.xwm_result(result);
            }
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
        self.key_filter.cancel_press();
        self.keyboard_trigger = None;
        let keyboard = self.keyboard.clone();
        if self.x11_keys.is_some() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            self.discard_pending_keys();
        }
        self.restore_physical_keyboard();
        self.release_pad_keys();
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
        self.input_method.physical_modifiers = keyboard.modifier_state();
        self.change_keyboard_focus(None);
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn led_state_changed(
        &mut self,
        seat: &smithay::input::Seat<Self>,
        leds: smithay::input::keyboard::LedState,
    ) {
        if *seat == self.seat && !self.input_method.virtual_state {
            self.physical_leds = leds;
        }
    }

    fn cursor_image(
        &mut self,
        seat: &smithay::input::Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        if *seat == self.seat {
            self.change_cursor(image);
        }
    }

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn allow_input_method(&self, keyboard: &KeyboardHandle<Self>) -> bool {
        !self.session_lock.active() && self.keyboard == *keyboard
    }

    fn focus_changed(&mut self, seat: &smithay::input::Seat<Self>, focused: Option<&WlSurface>) {
        if *seat != self.seat {
            return;
        }
        self.input_method.focus = focused
            .filter(|surface| {
                !self.session_lock.active()
                    && surface
                        .client()
                        .is_some_and(|client| client.get_data::<super::ClientState>().is_some())
            })
            .map(Resource::id);
        self.text_input_v1_focus_changed(focused);
        self.hide_input_popup();
        self.refresh_pads_with_focus(focused);
    }
}

fn is_modifier_keysym(sym: u32) -> bool {
    use smithay::input::keyboard::xkb::keysyms;
    matches!(
        sym,
        keysyms::KEY_Control_L
            | keysyms::KEY_Control_R
            | keysyms::KEY_Shift_L
            | keysyms::KEY_Shift_R
            | keysyms::KEY_Alt_L
            | keysyms::KEY_Alt_R
            | keysyms::KEY_Meta_L
            | keysyms::KEY_Meta_R
            | keysyms::KEY_Super_L
            | keysyms::KEY_Super_R
            | keysyms::KEY_Hyper_L
            | keysyms::KEY_Hyper_R
            | keysyms::KEY_ISO_Level3_Shift
            | keysyms::KEY_Caps_Lock
            | keysyms::KEY_Num_Lock
            | keysyms::KEY_Scroll_Lock
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::{CursorImage, OutputConfiguration, OutputDescription};

    #[test]
    fn hide_cursor_when_typing_ignores_modifiers_hides_on_keys_and_reveals_on_motion() {
        let mut server = WaylandServer::new().unwrap();
        assert!(server.publish_output(
            OutputDescription::nested(),
            OutputConfiguration {
                size: (800, 600).into(),
                refresh_millihertz: 60_000,
                scale: 1.,
                location: (0, 0).into(),
                transform: smithay::utils::Transform::Normal,
            }
        ));
        server.pointer_motion((10., 10.).into(), InputTime::now());
        server.set_hide_cursor_when_typing(true);
        assert_eq!(
            server.cursor_image(),
            &CursorImage::Named(smithay::input::pointer::CursorIcon::Default)
        );
        // Shift alone does not hide the cursor.
        server.keyboard_key(Keycode::new(50), KeyState::Pressed, InputTime::now());
        server.keyboard_key(Keycode::new(50), KeyState::Released, InputTime::now());
        assert_ne!(server.cursor_image(), &CursorImage::Hidden);

        // A regular key hides the cursor.
        server.keyboard_key(Keycode::new(38), KeyState::Pressed, InputTime::now());
        server.keyboard_key(Keycode::new(38), KeyState::Released, InputTime::now());
        assert_eq!(server.cursor_image(), &CursorImage::Hidden);

        // Moving the pointer reveals it again.
        server.pointer_motion((24., 12.).into(), InputTime::now());
        assert_ne!(server.cursor_image(), &CursorImage::Hidden);

        // Disabling the setting while hidden reveals immediately.
        server.keyboard_key(Keycode::new(38), KeyState::Pressed, InputTime::now());
        assert_eq!(server.cursor_image(), &CursorImage::Hidden);
        server.set_hide_cursor_when_typing(false);
        assert_ne!(server.cursor_image(), &CursorImage::Hidden);
    }
}
