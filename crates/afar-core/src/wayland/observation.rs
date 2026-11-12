use std::collections::HashMap;

use smithay::wayland::compositor::get_parent;

use super::{ObjectId, Resource, State, WaylandServer, WindowId, WlSurface};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowChange {
    Geometry,
    Full,
}

/// Invalidations since the owner's last completed observation boundary.
#[derive(Default)]
pub struct DesktopChanges {
    pub windows: HashMap<WindowId, WindowChange>,
    pub order: bool,
    pub output: bool,
}

impl WaylandServer {
    pub fn enable_desktop_observations(&mut self) {
        assert!(self.state.observations.is_none());
        self.state.observations = Some(DesktopChanges {
            windows: self
                .windows()
                .map(|window| (window.id().clone(), WindowChange::Full))
                .collect(),
            order: true,
            output: true,
        });
    }

    /// Read a coherent batch without cloning it or discarding its allocation.
    /// Only the event-loop owner may drain this single observation stream.
    pub fn observe_desktop<T>(&mut self, observe: impl FnOnce(&Self, &DesktopChanges) -> T) -> T {
        let mut changes = self
            .state
            .observations
            .take()
            .expect("desktop observations enabled");
        let result = observe(self, &changes);
        changes.windows.clear();
        changes.order = false;
        changes.output = false;
        self.state.observations = Some(changes);
        result
    }
}

impl State {
    pub(super) fn observe_window(&mut self, id: &WindowId, change: WindowChange) {
        if let Some(changes) = &mut self.observations {
            changes
                .windows
                .entry(id.clone())
                .and_modify(|old| {
                    if change == WindowChange::Full {
                        *old = change;
                    }
                })
                .or_insert(change);
        }
    }

    pub(super) fn observe_surface(&mut self, surface: &ObjectId, change: WindowChange) {
        if let Some(window) = self.windows.get(surface) {
            let id = window.id.clone();
            self.observe_window(&id, change);
        }
    }

    pub(super) fn observe_committed_geometry(&mut self, surface: &WlSurface) {
        if self.observations.is_none() {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.observe_surface(&root.id(), WindowChange::Geometry);
    }

    pub(super) fn observe_order(&mut self) {
        if let Some(changes) = &mut self.observations {
            changes.order = true;
        }
    }

    pub(super) fn observe_output(&mut self) {
        if let Some(changes) = &mut self.observations {
            changes.output = true;
        }
    }
}
