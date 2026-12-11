use afar_protocols::afar_always_on_top::server::{
    afar_always_on_top_manager_v1::{self as manager, AfarAlwaysOnTopManagerV1},
    afar_always_on_top_v1::{self as pin, AfarAlwaysOnTopV1},
};
use smithay::{
    backend::input::InputTime,
    output::Output,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    },
};

use super::{
    ObjectId, OperationError, OperationOutcome, State, WaylandServer, Window, WindowChange,
    WindowId, WindowMode, scene::window_in_branch, window::WindowRole,
};

#[derive(Debug)]
pub(super) struct AlwaysOnTopControl {
    resource: AfarAlwaysOnTopV1,
    last_sent: Option<pin::State>,
}

pub(super) fn register(display: &DisplayHandle) {
    display.create_global::<State, AfarAlwaysOnTopManagerV1, _>(1, ());
}

fn state_for_pinned(pinned: bool) -> pin::State {
    if pinned {
        pin::State::AlwaysOnTop
    } else {
        pin::State::Normal
    }
}

impl WaylandServer {
    /// Controls whether normal floating windows stack above tiled windows
    /// (below explicitly pinned always-on-top windows).
    pub fn set_floating_above_tiled(&mut self, enabled: bool) {
        if self.state.floating_above_tiled == enabled {
            return;
        }
        self.state.floating_above_tiled = enabled;
        self.state.refresh_stacking_order();
        self.state.refresh_pointer(InputTime::now());
    }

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

    pub(super) fn window_is_pinned(&self, surface: &ObjectId) -> bool {
        !self.pinned_windows.is_empty()
            && self
                .windows
                .get(surface)
                .is_some_and(|window| self.pinned_windows.contains(&self.window_branch_root(window).id))
    }

    pub(super) fn sync_always_on_top_window(&mut self, surface: &ObjectId, force_wayland: bool) {
        let pinned = self.window_is_pinned(surface);
        let next = state_for_pinned(pinned);
        let x11 = if let Some(window) = self.windows.get_mut(surface) {
            if let Some(control) = window.always_on_top_control.as_mut()
                && (force_wayland || control.last_sent != Some(next))
            {
                control.last_sent = Some(next);
                control.resource.state(next);
            }
            window.x11().cloned()
        } else {
            return;
        };
        if let Some(x11) = x11
            && x11.is_above() != pinned
        {
            let result = x11.set_above(pinned);
            self.xwm_result(result);
        }
    }

    pub(super) fn sync_always_on_top_branch(&mut self, root_surface: &ObjectId) {
        let surfaces: Vec<_> = self
            .windows
            .values()
            .filter(|window| window_in_branch(&self.windows, &window.id, root_surface))
            .map(|window| window.id.surface.clone())
            .collect();
        for surface in surfaces {
            self.sync_always_on_top_window(&surface, false);
        }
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
        self.sync_always_on_top_branch(&id.surface);
        self.refresh_stacking_order();
        self.refresh_pointer(InputTime::now());
        Ok(OperationOutcome::Applied)
    }

    pub(super) fn apply_pending_always_on_top(&mut self, id: &WindowId) {
        let Some(window) = self.windows.get_mut(&id.surface) else {
            return;
        };
        if window.id != *id || !window.pending_always_on_top {
            return;
        }
        window.pending_always_on_top = false;

        let window = &self.windows[&id.surface];
        let root = self.window_branch_root(window);
        let override_redirect = [window, root]
            .into_iter()
            .any(|window| window.x11().is_some_and(|x11| x11.is_override_redirect()));
        let mut synced = false;
        if !override_redirect && floating_normal(root) && root.location.is_some() {
            let root_id = root.id.clone();
            if self.pinned_windows.insert(root_id.clone()) {
                self.observe_pin_branch(&root_id.surface);
                self.sync_always_on_top_branch(&root_id.surface);
                self.refresh_stacking_order();
                self.refresh_pointer(InputTime::now());
                synced = true;
            }
        }
        // Reply with the authoritative outcome when no change was broadcast above.
        if !synced {
            self.sync_always_on_top_window(&id.surface, true);
        }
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
        let mut changed = false;
        if self.windows[&id.surface].parent.is_some() {
            changed = self.pinned_windows.remove(id);
        }
        self.sync_always_on_top_branch(&id.surface);
        if changed || !self.pinned_windows.is_empty() {
            self.observe_pin_branch(&id.surface);
        }
        if changed || self.has_stacking_priority() {
            self.refresh_stacking_order();
        }
    }

    pub(super) fn refresh_stacking_order(&mut self) {
        self.observe_order();
        self.sync_x11_stacking();
        self.refresh_dmabuf_scanout_feedback();
        self.output_update = true;
    }

    pub(super) fn foreground_fullscreen(&self, output: &Output) -> bool {
        let Some(mut window) = self
            .stacking
            .iter()
            .rev()
            .map(|id| &self.windows[&id.surface])
            .find(|window| {
                window.output.as_ref() == Some(output)
                    && !window.is_minimized()
                    && self.window_space_visible(window, Some(&output.downgrade()))
            })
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
        (self.pinned_windows.contains(&root.id) || self.window_in_active_scratchpad(root))
            && floating_normal(root)
    }

    pub(super) fn floating_priority(&self, window: &Window) -> bool {
        floating_normal(self.window_branch_root(window))
    }

    pub(super) fn has_stacking_priority(&self) -> bool {
        self.floating_above_tiled
            || !self.pinned_windows.is_empty()
            || self.active_scratchpad.is_some()
    }
}

fn floating_normal(window: &Window) -> bool {
    window.mode() == WindowMode::Normal && window.tiled.is_none()
}

impl GlobalDispatch<AfarAlwaysOnTopManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<AfarAlwaysOnTopManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<AfarAlwaysOnTopManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &AfarAlwaysOnTopManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::GetAlwaysOnTop { id, toplevel } = request else {
            return;
        };
        let role = WindowRole::Native(toplevel.id());
        let window_id = state
            .windows
            .values()
            .find(|window| window.id.role == role)
            .map(|window| window.id.clone());
        let control = init.init(id, window_id.clone());
        let Some(window_id) = window_id else {
            manager.post_error(manager::Error::InvalidToplevel, "Toplevel is not live");
            return;
        };
        if state.windows[&window_id.surface]
            .always_on_top_control
            .is_some()
        {
            manager.post_error(
                manager::Error::AlreadyExists,
                "Toplevel already has an always-on-top controller",
            );
            return;
        }
        let initial = state_for_pinned(state.window_is_pinned(&window_id.surface));
        control.state(initial);
        state
            .windows
            .get_mut(&window_id.surface)
            .unwrap()
            .always_on_top_control = Some(Box::new(AlwaysOnTopControl {
            resource: control,
            last_sent: Some(initial),
        }));
    }
}

impl Dispatch<AfarAlwaysOnTopV1, Option<WindowId>> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &AfarAlwaysOnTopV1,
        request: pin::Request,
        data: &Option<WindowId>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(id) = data else {
            return;
        };
        let Some(window) = state
            .windows
            .get(&id.surface)
            .filter(|window| window.id == *id)
            .filter(|window| {
                window
                    .always_on_top_control
                    .as_ref()
                    .is_some_and(|control| control.resource == *resource)
            })
        else {
            return;
        };
        let unplaced = window.location.is_none();
        match request {
            pin::Request::SetAlwaysOnTop => {
                if unplaced {
                    state.windows.get_mut(&id.surface).unwrap().pending_always_on_top = true;
                } else {
                    state.windows.get_mut(&id.surface).unwrap().pending_always_on_top = false;
                    let outcome = state.set_always_on_top(id, Some(true));
                    if !matches!(outcome, Ok(OperationOutcome::Applied)) {
                        state.sync_always_on_top_window(&id.surface, true);
                    }
                }
            }
            pin::Request::UnsetAlwaysOnTop => {
                state.windows.get_mut(&id.surface).unwrap().pending_always_on_top = false;
                if unplaced {
                    state.sync_always_on_top_window(&id.surface, true);
                } else {
                    let outcome = state.set_always_on_top(id, Some(false));
                    if !matches!(outcome, Ok(OperationOutcome::Applied)) {
                        state.sync_always_on_top_window(&id.surface, true);
                    }
                }
            }
            pin::Request::Destroy | _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &AfarAlwaysOnTopV1, data: &Option<WindowId>) {
        let Some(id) = data else {
            return;
        };
        if let Some(window) = state.windows.get_mut(&id.surface)
            && window.id == *id
            && window
                .always_on_top_control
                .as_ref()
                .is_some_and(|control| control.resource == *resource)
        {
            window.always_on_top_control = None;
        }
    }
}
