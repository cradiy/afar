use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardWindowOperation {
    Move,
    Resize,
}

impl super::super::WaylandServer {
    /// The native floating window owned by the current keyboard operation.
    pub fn keyboard_window_interaction(&self) -> Option<(&WindowId, KeyboardWindowOperation)> {
        self.state.keyboard_window_interaction()
    }

    /// Start an owner-authorized keyboard operation on the focused native
    /// window. Moves restore maximized windows on their first direction input.
    /// Pointer/touch grabs, locks and exclusive shell input
    /// reject admission. Resize uses the same acknowledged configure state as
    /// pointer resizing, with the top-left corner fixed.
    pub fn begin_keyboard_window_interaction(
        &mut self,
        target: &WindowId,
        operation: KeyboardWindowOperation,
    ) -> bool {
        let edge = (operation == KeyboardWindowOperation::Resize)
            .then_some(xdg_toplevel::ResizeEdge::BottomRight);
        if !self.state.interaction_allowed(edge)
            || self.state.focused_window() != Some(target)
            || self.state.output.is_none()
            || self.state.pointer_grabbed()
            || self.state.touch_grabbed()
            || self.state.pointer_constraints.is_active()
            || self.state.exclusive_layer().is_some()
        {
            return false;
        }
        let Some(window) = self.state.window(target).filter(|window| {
            window.native().is_some()
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && (window.accepts_floating_operation()
                    || (operation == KeyboardWindowOperation::Move
                        && window.accepts_maximized_move()))
        }) else {
            return false;
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        self.state.start_interaction(
            Interaction {
                input: Input::Keyboard,
                window: target.clone(),
                start: (0., 0.).into(),
                initial,
                edges: edge.map(Edges),
                restore: None,
            },
            None,
            SERIAL_COUNTER.next_serial(),
        );
        true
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
        let interaction = self.state.interaction.as_ref().unwrap();
        let window = self.state.window(target).unwrap();
        let native = window.native().unwrap().clone();
        let position = window.location.unwrap();
        let pending = interaction.edges.map(|_| {
            native.with_pending_state(|state| {
                state
                    .size
                    .expect("keyboard resize starts with a size configure")
            })
        });
        let location = if let Some(size) = pending {
            let desired: Size<i32, Logical> = (
                size.w.saturating_add(delta.x).max(1),
                size.h.saturating_add(delta.y).max(1),
            )
                .into();
            (
                f64::from(desired.w) - f64::from(interaction.initial.size.w),
                f64::from(desired.h) - f64::from(interaction.initial.size.h),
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
        if let Some(size) = pending {
            native.with_pending_state(|state| state.size.unwrap() != size)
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
                    || self.output.is_none()
                    || self.input_activity != InputActivity::Enabled
            })
        {
            self.finish_interaction();
        }
    }

    pub(in super::super) fn cancel_keyboard_window_interaction(&mut self, time: InputTime) {
        if self.keyboard_window_interaction().is_some() {
            self.cancel_window_interaction(time);
        }
    }
}
