use std::fmt;

use smithay::utils::{Logical, Point};

use super::{
    InputActivity, Resource, State, WaylandServer, WindowId, WindowMode, WindowModeAction,
    scene::window_in_branch,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowOperation {
    Focus,
    Close,
    Move(Point<i32, Logical>),
    Resize(Point<i32, Logical>),
    SetMode(WindowModeAction),
    SetMinimized(bool),
    SetAlwaysOnTop(Option<bool>),
    SetSticky(Option<bool>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationOutcome {
    Applied,
    Unchanged,
    /// Admitted; client or focus-handshake work may remain.
    Accepted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationError {
    Locked,
    StaleTarget,
    Inactive,
    NoOutput,
    BlockedTarget,
    Busy,
    Unsupported,
    Failed,
}

impl fmt::Display for OperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Locked => "Session must be unlocked before changing desktop state",
            Self::StaleTarget => "Window no longer has a live mapped lifetime",
            Self::Inactive => "Operation requires an active input seat",
            Self::NoOutput => "Operation requires an available output",
            Self::BlockedTarget => "Window is not eligible for this operation",
            Self::Busy => "An existing interaction owns this operation",
            Self::Unsupported => "Operation is unavailable for this window state or backend",
            Self::Failed => "Window operation could not be completed",
        })
    }
}
impl std::error::Error for OperationError {}

impl WaylandServer {
    pub(super) fn focus_change_busy(&self) -> bool {
        self.window_interacting() || self.pointer_grabbed() || self.touch_grabbed()
    }

    /// Owner operations share admission with keyboard and automation callers.
    /// No operation forces an active user interaction to finish. Standard client
    /// requests retain their own protocol admission and lifecycle behavior.
    pub fn execute_window_operation(
        &mut self,
        id: &WindowId,
        operation: WindowOperation,
    ) -> Result<OperationOutcome, OperationError> {
        use OperationError as Error;
        use OperationOutcome as Outcome;
        use WindowOperation as Operation;

        if self.session_locked() {
            return Err(Error::Locked);
        }
        let window = self
            .window(id)
            .filter(|window| {
                window.mapped
                    && window.surface().is_alive()
                    && window
                        .native()
                        .is_none_or(|native| native.xdg_toplevel().is_alive())
                    && window.x11().is_none_or(|window| window.alive())
            })
            .ok_or(Error::StaleTarget)?;
        if operation == Operation::Close {
            return self
                .close_window(id)
                .then_some(Outcome::Accepted)
                .ok_or(Error::Failed);
        }
        if matches!(operation, Operation::SetMode(_)) && !window.accepts_tab_collection() {
            return Err(Error::Unsupported);
        }
        if matches!(operation, Operation::SetMinimized(_)) && !window.accepts_tab_collection() {
            return Err(Error::Unsupported);
        }
        if matches!(operation, Operation::Focus | Operation::SetMinimized(_))
            && self.state.input_activity != InputActivity::Enabled
        {
            return Err(Error::Inactive);
        }
        let changed = match operation {
            Operation::Close => unreachable!(),
            Operation::SetAlwaysOnTop(enabled) => {
                return self.state.set_always_on_top(id, enabled);
            }
            Operation::SetSticky(enabled) => {
                return self.state.set_window_sticky(id, enabled);
            }
            Operation::Focus => {
                if self.state.exclusive_layer().is_some() || window.location.is_none() {
                    return Err(Error::BlockedTarget);
                }
                let resolved = self.keyboard_focus_target(id);
                if (window.is_minimized() || resolved.as_ref() != self.keyboard_focus())
                    && self.focus_change_busy()
                {
                    return Err(Error::Busy);
                }
                let changed = self.activate_window(id);
                let Some(target) = self.keyboard_focus_target(id) else {
                    return Err(Error::BlockedTarget);
                };
                if self.keyboard_focus() != Some(&target) {
                    return Err(Error::BlockedTarget);
                }
                if self.keyboard_handoff_pending() {
                    return Ok(Outcome::Accepted);
                }
                changed
            }
            Operation::SetMinimized(minimized) => {
                if (minimized && window.is_minimized_independently())
                    || (!minimized && !window.is_minimized())
                {
                    return Ok(Outcome::Unchanged);
                }
                if self.state.windows.values().any(|window| {
                    window_in_branch(&self.state.windows, &window.id, &id.surface)
                        && self.state.window_geometry_busy(&window.id)
                }) {
                    return Err(Error::Busy);
                }
                self.set_window_minimized(id, minimized)
            }
            Operation::Move(position) => {
                if window.mode() != WindowMode::Normal || window.tiled.is_some() {
                    return Err(Error::Unsupported);
                }
                if window.is_minimized() || window.location.is_none() {
                    return Err(Error::BlockedTarget);
                }
                if window.location == Some(position) {
                    return Ok(Outcome::Unchanged);
                }
                if window.is_changing_mode()
                    || window.is_resizing()
                    || self.state.window_geometry_busy(id)
                {
                    return Err(Error::Busy);
                }
                self.place_window(id, position)
            }
            Operation::Resize(delta) => {
                if window.mode() != WindowMode::Normal || window.tiled.is_some() {
                    return Err(Error::Unsupported);
                }
                if window.is_minimized() || window.location.is_none() {
                    return Err(Error::BlockedTarget);
                }
                if delta == (0, 0).into() {
                    return Ok(Outcome::Unchanged);
                }
                if window.is_changing_mode() || self.state.window_geometry_busy(id) {
                    return Err(Error::Busy);
                }
                return Ok(if self.resize_window(id, delta) {
                    Outcome::Accepted
                } else {
                    Outcome::Unchanged
                });
            }
            Operation::SetMode(action) => {
                if self.output_configuration().is_none() {
                    return Err(Error::NoOutput);
                }
                if window.location.is_none() {
                    return Err(Error::BlockedTarget);
                }
                if self.state.window_geometry_busy(id) {
                    return Err(Error::Busy);
                }
                return Ok(if self.change_window_mode(id, action) {
                    Outcome::Accepted
                } else {
                    Outcome::Unchanged
                });
            }
        };
        Ok(if changed {
            Outcome::Applied
        } else {
            Outcome::Unchanged
        })
    }
}

impl State {
    pub(super) fn window_geometry_busy(&self, id: &WindowId) -> bool {
        self.interaction
            .as_ref()
            .is_some_and(|interaction| interaction.window == *id)
            || self
                .window(id)
                .is_some_and(|window| window.resize.is_some())
            || self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| grab.owner().window() == Some(id))
            || (self.pointer.is_grabbed()
                && self
                    .pointer
                    .grab_start_data()
                    .and_then(|start| start.focus)
                    .and_then(|(surface, _)| self.surface_owner(&surface))
                    .is_some_and(|owner| owner.window() == Some(id)))
            || self.touch_window_grabbed(id)
            || self.drag_window_grabbed(id)
            || self.agent_window_geometry_busy(id)
    }
}
