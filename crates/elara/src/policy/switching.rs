use std::collections::HashSet;

use elara_core::wayland::{WaylandServer, WindowId};

use crate::commands::{self, Command, Shortcuts};

#[derive(Default)]
pub(super) struct Switching {
    recent: Vec<WindowId>,
    active: Option<Session>,
    restore: HashSet<WindowId>,
}

struct Session {
    origin: Option<WindowId>,
    selected: Option<WindowId>,
    targets: Vec<WindowId>,
    index: Option<usize>,
    restored: HashSet<WindowId>,
}

fn available(server: &WaylandServer, id: &WindowId) -> bool {
    server
        .window(id)
        .is_some_and(|window| window.is_mapped() && window.location().is_some())
}

pub(super) fn in_branch(
    server: &WaylandServer,
    focus: Option<&WindowId>,
    ancestor: &WindowId,
) -> bool {
    let mut current = focus;
    while let Some(id) = current {
        if id == ancestor {
            return true;
        }
        current = server.window(id).and_then(|window| window.parent());
    }
    false
}

impl Switching {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn prune(&mut self, server: &WaylandServer) {
        self.recent.retain(|id| available(server, id));
    }

    fn record(&mut self, server: &WaylandServer) {
        if let Some(focused) = server.keyboard_focus()
            && self.recent.first() != Some(focused)
        {
            self.recent.retain(|id| id != focused);
            self.recent.insert(0, focused.clone());
        }
    }

    fn finish(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        if let Some(session) = self.active.take() {
            for id in session.restored {
                if !in_branch(server, server.keyboard_focus(), &id) {
                    self.restore.insert(id);
                }
            }
        }
        shortcuts.set_switching(false);
        self.record(server);
        self.restore_minimization(server)
    }

    fn restore_minimization(&mut self, server: &mut WaylandServer) -> bool {
        if server.session_locked() {
            return false;
        }
        let mut changed = false;
        // A paused seat can reject restoration. Keep only these bounded,
        // concrete window identities until the next owner lifecycle callback.
        self.restore.retain(|id| {
            if !available(server, id) || server.window(id).unwrap().is_minimized_independently() {
                return false;
            }
            let applied = commands::execute(server, Command::SetMinimized(id.clone(), true));
            changed |= applied;
            !applied
        });
        changed
    }

    pub fn refresh(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        if self.active.as_ref().is_some_and(|session| {
            (!shortcuts.has_pending() && !shortcuts.switch_held(server))
                || server.session_locked()
                || server.window_interacting()
                || server.output_work_area().is_none()
                || server.keyboard_focus() != session.selected.as_ref()
        }) {
            return self.finish(server, shortcuts);
        }
        if self.active.is_none() {
            self.record(server);
        }
        self.restore_minimization(server)
    }

    pub fn cancel(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let Some(session) = &self.active else {
            return false;
        };
        let changed = if let Some(origin) = &session.origin {
            commands::execute(server, Command::Focus(origin.clone()))
        } else {
            commands::execute(server, Command::ClearFocus)
        };
        self.finish(server, shortcuts) || changed
    }

    pub fn step(
        &mut self,
        server: &mut WaylandServer,
        origin: Option<WindowId>,
        previous: bool,
        shortcuts: &Shortcuts,
    ) -> bool {
        // X11 focus handoff can deliver several admitted keys before the owner
        // drains commands. Their captured focus can be an earlier live choice
        // in this same switch, while the switch still owns the current focus.
        let owned = self.active.as_ref().is_some_and(|session| {
            server.keyboard_focus() == session.selected.as_ref()
                && origin.as_ref().map_or(session.origin.is_none(), |id| {
                    available(server, id) && session.targets.contains(id)
                })
        });
        if (server.keyboard_focus() != origin.as_ref() && !owned)
            || server.window_interacting()
            || server.session_locked()
            || server.output_work_area().is_none()
        {
            return false;
        }
        if self.active.is_none() {
            self.recent.retain(|id| available(server, id));
            let mut targets = self.recent.clone();
            let mut resolved: HashSet<_> = targets.iter().cloned().collect();
            for window in server.stacked_windows() {
                if resolved.insert(window.id().clone()) {
                    targets.push(window.id().clone());
                }
            }
            resolved.clear();
            targets.retain(|id| {
                available(server, id)
                    && resolved.insert(
                        server
                            .keyboard_focus_target(id)
                            .unwrap_or_else(|| id.clone()),
                    )
            });
            let index = targets.iter().position(|id| Some(id) == origin.as_ref());
            self.active = Some(Session {
                selected: origin.clone(),
                origin,
                targets,
                index,
                restored: HashSet::new(),
            });
        }
        let session = self.active.as_mut().unwrap();
        let count = session.targets.len();
        for step in usize::from(session.index.is_some())..count {
            let next = match (session.index, previous) {
                (Some(index), true) => (index + count - step) % count,
                (Some(index), false) => (index + step) % count,
                (None, true) => count - 1 - step,
                (None, false) => step,
            };
            let target = &session.targets[next];
            if !available(server, target)
                || server
                    .keyboard_focus_target(target)
                    .as_ref()
                    .is_some_and(|target| Some(target) == session.selected.as_ref())
            {
                continue;
            }
            let mut restores = Vec::new();
            let mut ancestor = Some(target);
            while let Some(id) = ancestor {
                let window = server.window(id).unwrap();
                if window.is_minimized_independently() {
                    restores.push(id.clone());
                }
                ancestor = window.parent();
            }
            let changed = commands::execute(server, Command::Focus(target.clone()));
            if server.keyboard_focus().is_some()
                && server.keyboard_focus() != session.selected.as_ref()
            {
                session.index = Some(next);
                session.selected = server.keyboard_focus().cloned();
                for id in restores {
                    session.restored.insert(id);
                }
                shortcuts.set_switching(true);
                return changed;
            }
        }
        false
    }
}
