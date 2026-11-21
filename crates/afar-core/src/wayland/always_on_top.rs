use smithay::{backend::input::InputTime, output::Output};

use super::{
    ObjectId, OperationError, OperationOutcome, State, WaylandServer, Window, WindowChange,
    WindowId, WindowMode, scene::window_in_branch,
};

impl WaylandServer {
    /// The root's requested setting, even when the window is temporarily
    /// hidden or its current mode suppresses the stacking priority.
    pub fn window_always_on_top(&self, id: &WindowId) -> bool {
        !self.state.pinned_windows.is_empty()
            && self.window(id).is_some_and(|window| {
                self.state
                    .pinned_windows
                    .contains(&self.state.window_branch_root(window).id)
            })
    }
}

impl State {
    pub(super) fn window_branch_root<'a>(&'a self, mut window: &'a Window) -> &'a Window {
        while let Some(parent) = &window.parent {
            window = &self.windows[&parent.surface];
        }
        window
    }

    pub(super) fn set_always_on_top(
        &mut self,
        target: &WindowId,
        requested: Option<bool>,
    ) -> Result<OperationOutcome, OperationError> {
        let window = &self.windows[&target.surface];
        let root = self.window_branch_root(window);
        if [window, root]
            .into_iter()
            .any(|window| window.x11().is_some_and(|x11| x11.is_override_redirect()))
        {
            return Err(OperationError::Unsupported);
        }
        let previous = self.pinned_windows.contains(&root.id);
        let enabled = requested.unwrap_or(!previous);
        if enabled == previous {
            return Ok(OperationOutcome::Unchanged);
        }
        if enabled && !floating_normal(root) {
            return Err(OperationError::Unsupported);
        }
        if enabled && root.location.is_none() {
            return Err(OperationError::BlockedTarget);
        }
        let id = root.id.clone();
        if self.stacking.iter().any(|member| {
            window_in_branch(&self.windows, member, &id.surface)
                && (self.window_geometry_busy(member)
                    || self.windows[&member.surface].is_changing_mode())
        }) {
            return Err(OperationError::Busy);
        }
        if enabled {
            self.pinned_windows.insert(id.clone());
        } else {
            self.pinned_windows.remove(&id);
        }
        self.observe_pin_branch(&id.surface);
        self.refresh_stacking_order();
        self.refresh_pointer(InputTime::now());
        Ok(OperationOutcome::Applied)
    }

    pub(super) fn observe_pin_branch(&mut self, root: &ObjectId) {
        if let Some(changes) = &mut self.observations {
            for window in self
                .windows
                .values()
                .filter(|window| window.mapped && window_in_branch(&self.windows, &window.id, root))
            {
                changes
                    .windows
                    .insert(window.id.clone(), WindowChange::Full);
            }
        }
    }

    pub(super) fn inherit_parent_pin(&mut self, id: &WindowId) {
        if self.pinned_windows.is_empty() {
            return;
        }
        if self.windows[&id.surface].parent.is_some() {
            self.pinned_windows.remove(id);
        }
        self.observe_pin_branch(&id.surface);
        self.refresh_stacking_order();
    }

    pub(super) fn refresh_stacking_order(&mut self) {
        self.observe_order();
        self.sync_x11_stacking();
        self.output_update = true;
    }

    pub(super) fn foreground_fullscreen(&self, output: &Output) -> bool {
        let Some(mut window) = self
            .stacking
            .iter()
            .rev()
            .map(|id| &self.windows[&id.surface])
            .find(|window| window.output.as_ref() == Some(output) && !window.is_minimized())
        else {
            return false;
        };
        loop {
            if window.mode() == WindowMode::Fullscreen && window.output.as_ref() == Some(output) {
                return true;
            }
            let Some(parent) = &window.parent else {
                return false;
            };
            window = &self.windows[&parent.surface];
        }
    }

    pub(super) fn pinned_priority(&self, window: &Window) -> bool {
        let root = self.window_branch_root(window);
        self.pinned_windows.contains(&root.id) && floating_normal(root)
    }
}

fn floating_normal(window: &Window) -> bool {
    window.mode() == WindowMode::Normal && window.tiled.is_none()
}
