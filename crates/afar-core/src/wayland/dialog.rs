use smithay::wayland::{
    compositor::with_states,
    shell::xdg::{
        ToplevelSurface, XdgToplevelSurfaceData,
        dialog::{ToplevelDialogHint, XdgDialogHandler},
    },
};

use super::{Resource, State, WaylandServer, Window, WindowId};

impl Window {
    /// A native or X11 modal hint relative to a parent. Unmapped, unplaced or
    /// minimized windows do not redirect focus, even while this hint remains set.
    pub fn is_modal(&self) -> bool {
        self.parent.is_some()
            && if self.native().is_some() {
                with_states(self.surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .dialog_hint
                        == ToplevelDialogHint::Modal
                })
            } else {
                self.x11().is_some_and(smithay::xwayland::X11Surface::is_modal)
            }
    }
}

impl WaylandServer {
    /// Resolve a visible focus target through its mapped modal descendants.
    /// This neither restores minimized windows nor grants input authority.
    pub fn keyboard_focus_target(&self, target: &WindowId) -> Option<WindowId> {
        self.state.keyboard_target(target)
    }

    /// Eligible window targets in front-to-back order, excluding parents whose
    /// activation redirects to a modal child. This does not grant input authority.
    pub fn keyboard_focus_candidates(&self) -> impl DoubleEndedIterator<Item = &Window> {
        let redirects: std::collections::HashSet<_> = self
            .state
            .stacking
            .iter()
            .filter_map(|id| self.state.modal_parent(&self.state.windows[&id.surface]))
            .collect();
        self.stacked_windows().filter(move |window| {
            self.state.keyboard_eligible(window) && !redirects.contains(&window.id)
        })
    }
}

impl State {
    fn modal_parent<'w>(&self, window: &'w Window) -> Option<&'w WindowId> {
        if window.is_modal() && self.keyboard_eligible(window) {
            window.parent.as_ref()
        } else {
            None
        }
    }

    pub(super) fn keyboard_target(&self, target: &WindowId) -> Option<WindowId> {
        if !self
            .window(target)
            .is_some_and(|window| self.keyboard_eligible(window))
        {
            return None;
        }
        let mut target = target.clone();
        while let Some(dialog) = self.stacking.iter().rev().find_map(|id| {
            let window = &self.windows[&id.surface];
            (window.parent.as_ref() == Some(&target) && self.modal_parent(window).is_some())
                .then(|| id.clone())
        }) {
            target = dialog;
        }
        Some(target)
    }

    pub(super) fn switcher_target(&self, target: &WindowId) -> Option<WindowId> {
        if !self
            .window(target)
            .is_some_and(|window| self.keyboard_focusable(window))
        {
            return None;
        }
        let mut target = target.clone();
        while let Some(dialog) = self.stacking.iter().rev().find_map(|id| {
            let window = &self.windows[&id.surface];
            (window.parent.as_ref() == Some(&target)
                && window.is_modal()
                && !window.is_minimized_independently()
                && self.keyboard_focusable(window))
            .then(|| id.clone())
        }) {
            target = dialog;
        }
        Some(target)
    }

    pub(super) fn refresh_dialog_focus(&mut self) {
        let Some(focused) = self.focused_window().cloned() else {
            return;
        };
        if self
            .keyboard_target(&focused)
            .is_some_and(|target| target != focused)
        {
            self.activate_window(&focused);
        }
    }

    pub(super) fn focused_parent(&self, window: &Window) -> Option<WindowId> {
        (self.focused_window() == Some(&window.id))
            .then(|| window.parent.clone())
            .flatten()
    }

    pub(super) fn restore_parent_focus(&mut self, parent: Option<WindowId>) {
        if self.keyboard_focus.is_none()
            && let Some(parent) = parent
        {
            self.activate_window(&parent);
        }
    }
}

impl XdgDialogHandler for State {
    fn dialog_hint_changed(&mut self, toplevel: ToplevelSurface, _: ToplevelDialogHint) {
        if toplevel.alive()
            && self
                .windows
                .get(&toplevel.wl_surface().id())
                .and_then(Window::native)
                .is_some_and(|native| native.xdg_toplevel() == toplevel.xdg_toplevel())
        {
            self.dialog_focus_dirty = true;
        }
    }
}
