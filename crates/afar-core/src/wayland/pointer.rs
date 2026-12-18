use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
            InputTime, PointerAxisEvent, PointerButtonEvent,
        },
        renderer::utils::with_renderer_surface_state,
        winit::{WinitEvent, WinitInput},
    },
    input::pointer::{
        AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, CursorImageSurfaceData, MotionEvent,
        RelativeMotionEvent,
    },
    utils::{Logical, Physical, Point, SERIAL_COUNTER, Scale},
    wayland::{
        compositor::{SurfaceAttributes, get_parent, get_role, with_states},
        seat::CURSOR_IMAGE_ROLE,
    },
};

use super::{InputActivity, ObjectId, Resource, State, WaylandServer, WlSurface};

/// Applied cursor geometry. set_cursor replaces the hotspot; committed surface
/// offsets move it in logical space. It is independent of window placement.
#[derive(Debug, Clone, PartialEq)]
pub enum CursorImage {
    Named(CursorIcon),
    Hidden,
    Surface {
        surface: ObjectId,
        hotspot: Point<f64, Logical>,
    },
}

/// Classification of the active pointer cursor for DRM hardware cursor plane selection.
pub(crate) enum HardwareCursorCandidate {
    Hidden,
    Hardware(crate::backend::HardwareCursorBitmap),
    SoftwareFallback,
}

impl WaylandServer {
    /// Publish zwp_relative_pointer_manager_v1 v1 when the backend supplies
    /// accelerated and unaccelerated deltas independently of cursor clipping.
    pub fn enable_relative_pointer(&mut self) {
        assert!(self.state.relative_pointer.is_none());
        self.state.relative_pointer = Some(
            smithay::wayland::relative_pointer::RelativePointerManagerState::new::<State>(
                &self.display.handle(),
            ),
        );
    }

    /// Relative device motion shares the ordinary pointer's seat focus and grabs.
    /// It does not move the cursor or derive motion from clipped coordinates.
    pub fn pointer_relative_motion(&mut self, event: RelativeMotionEvent) {
        if self.state.input_activity != InputActivity::Enabled || !self.state.pointer_present {
            return;
        }
        if !self.session_locked()
            && (!self.state.agent_spaces.takeover_pressed_buttons.is_empty()
                || self
                    .state
                    .agent_takeover_pointer_target(self.state.pointer.current_location(), false)
                    .is_some())
        {
            return;
        }
        if event.delta != (0., 0.).into() || event.delta_unaccel != (0., 0.).into() {
            self.state.notify_activity();
        }
        let pointer = self.state.pointer.clone();
        let focus = pointer.current_focus().zip(pointer.current_focus_origin());
        pointer.relative_motion(&mut self.state, focus, &event);
    }

    /// Update compositor-side input parameters (such as pointer scroll-factor).
    pub fn set_input_configuration(
        &mut self,
        configuration: std::sync::Arc<crate::backend::InputConfiguration>,
    ) {
        self.state.input_configuration = configuration;
    }

    /// Hide the visible cursor on non-modifier key presses until pointer activity resumes.
    pub fn set_hide_cursor_when_typing(&mut self, hide: bool) {
        self.state.hide_cursor_when_typing = hide;
        if !hide && self.state.cursor_hidden_by_typing {
            self.state.cursor_hidden_by_typing = false;
            self.state.output_update = true;
        }
    }

    /// The visible cursor choice. A keyboard window operation temporarily
    /// overrides client requests without discarding their latest state.
    pub fn cursor_image(&self) -> &CursorImage {
        self.state.cursor_image()
    }

    pub fn cursor_position(&self) -> Option<Point<f64, Logical>> {
        self.state
            .pointer_present
            .then(|| self.state.pointer.current_location())
    }

    /// Managed window currently under the ungrabbed pointer focus, updated on
    /// every `sync_pointer` pass without re-running a full scene hit-test.
    pub fn pointer_focus_window(&self) -> Option<&super::WindowId> {
        self.state.pointer_focus_window.as_ref()
    }

    /// Inspects a client-supplied cursor surface (`CursorImage::Surface`) to determine whether
    /// it is off-output (`Hidden`), uploadable to a DRM cursor plane (`Hardware`), or requires
    /// software compositing (`SoftwareFallback`).
    pub(crate) fn hardware_cursor_surface_candidate(
        &mut self,
        configuration: super::OutputConfiguration,
    ) -> HardwareCursorCandidate {
        let Some(position) = self.cursor_position() else {
            return HardwareCursorCandidate::Hidden;
        };
        let CursorImage::Surface { surface, hotspot } = self.cursor_image().clone() else {
            return HardwareCursorCandidate::Hidden;
        };
        let Some(wl_surface) = self.state.surfaces.get(&surface).cloned() else {
            return HardwareCursorCandidate::Hidden;
        };
        let mut surface_count = 0usize;
        smithay::wayland::compositor::with_surface_tree_downward(
            &wl_surface,
            (),
            |_, _, _| smithay::wayland::compositor::TraversalAction::DoChildren(()),
            |_, _, _| surface_count += 1,
            |_, _, _| true,
        );
        if surface_count != 1 {
            return HardwareCursorCandidate::SoftwareFallback;
        }
        let origin_logical = position - hotspot - configuration.location.to_f64();
        let output_phys = smithay::utils::Rectangle::from_size(configuration.oriented_size());
        enum Extracted {
            Hidden,
            Fallback,
            Shm {
                buffer: smithay::backend::renderer::utils::Buffer,
                width: i32,
                height: i32,
                phys_loc: Point<i32, Physical>,
                scale: f64,
            },
        }
        let extracted = with_renderer_surface_state(&wl_surface, |state| {
            let size = state.surface_size()?;
            let phys_loc = origin_logical
                .to_physical(configuration.scale)
                .to_i32_round();
            let phys_size = size
                .to_f64()
                .to_physical(configuration.scale)
                .to_i32_round();
            if !output_phys.overlaps(smithay::utils::Rectangle::new(phys_loc, phys_size)) {
                return Some(Extracted::Hidden);
            }
            if state.buffer_transform() != smithay::utils::Transform::Normal {
                return Some(Extracted::Fallback);
            }
            let buf_scale = state.buffer_scale();
            if buf_scale <= 0 {
                return Some(Extracted::Fallback);
            }
            let buf_size = state.buffer_size()?;
            let expected_logical = smithay::utils::Size::<f64, Logical>::from((
                f64::from(buf_size.w) / f64::from(buf_scale),
                f64::from(buf_size.h) / f64::from(buf_scale),
            ));
            let view = state.view()?;
            if (view.dst.w as f64 - expected_logical.w).abs() > 0.5
                || (view.dst.h as f64 - expected_logical.h).abs() > 0.5
                || view.src.loc.x.abs() > 0.5
                || view.src.loc.y.abs() > 0.5
                || (view.src.size.w - expected_logical.w).abs() > 0.5
                || (view.src.size.h - expected_logical.h).abs() > 0.5
            {
                return Some(Extracted::Fallback);
            }
            let buffer = state.buffer()?;
            let is_supported_shm = smithay::wayland::shm::with_buffer_contents(buffer, |_, _, spec| {
                matches!(
                    spec.format,
                    smithay::reexports::wayland_server::protocol::wl_shm::Format::Argb8888
                        | smithay::reexports::wayland_server::protocol::wl_shm::Format::Xrgb8888
                )
            })
            .unwrap_or(false);
            if !is_supported_shm {
                return Some(Extracted::Fallback);
            }
            Some(Extracted::Shm {
                buffer: buffer.clone(),
                width: buf_size.w,
                height: buf_size.h,
                phys_loc,
                scale: configuration.scale / f64::from(buf_scale),
            })
        })
        .flatten();
        match extracted {
            None | Some(Extracted::Hidden) => HardwareCursorCandidate::Hidden,
            Some(Extracted::Fallback) => HardwareCursorCandidate::SoftwareFallback,
            Some(Extracted::Shm {
                buffer,
                width,
                height,
                phys_loc,
                scale,
            }) => {
                let Some(pixels) = self.state.icons.read_shm_argb8888(&buffer, width, height) else {
                    return HardwareCursorCandidate::SoftwareFallback;
                };
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                surface.hash(&mut hasher);
                width.hash(&mut hasher);
                height.hash(&mut hasher);
                pixels.hash(&mut hasher);
                HardwareCursorCandidate::Hardware(crate::backend::HardwareCursorBitmap {
                    key: hasher.finish(),
                    width: width as u32,
                    height: height as u32,
                    argb: std::sync::Arc::from(pixels),
                    location: phys_loc,
                    scale,
                })
            }
        }
    }

    pub fn pointer_focus(&self) -> Option<ObjectId> {
        self.state
            .pointer
            .current_focus()
            .map(|surface| surface.id())
    }

    /// Whether a grab owns pointer routing, including popup scope. Interaction
    /// policies must not interpret its button events as ordinary focus clicks.
    pub fn pointer_grabbed(&self) -> bool {
        self.state.pointer_grabbed()
    }

    /// Desktop logical motion, independent of keyboard focus and stacking.
    pub fn pointer_motion(&mut self, location: Point<f64, Logical>, time: InputTime) {
        if self.state.input_activity == InputActivity::Enabled {
            if location != self.state.pointer.current_location() {
                self.state.notify_activity();
                self.state.reveal_cursor_from_typing();
            }
            self.state.pointer_present = true;
            self.state.refresh_agent_view_hover(location);
            let takeover_held = !self.state.agent_spaces.takeover_pressed_buttons.is_empty();
            if !self.session_locked()
                && !self.state.screenshot.is_active()
                && !self.state.pointer.is_grabbed()
                && let Some((space, mapped)) = self
                    .state
                    .agent_takeover_pointer_target(location, takeover_held)
            {
                let pointer = self.state.pointer.clone();
                pointer.motion(
                    &mut self.state,
                    None,
                    &smithay::input::pointer::MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                );
                pointer.frame(&mut self.state);
                self.agent_space_pointer_motion(space, mapped, time);
                return;
            }
            self.state.refresh_constraints(false);
            if let Some(location) = self.state.constrain_pointer(location) {
                self.state.sync_pointer(location, time, true);
                if self.state.pending_titlebar_action.is_some() {
                    self.drain_pending_titlebar_action();
                }
                if self.state.switcher.visible_on(None) {
                    self.refresh_switcher_hover();
                }
                if self.state.overview.visible_on(None) {
                    self.refresh_overview_hover();
                }
                if self.state.snap_overlay.visible_on(None) {
                    self.refresh_snap_picker_hover(location);
                }
                if self.has_snap_dividers() {
                    self.refresh_snap_divider_hover(location);
                }
            }
            self.state.refresh_constraints(true);
        }
    }

    /// Programmatically move the logical cursor (for example, `warp-mouse-to-focus`)
    /// without recording physical idle activity or disturbing active pointer grabs.
    pub fn warp_pointer(&mut self, location: Point<f64, Logical>) -> bool {
        if self.state.input_activity != InputActivity::Enabled
            || !self.state.pointer_present
            || self.session_locked()
            || self.state.pointer_interacting()
            || self.state.pointer.is_grabbed()
            || self.state.pointer_drag_active()
            || self.state.screenshot.is_active()
        {
            return false;
        }
        self.state.refresh_constraints(false);
        let Some(location) = self.state.constrain_pointer(location) else {
            self.state.refresh_constraints(true);
            return false;
        };
        let moved = location != self.state.pointer.current_location();
        self.state.sync_pointer(location, InputTime::now(), moved);
        self.state.output_update |= moved;
        self.state.refresh_constraints(true);
        moved
    }

    pub fn pointer_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        if self.state.input_activity != InputActivity::Enabled || !self.state.pointer_present {
            return;
        }
        if !self.session_locked() {
            if state == ButtonState::Released
                && let Some(space) = self.state.agent_spaces.takeover_pressed_buttons.remove(&button)
            {
                self.state.notify_activity();
                self.agent_space_pointer_button(space, button, state, time);
                return;
            }
            if !self.state.screenshot.is_active() && !self.state.pointer.is_grabbed() {
                let location = self.state.pointer.current_location();
                if state == ButtonState::Pressed
                    && button == 0x110
                    && self.handle_agent_view_click(location)
                {
                    self.state.notify_activity();
                    return;
                }
                if state == ButtonState::Pressed
                    && let Some((space, mapped)) =
                        self.state.agent_takeover_pointer_target(location, false)
                {
                    self.state
                        .agent_spaces
                        .takeover_pressed_buttons
                        .insert(button, space);
                    self.state.notify_activity();
                    self.agent_space_pointer_motion(space, mapped, time);
                    self.agent_space_pointer_button(space, button, state, time);
                    return;
                }
            }
        }
        if !self.state.virtual_pointers.button(button, state) {
            return;
        }
        if state == ButtonState::Released && !self.state.pointer.is_button_pressed(button) {
            return;
        }
        self.state.notify_activity();
        self.state.reveal_cursor_from_typing();
        self.state.refresh_pointer(time);
        let screenshot = self.state.screenshot.is_active();
        if state == ButtonState::Pressed
            && !screenshot
            && !self.state.pointer_drag_active()
            && (self.state.popup_grab.is_some() || self.state.focus_grab_active())
            && self.state.pointer.current_focus().is_none()
        {
            self.state.release_pointer_buttons(time);
            self.state.dismiss_popup_grab();
            self.state.clear_focus_grab(true);
            self.state.refresh_pointer(time);
            return;
        }
        if state == ButtonState::Pressed
            && !self.state.pointer.is_grabbed()
            && let Some(surface) = self.state.pointer.current_focus()
        {
            self.state.focus_layer_input(&surface);
        }
        let pointer = self.state.pointer.clone();
        let interactive = self.state.pointer_interacting();
        let grabbed = pointer.is_grabbed();
        log::info!(target: "afar::interaction", "Pointer button={button:#x} state={state:?} focus={:?} grabbed={grabbed} interaction={interactive}", pointer.current_focus().map(|surface| surface.id()));
        let serial = SERIAL_COUNTER.next_serial();
        if !interactive
            && !screenshot
            && !self.state.pointer_drag_active()
            && let Some(surface) = pointer.current_focus()
            && surface
                .client()
                .is_some_and(|client| client.get_data::<super::ClientState>().is_some())
        {
            self.state.input_serials.record(
                2 + usize::from(state == ButtonState::Released),
                serial,
                surface.id(),
            );
            if state == ButtonState::Pressed {
                self.state.pointer_trigger = Some(super::input_activity::Trigger {
                    serial,
                    release: None,
                    surface: surface.id(),
                });
            } else if let Some(trigger) = &mut self.state.pointer_trigger
                && trigger.surface == surface.id()
            {
                trigger.release = Some(serial);
            }
        }
        if interactive
            && state == ButtonState::Released
            && let Some(start) = pointer.grab_start_data()
            && start.button == button
        {
            self.state
                .record_window_move_drop(start.location, pointer.current_location());
        }
        pointer.button(
            &mut self.state,
            &ButtonEvent {
                serial,
                time,
                button,
                state,
            },
        );
        self.state.pointer_frame();
        self.drain_pending_titlebar_action();
        if (interactive && self.state.interaction.is_none())
            || (screenshot && !self.state.screenshot.is_active())
        {
            self.state.release_pointer_buttons(time);
        }
        if !pointer.is_grabbed() {
            self.state.placement_update |= grabbed;
            self.state.refresh_pointer(time);
        }
    }

    pub fn pointer_axis(&mut self, frame: AxisFrame) {
        if self.state.input_activity != InputActivity::Enabled || !self.state.pointer_present {
            return;
        }
        if !self.session_locked()
            && !self.state.screenshot.is_active()
            && !self.state.pointer.is_grabbed()
            && let Some((space, mapped)) = self
                .state
                .agent_takeover_pointer_target(self.state.pointer.current_location(), false)
        {
            self.state.notify_activity();
            self.agent_space_pointer_motion(space, mapped, frame.time);
            self.agent_space_pointer_axis(space, frame);
            return;
        }
        self.state.notify_activity();
        self.state.reveal_cursor_from_typing();
        self.state.refresh_pointer(frame.time);
        if self.switcher_axis(&frame) || self.window_tab_axis(&frame) {
            return;
        }
        let pointer = self.state.pointer.clone();
        pointer.axis(&mut self.state, frame);
        self.state.pointer_frame();
    }

    /// Winit positions are host physical pixels. The nested output's scale and
    /// desktop logical origin convert them to the same space used by rendering.
    /// The owner handles seat activation and closure through the input lifecycle API.
    pub fn handle_pointer_event(
        &mut self,
        event: &WinitEvent,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) {
        match event {
            WinitEvent::Input(InputEvent::PointerMotionAbsolute { event }) => {
                let position = Point::<f64, Physical>::from((event.x(), event.y()))
                    .to_logical(scale)
                    + origin.to_f64();
                self.pointer_motion(position, event.time());
            }
            WinitEvent::Input(InputEvent::PointerButton { event }) => {
                self.pointer_button(event.button_code(), event.state(), event.time())
            }
            WinitEvent::Input(InputEvent::PointerAxis { event }) => {
                let factor = self
                    .state
                    .input_configuration
                    .mouse
                    .scroll_factor
                    .map_or(1.0, crate::backend::ScrollFactor::get);
                self.pointer_axis(axis_frame_scaled::<WinitInput>(event, factor));
            }
            WinitEvent::PointerLeft => self.state.cancel_pointer(InputTime::now()),
            _ => (),
        }
    }
}

pub(super) fn axis_frame<B: InputBackend>(event: &B::PointerAxisEvent) -> AxisFrame {
    axis_frame_scaled::<B>(event, 1.0)
}

pub(super) fn axis_frame_scaled<B: InputBackend>(
    event: &B::PointerAxisEvent,
    factor: f64,
) -> AxisFrame {
    let mut frame = AxisFrame::new(event.time()).source(event.source());
    for axis in [Axis::Horizontal, Axis::Vertical] {
        let v120 = event.amount_v120(axis);
        // Match Smithay's wheel-to-logical conversion: 15 units per notch.
        let amount = event
            .amount(axis)
            .unwrap_or_else(|| v120.unwrap_or(0.0) * 15.0 / 120.0);
        if amount != 0.0 {
            frame = frame
                .value(axis, amount * factor)
                .relative_direction(axis, event.relative_direction(axis));
            if let Some(value) = v120 {
                // Host line deltas may use f32; recover integral v120 values.
                let scaled = (value * factor).round();
                if scaled != 0.0 {
                    frame = frame.v120(axis, scaled as i32);
                }
            }
        }
        if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
            frame = frame.stop(axis);
        }
    }
    frame
}

impl State {
    fn pointer_frame(&mut self) {
        if self.virtual_pointers.current.is_none() {
            self.pointer.clone().frame(self);
        }
    }
    pub(super) fn release_pointer_buttons(&mut self, time: InputTime) {
        self.virtual_pointers.clear_buttons();
        self.pointer
            .clone()
            .release_buttons(self, SERIAL_COUNTER.next_serial(), time);
    }
    pub(super) fn reveal_cursor_from_typing(&mut self) {
        if self.cursor_hidden_by_typing {
            self.cursor_hidden_by_typing = false;
            self.output_update = true;
        }
    }

    pub(super) fn cursor_image(&self) -> &CursorImage {
        self.interaction_cursor()
            .or_else(|| self.screenshot_cursor())
            .unwrap_or({
                if self.cursor_hidden_by_typing && !self.session_lock.active() {
                    &CursorImage::Hidden
                } else {
                    &self.cursor
                }
            })
    }

    pub(super) fn pointer_grabbed(&self) -> bool {
        self.pointer.is_grabbed() || self.popup_grab.is_some() || self.focus_grab_active()
    }

    pub(super) fn surface_origin(&self, surface: &WlSurface) -> Option<Point<f64, Logical>> {
        self.surface_transform(surface)
            .map(|transform| transform.origin)
    }

    fn surface_is_live_in_scene(&self, surface: &WlSurface) -> bool {
        if let Some(win) = self.windows.get(&surface.id())
            && win.mapped
            && !win.is_minimized()
            && win.location.is_some()
            && win.cached_fast_hit_rect.is_some()
            && (self.outputs.is_empty() || self.window_output(win).is_some())
        {
            return true;
        }
        self.surface_origin(surface).is_some()
    }

    pub(super) fn surface_transform(
        &self,
        surface: &WlSurface,
    ) -> Option<super::scene::SurfaceTransform> {
        let mut current = surface.clone();
        let mut offset = Point::<f64, Logical>::from((0.0, 0.0));
        loop {
            if !self.surfaces.contains_key(&current.id()) {
                return None;
            }
            offset += with_renderer_surface_state(&current, |state| {
                state.view().map(|view| view.offset.to_f64())
            })??;
            if let Some(parent) = get_parent(&current) {
                current = parent;
            } else {
                let window = self.windows.get(&current.id()).filter(|window| {
                    window.mapped && !window.is_minimized() && window.location.is_some()
                });
                if !self.outputs.is_empty()
                    && window.is_some_and(|window| self.window_output(window).is_none())
                {
                    return None;
                }
                let scale = window.map_or(1.0.into(), |window| window.content_scale());
                return window
                    .map(|window| window.surface_origin())
                    .or_else(|| self.lock_surface_origin(&current))
                    .or_else(|| self.layer_origin(&current.id()))
                    .or_else(|| self.popup_root_origin(&current.id()))
                    .or_else(|| self.input_popup_origin(&current.id()))
                    .or_else(|| self.x11_override_redirect_origin(&current.id()))
                    .map(|origin| super::scene::SurfaceTransform {
                        origin: origin + offset.upscale(scale),
                        scale,
                    });
            }
        }
    }

    pub(super) fn refresh_pointer(&mut self, time: InputTime) {
        self.refresh_keyboard_interaction();
        self.refresh_touch();
        self.refresh_tablets();
        self.input_method.pointer_dirty = false;
        self.refresh_constraints(false);
        if self.pointer_present {
            let previous = self.pointer.current_location();
            let location = if !self.pointer.is_grabbed() {
                self.pointer_bounds_dirty
                    .take()
                    .map_or(previous, |identity| {
                        if self
                            .outputs
                            .iter()
                            .any(|output| output.configuration.bounds().contains(previous))
                        {
                            previous
                        } else {
                            self.outputs
                                .get(&identity)
                                .map(|output| output.configuration.clamp_input(previous))
                                .or_else(|| self.outputs.clamp_input(previous))
                                .unwrap_or(previous)
                        }
                    })
            } else {
                previous
            };
            self.sync_pointer(location, time, location != previous);
        }
        self.refresh_constraints(true);
    }

    pub(super) fn sync_pointer(
        &mut self,
        location: Point<f64, Logical>,
        time: InputTime,
        moved: bool,
    ) {
        if moved {
            self.schedule_cursor_captures();
        }
        self.refresh_drag();
        if self.pointer_drag_active() {
            self.pointer_focus_window = None;
            self.set_hovered_tab_strip(None);
            self.set_hovered_titlebar(None);
            self.drag_motion(location, time, moved);
            return;
        }
        let pointer = self.pointer.clone();
        if !self.interaction_valid() {
            self.release_pointer_buttons(time);
        }
        let mut old = pointer.current_focus();
        if old
            .as_ref()
            .is_some_and(|surface| !self.surface_is_live_in_scene(surface))
        {
            self.pointer_trigger = None;
            self.cancel_gesture(time);
            self.release_pointer_buttons(time);
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(self);
            old = None;
        }
        let prev_titlebar = self.hovered_titlebar.clone();
        let mut hit_window = None;
        let focus = if pointer.is_grabbed() {
            self.set_hovered_tab_strip(None);
            if self.titlebar_press.is_none() {
                self.set_hovered_titlebar(None);
            }
            old.clone().map(|surface| {
                let origin = self
                    .surface_transform(&surface)
                    .unwrap()
                    .input_origin(location);
                (surface, origin)
            })
        } else {
            self.pointer_hit(location).map(|hit| {
                hit_window = hit.window.clone();
                let origin = hit.transform().input_origin(location);
                (hit.surface, origin)
            })
        }
        .filter(|(surface, _)| self.popup_pointer_allowed(&surface.id()));
        self.pointer_focus_window = if focus.is_some() { hit_window } else { None };
        let same = old.as_ref() == focus.as_ref().map(|(surface, _)| surface);
        if !same {
            self.pointer_trigger = None;
            self.cancel_gesture(time);
            self.set_cursor_image(CursorImage::Named(CursorIcon::Default));
        }
        if !pointer.is_grabbed() && (self.hovered_titlebar != prev_titlebar || (!same && self.hovered_titlebar.is_some())) {
            let icon = self
                .hovered_titlebar
                .as_ref()
                .map_or(CursorIcon::Default, |(_, part)| part.cursor_icon());
            self.set_cursor_image(CursorImage::Named(icon));
        }
        if moved
            || !same
            || pointer.current_focus_origin() != focus.as_ref().map(|(_, origin)| *origin)
        {
            pointer.motion(
                self,
                focus,
                &MotionEvent {
                    location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            self.pointer_frame();
        }
        if moved && matches!(self.cursor_image(), CursorImage::Surface { .. }) {
            self.output_update = true;
            self.cursor_output_dirty = true;
        }
        self.refresh_cursor_output();
    }

    pub(super) fn cancel_pointer(&mut self, time: InputTime) {
        self.schedule_cursor_captures();
        self.move_drop = None;
        self.pointer_trigger = None;
        self.cancel_gesture(time);
        if self.pointer_drag_active() {
            self.cancel_drag();
        }
        let pointer = self.pointer.clone();
        self.pointer_present = false;
        self.set_hovered_tab_strip(None);
        self.set_hovered_titlebar(None);
        self.titlebar_press = None;
        self.pending_titlebar_action = None;
        self.release_pointer_buttons(time);
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location: pointer.current_location(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
        self.set_cursor_image(CursorImage::Named(CursorIcon::Default));
    }

    pub(super) fn set_cursor_image(&mut self, image: CursorImage) {
        if self.cursor != image {
            if let CursorImage::Surface { surface, .. } = &self.cursor
                && !matches!(&image, CursorImage::Surface { surface: next, .. } if next == surface)
            {
                let surface = surface.clone();
                self.clear_output_tree(&surface);
            }
            self.cursor = image;
            self.cursor_output_dirty = true;
            self.output_update |=
                self.interaction_cursor().is_none() && self.screenshot_cursor().is_none();
        }
    }

    pub(super) fn change_cursor(&mut self, image: CursorImageStatus) {
        let image = cursor_image(image);
        self.set_cursor_image(image);
    }

    pub(super) fn cursor_commit(&mut self, surface: &WlSurface) {
        if get_role(surface) == Some(CURSOR_IMAGE_ROLE) {
            let delta = with_states(surface, |states| {
                states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
            });
            if let Some(delta) = delta {
                self.tablets.offset_cursor(&surface.id(), delta);
            }
            if let (
                Some(delta),
                CursorImage::Surface {
                    surface: id,
                    hotspot,
                },
            ) = (delta, &mut self.cursor)
                && *id == surface.id()
            {
                *hotspot -= delta.to_f64();
            }
        }
    }

    pub(super) fn retire_cursor(&mut self, surface: &ObjectId) {
        if matches!(&self.cursor, CursorImage::Surface { surface: id, .. } if id == surface) {
            self.set_cursor_image(CursorImage::Named(CursorIcon::Default));
        }
    }
}

pub(super) fn cursor_image(image: CursorImageStatus) -> CursorImage {
    match image {
        CursorImageStatus::Hidden => CursorImage::Hidden,
        CursorImageStatus::Named(icon) => CursorImage::Named(icon),
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(&surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .hotspot
                    .to_f64()
            });
            CursorImage::Surface {
                surface: surface.id(),
                hotspot,
            }
        }
    }
}
