use smithay::backend::input::InputTime;

use super::{InputActivity, ObjectId, State, WaylandServer, Window, WindowId};

#[derive(Debug, Default)]
pub(super) struct Visibility {
    requested: bool,
    hidden: bool,
    generation: u64,
}

impl Window {
    /// Minimization of this window or an ancestor currently hides it. Mapping,
    /// placement, mode intent and toplevel-list identity remain intact.
    pub fn is_minimized(&self) -> bool {
        self.visibility.hidden
    }

    /// This window's own minimization, excluding hiding inherited from a parent.
    pub fn is_minimized_independently(&self) -> bool {
        self.visibility.requested
    }

    pub(super) fn visibility_generation(&self) -> u64 {
        self.visibility.generation
    }
}

impl WaylandServer {
    /// Minimize a mapped native window, or restore it and its minimized
    /// ancestors without granting focus. An explicit activation restores and
    /// focuses through the shared core operation. Independently minimized
    /// descendants remain minimized when an ancestor is restored.
    pub fn set_window_minimized(&mut self, id: &WindowId, minimized: bool) -> bool {
        self.state.set_window_minimized(id, minimized)
    }
}

impl State {
    pub(super) fn set_window_minimized(&mut self, id: &WindowId, minimized: bool) -> bool {
        self.observe_window(id, super::WindowChange::Full);
        if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
            log::warn!(target: "afar::window", "Minimize rejected window={id:?} locked={} activity={:?}", self.session_lock.active(), self.input_activity);
            return false;
        }
        let Some(window) = self
            .window(id)
            .filter(|window| window.mapped && window.accepts_tab_collection())
        else {
            return false;
        };
        if minimized {
            if window.visibility.requested {
                return false;
            }
            self.windows
                .get_mut(&id.surface)
                .unwrap()
                .visibility
                .requested = true;
            self.refresh_minimized_branch(&id.surface);
            return true;
        }
        if !window.is_minimized() {
            return false;
        }
        let mut current = Some(id.clone());
        let mut root = id.surface.clone();
        while let Some(id) = current {
            self.observe_window(&id, super::WindowChange::Full);
            let window = self.windows.get_mut(&id.surface).unwrap();
            if window.visibility.requested {
                window.visibility.requested = false;
                root = id.surface.clone();
            }
            current = window.parent.clone();
        }
        self.refresh_minimized_branch(&root);
        true
    }

    pub(super) fn refresh_minimized_branch(&mut self, root: &ObjectId) {
        let changes: Vec<_> = self
            .windows
            .values()
            .filter_map(|window| {
                if !super::scene::window_in_branch(&self.windows, &window.id, root) {
                    return None;
                }
                let mut ancestor = window;
                let hidden = loop {
                    if ancestor.visibility.requested {
                        break true;
                    }
                    let Some(parent) = &ancestor.parent else {
                        break false;
                    };
                    ancestor = &self.windows[&parent.surface];
                };
                (hidden != window.visibility.hidden).then(|| (window.id.clone(), hidden))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        self.dialog_focus_dirty = true;
        let replacement = self
            .windows
            .get(root)
            .and_then(|window| self.tab_focus_replacement(window));
        for (id, hidden) in &changes {
            if *hidden {
                if !self.tab_hidden(&self.windows[&id.surface]) {
                    self.minimize_window_visual(&id.surface);
                }
            } else {
                self.restore_window_visual(&id.surface);
            }
        }
        // Publish eligibility for the whole branch before any focus or grab
        // cleanup can attempt to restore a descendant.
        for (id, hidden) in &changes {
            let visibility = &mut self.windows.get_mut(&id.surface).unwrap().visibility;
            visibility.hidden = *hidden;
            visibility.generation = visibility
                .generation
                .checked_add(1)
                .expect("visibility generation exhausted");
        }
        for (id, hidden) in &changes {
            if *hidden {
                self.windows.get_mut(&id.surface).unwrap().visual = Default::default();
            }
            if *hidden {
                self.windows.get_mut(&id.surface).unwrap().motion = None;
                self.activation.forget_target(id);
                self.supersede_interaction(id);
                self.dismiss_root_popups(&id.surface);
                let space = self.windows[&id.surface].space;
                if self.spaces.is_agent(space) {
                    self.clear_agent_window_interaction_state(space, id);
                }
            }
        }
        if self.has_stacking_priority() {
            self.refresh_stacking_order();
        } else {
            self.sync_x11_stacking();
        }
        if self
            .focused_window()
            .is_some_and(|id| self.windows[&id.surface].is_minimized())
        {
            self.cancel_keyboard();
            self.restore_parent_focus(replacement);
        }
        let agent_minimized_focus: Vec<_> = self
            .agent_spaces
            .runtimes
            .iter()
            .filter_map(|(&space, runtime)| {
                let focused = runtime.focused_window.as_ref()?;
                self.window(focused)
                    .is_some_and(Window::is_minimized)
                    .then(|| (space, focused.clone()))
            })
            .collect();
        for (space, minimized_id) in agent_minimized_focus {
            let fallback = self.agent_focus_fallback(space, &minimized_id);
            self.set_agent_space_focus(space, fallback.as_ref(), false);
        }
        self.sync_focus_grab();
        self.refresh_input_popup();
        self.refresh_pointer(InputTime::now());
        for (id, hidden) in changes {
            self.refresh_window_suspension(&self.windows[&id.surface]);
            if let Some(x11) = self.windows[&id.surface]
                .x11()
                .filter(|window| window.alive())
                .cloned()
            {
                let result = x11.set_hidden(hidden);
                self.xwm_result(result);
            }
            let surface = self.windows[&id.surface].surface().clone();
            self.refresh_output_tree(&surface);
            self.refresh_managed_toplevel(&id.surface);
        }
        self.output_update = true;
        self.placement_update = true;
        self.release_agent_takeover_for_hidden_host();
    }
}
