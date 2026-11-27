use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardWindowOperation {
    Move,
    Resize,
}

impl super::super::WaylandServer {
    /// The native window owned by the current keyboard operation.
    pub fn keyboard_window_interaction(&self) -> Option<(&WindowId, KeyboardWindowOperation)> {
        self.state.keyboard_window_interaction()
    }

    /// Start an owner-authorized keyboard operation on the focused native
    /// window. Moves restore maximized windows on their first direction input.
    /// Pointer/touch grabs, locks and exclusive shell input
    /// reject admission. Resize uses the same acknowledged configure state as
    /// pointer resizing, with the top-left corner fixed. The logical window
    /// target stays active while client keyboard/text focus is withdrawn until
    /// the operation ends.
    pub fn begin_keyboard_window_interaction(
        &mut self,
        target: &WindowId,
        operation: KeyboardWindowOperation,
    ) -> bool {
        let edge = (operation == KeyboardWindowOperation::Resize)
            .then_some(xdg_toplevel::ResizeEdge::BottomRight);
        self.state
            .begin_keyboard_interaction(target, edge, SERIAL_COUNTER.next_serial())
    }

    /// Begin resizing the focused window through the edges selected by its
    /// interaction policy. Tiled geometry remains owned by the layout.
    pub fn begin_keyboard_window_resize(
        &mut self,
        target: &WindowId,
        edge: xdg_toplevel::ResizeEdge,
    ) -> bool {
        self.state
            .begin_keyboard_interaction(target, Some(edge), SERIAL_COUNTER.next_serial())
    }

    /// Change the captured operation's intent. A resize accumulates from the
    /// last constrained pending size even while a client delays acknowledgements
    /// or buffer commits. Focus loss completes the operation; a stale target
    /// cannot update its replacement.
    pub fn step_keyboard_window_interaction(
        &mut self,
        target: &WindowId,
        delta: Point<i32, Logical>,
    ) -> bool {
        self.state.refresh_keyboard_interaction();
        if delta == (0, 0).into()
            || self
                .state
                .keyboard_window_interaction()
                .is_none_or(|(id, _)| id != target)
        {
            return false;
        }
        if self.state.interaction.as_ref().unwrap().restore.is_some()
            && let Some(changed) = self.state.step_keyboard_restore_move(target, delta)
        {
            return changed;
        }
        if let Some(resize) = &self.state.interaction.as_ref().unwrap().layout_resize {
            let geometry = self.state.window(target).unwrap().tiled_geometry().unwrap();
            let location = resize.step(geometry, delta);
            self.state.interaction_motion(location);
            return true;
        }
        self.state
            .observe_window(target, super::super::WindowChange::Geometry);
        let interaction = self.state.interaction.as_ref().unwrap();
        let window = self.state.window(target).unwrap();
        let titlebar_height = window.titlebar_height;
        let native = window.native().cloned();
        let x11 = window.x11().cloned();
        let position = window.location.unwrap();
        let pending = interaction.edges.map(|edges| {
            let outer_size = if let Some(native) = &native {
                let mut content = native.with_pending_state(|state| {
                    state
                        .size
                        .expect("keyboard resize starts with a size configure")
                });
                content.h = content.h.saturating_add(titlebar_height);
                content
            } else {
                let mut content = x11.as_ref().unwrap().last_configure().size;
                content.h = content.h.saturating_add(titlebar_height);
                content
            };
            (outer_size, edges)
        });
        let location = if let Some((size, edges)) = pending {
            let desired: Size<i32, Logical> = (
                if !edges.horizontal() {
                    size.w
                } else if edges.left() {
                    size.w.saturating_sub(delta.x).max(1)
                } else {
                    size.w.saturating_add(delta.x).max(1)
                },
                if !edges.vertical() {
                    size.h
                } else if edges.top() {
                    size.h.saturating_sub(delta.y).max(1)
                } else {
                    size.h.saturating_add(delta.y).max(1)
                },
            )
                .into();
            let motion: Point<f64, Logical> = (
                f64::from(desired.w) - f64::from(interaction.initial.size.w),
                f64::from(desired.h) - f64::from(interaction.initial.size.h),
            )
                .into();
            (
                if edges.left() { -motion.x } else { motion.x },
                if edges.top() { -motion.y } else { motion.y },
            )
                .into()
        } else {
            let next = (
                position.x.saturating_add(delta.x),
                position.y.saturating_add(delta.y),
            );
            (
                f64::from(next.0) - f64::from(interaction.initial.loc.x),
                f64::from(next.1) - f64::from(interaction.initial.loc.y),
            )
                .into()
        };
        self.state.interaction_motion(location);
        self.state.refresh_pointer(InputTime::now());
        if let Some((size, _)) = pending {
            if let Some(native) = native {
                let next_outer_h = native
                    .with_pending_state(|state| state.size.unwrap())
                    .h
                    .saturating_add(titlebar_height);
                let next_outer_w = native.with_pending_state(|state| state.size.unwrap().w);
                Size::from((next_outer_w, next_outer_h)) != size
            } else {
                let mut next = x11.as_ref().unwrap().last_configure().size;
                next.h = next.h.saturating_add(titlebar_height);
                next != size
            }
        } else {
            self.state.window(target).unwrap().location != Some(position)
        }
    }

    /// Confirm only the operation captured for this identity. Size or mode
    /// changes may still await the client's acknowledged buffer commit.
    pub fn finish_keyboard_window_interaction(&mut self, target: &WindowId) -> bool {
        if self
            .state
            .keyboard_window_interaction()
            .is_none_or(|(id, _)| id != target)
        {
            return false;
        }
        self.state.finish_interaction();
        self.state.refresh_pointer(InputTime::now());
        true
    }
}

impl State {
    pub(super) fn begin_keyboard_interaction(
        &mut self,
        target: &WindowId,
        edge: Option<xdg_toplevel::ResizeEdge>,
        serial: Serial,
    ) -> bool {
        if !self.interaction_allowed(edge)
            || self.focused_window() != Some(target)
            || self.outputs.is_empty()
            || self.pointer_grabbed()
            || self.touch_grabbed()
            || self.pointer_constraints.is_active()
            || self.exclusive_layer().is_some()
        {
            return false;
        }
        let Some(window) = self.window(target).filter(|window| {
            (window.native().is_some() || window.x11().is_some())
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && ((edge.is_some() && window.accepts_normal_operation())
                    || window.accepts_floating_operation()
                    || (edge.is_none()
                        && window.tiled.is_none()
                        && window.accepts_maximized_move()))
        }) else {
            return false;
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        self.start_interaction(
            Interaction {
                input: Input::Keyboard,
                serial,
                window: target.clone(),
                start: (0., 0.).into(),
                initial,
                edges: edge.map(Edges),
                restore: None,
                unsnap: None,
                layout_resize: None,
                last_motion: None,
            },
            None,
        );
        true
    }

    pub(super) fn restore_interaction_keyboard(&mut self, target: &WindowId) {
        if self.focused_window() != Some(target)
            || self.input_activity != InputActivity::Enabled
            || self.session_lock.active()
            || self.outputs.is_empty()
            || !self
                .window(target)
                .is_some_and(|window| self.keyboard_eligible(window))
        {
            return;
        }
        let surface = self.window(target).unwrap().surface().clone();
        self.selection_focus(&self.seat.clone(), Some(&surface));
        self.keyboard
            .clone()
            .set_focus(self, Some(surface), SERIAL_COUNTER.next_serial());
    }

    pub(in super::super) fn keyboard_window_interaction(
        &self,
    ) -> Option<(&WindowId, KeyboardWindowOperation)> {
        let interaction = self.interaction.as_ref()?;
        matches!(interaction.input, Input::Keyboard).then_some((
            &interaction.window,
            if interaction.edges.is_some() {
                KeyboardWindowOperation::Resize
            } else {
                KeyboardWindowOperation::Move
            },
        ))
    }

    pub(in super::super) fn refresh_keyboard_interaction(&mut self) {
        if self
            .keyboard_window_interaction()
            .is_some_and(|(target, _)| {
                !self.interaction_valid()
                    || self.focused_window() != Some(target)
                    || self.outputs.is_empty()
                    || self.input_activity != InputActivity::Enabled
            })
        {
            self.finish_interaction();
        }
    }
}
