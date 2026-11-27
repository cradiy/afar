use std::{collections::HashSet, io};

use afar_control::{Failure, Publisher, Reply, Request, json};
use afar_core::wayland::{WaylandServer, Window, WindowId, WindowMapping, WindowOperation};
use smithay::output::WeakOutput;

use crate::commands::Shortcuts;

#[derive(Default)]
pub(super) struct Switching {
    recent: Vec<WindowMapping>,
    active: Option<Session>,
    next_id: u64,
    presenter: Option<u64>,
    published: Option<(u64, u64, u64)>,
}

struct Session {
    id: u64,
    revision: u64,
    origin: Option<WindowMapping>,
    output: WeakOutput,
    targets: Vec<WindowMapping>,
    index: usize,
    closing: HashSet<WindowMapping>,
    presenter: Option<u64>,
}

fn candidate(server: &WaylandServer, id: &WindowId) -> Option<WindowMapping> {
    server.window_switcher_target(id)?.mapping()
}

fn admitted(server: &WaylandServer) -> bool {
    server.input_active()
        && !server.session_locked()
        && !server.window_interacting()
        && !server.pointer_grabbed()
        && !server.touch_grabbed()
        && (server.keyboard_focus().is_some() || !server.has_keyboard_focus())
}

fn current_focus(server: &WaylandServer) -> Option<WindowMapping> {
    server
        .keyboard_focus()
        .and_then(|id| server.window(id)?.mapping())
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
        current = server.window(id).and_then(Window::parent);
    }
    false
}

impl Switching {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn recent_order(&self) -> &[WindowMapping] {
        &self.recent
    }

    pub(super) fn selected(&self) -> Option<&WindowMapping> {
        self.active
            .as_ref()
            .map(|session| &session.targets[session.index])
    }

    fn prune(&mut self, server: &WaylandServer) {
        self.recent.retain(|mapping| {
            server
                .window(mapping.id())
                .is_some_and(|window| window.matches_mapping(mapping))
        });
    }

    pub fn reconcile(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) {
        self.prune(server);
        if let Some(session) = &mut self.active {
            let selected = session.targets[session.index].clone();
            let count = session.targets.len();
            session.targets.retain(|mapping| {
                server
                    .window_switcher_target(mapping.id())
                    .is_some_and(|window| window.matches_mapping(mapping))
            });
            if session.targets.len() != count {
                if session.targets.is_empty() {
                    self.cancel(server, shortcuts);
                    return;
                }
                let index =
                    if let Some(index) = session.targets.iter().position(|id| *id == selected) {
                        index
                    } else if session.closing.remove(&selected) {
                        session.index.min(session.targets.len() - 1)
                    } else {
                        self.cancel(server, shortcuts);
                        return;
                    };
                session.index = index;
                session
                    .closing
                    .retain(|mapping| session.targets.contains(mapping));
                if session.targets.len() == 1
                    && session.origin.as_ref() == Some(&session.targets[0])
                {
                    self.cancel(server, shortcuts);
                    return;
                }
                session.revision += 1;
                self.present(server);
            }
        }
        self.refresh(server, shortcuts);
    }

    fn record(&mut self, server: &WaylandServer) {
        if let Some(focused) = current_focus(server)
            && self.recent.first() != Some(&focused)
        {
            self.recent.retain(|id| id != &focused);
            self.recent.insert(0, focused);
        }
    }

    fn present(&self, server: &mut WaylandServer) {
        match &self.active {
            Some(session) if session.presenter.is_none() => {
                server.show_window_switcher(&session.output, &session.targets, session.index);
            }
            Some(_) => server.clear_window_switcher(),
            None => {
                server.hide_window_switcher();
            }
        }
    }

    pub fn refresh(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let pressed = server.take_window_switcher_press();
        let closed = server.take_window_switcher_close();
        let cancelled = server.take_window_switcher_cancel();
        let scroll = server.take_window_switcher_scroll();
        let Some(session) = &mut self.active else {
            self.record(server);
            return false;
        };
        if !admitted(server)
            || current_focus(server) != session.origin
            || !server
                .outputs()
                .any(|(output, _)| output.downgrade() == session.output)
            || cancelled
        {
            return self.cancel(server, shortcuts);
        }

        if let Some(target) = closed {
            return self.close_target(server, Some(&target));
        }
        if let Some(target) = pressed {
            return self
                .confirm(server, shortcuts, Some(&target))
                .unwrap_or(false);
        }
        if scroll != 0 && session.targets.len() > 1 {
            let count = session.targets.len() as isize;
            session.index = (session.index as isize + scroll as isize).rem_euclid(count) as usize;
            session.revision += 1;
            self.present(server);
            return true;
        }
        if !shortcuts.has_pending() && !shortcuts.switch_held(server) {
            return self
                .confirm(server, shortcuts, None)
                .unwrap_or_else(|_| self.cancel(server, shortcuts));
        }
        false
    }

    pub fn select_index(&mut self, server: &mut WaylandServer, index: usize) -> bool {
        let Some(session) = &mut self.active else {
            return false;
        };
        if !admitted(server) || index >= session.targets.len() || session.index == index {
            return false;
        }
        session.index = index;
        session.revision += 1;
        self.present(server);
        true
    }

    pub fn close_selected(&mut self, server: &mut WaylandServer) -> bool {
        self.close_target(server, None)
    }

    fn close_target(
        &mut self,
        server: &mut WaylandServer,
        explicit: Option<&WindowMapping>,
    ) -> bool {
        let Some(session) = &mut self.active else {
            return false;
        };
        if !admitted(server) {
            return false;
        }
        let target = explicit
            .cloned()
            .unwrap_or_else(|| session.targets[session.index].clone());
        if !session.targets.contains(&target)
            || candidate(server, target.id()).as_ref() != Some(&target)
        {
            return false;
        }
        if server
            .execute_window_operation(target.id(), WindowOperation::Close)
            .is_ok()
        {
            session.closing.insert(target);
            return true;
        }
        false
    }

    pub fn confirm_selected(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        self.confirm(server, shortcuts, None)
            .unwrap_or_else(|_| self.cancel(server, shortcuts))
    }

    pub fn cancel(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        if self.active.take().is_none() {
            return false;
        }
        shortcuts.set_switching(false);
        self.present(server);
        self.record(server);
        true
    }

    fn confirm(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        target: Option<&WindowMapping>,
    ) -> Result<bool, Failure> {
        let session = self.active.as_ref().ok_or_else(stale)?;
        let target = target.or_else(|| self.selected()).ok_or_else(stale)?;
        if !session.targets.contains(target)
            || candidate(server, target.id()).as_ref() != Some(target)
            || !admitted(server)
        {
            return Err(stale());
        }
        if session.origin.as_ref() != Some(target) {
            server
                .execute_window_operation(target.id(), WindowOperation::Focus)
                .map_err(|_| stale())?;
        }
        Ok(self.cancel(server, shortcuts))
    }

    pub fn step(
        &mut self,
        server: &mut WaylandServer,
        origin: Option<WindowId>,
        previous: bool,
        shortcuts: &Shortcuts,
    ) -> bool {
        if !admitted(server) || server.keyboard_focus() != origin.as_ref() {
            return false;
        }
        if let Some(session) = &mut self.active {
            let count = session.targets.len();
            if count == 1 {
                return false;
            }
            session.index = if previous {
                (session.index + count - 1) % count
            } else {
                (session.index + 1) % count
            };
            session.revision += 1;
        } else {
            let Some(output) = server.output_identity() else {
                return false;
            };
            self.prune(server);
            let origin = current_focus(server);
            let mut seen = HashSet::new();
            let targets: Vec<_> = self
                .recent
                .iter()
                .map(WindowMapping::id)
                .chain(server.stacked_windows().map(Window::id))
                .filter_map(|id| candidate(server, id))
                .filter(|id| seen.insert(id.clone()))
                .collect();
            let count = targets.len();
            let start = targets.iter().position(|id| Some(id) == origin.as_ref());
            let index = match (count, start, previous) {
                (0, _, _) | (1, Some(_), _) => return false,
                (_, Some(index), true) => (index + count - 1) % count,
                (_, Some(index), false) => (index + 1) % count,
                (_, None, true) => count - 1,
                (_, None, false) => 0,
            };
            self.next_id = self
                .next_id
                .checked_add(1)
                .expect("switcher session identity exhausted");
            self.active = Some(Session {
                id: self.next_id,
                revision: 0,
                origin,
                output,
                targets,
                index,
                closing: HashSet::new(),
                presenter: self.presenter,
            });
            shortcuts.set_switching(true);
        }
        self.present(server);
        true
    }

    fn release(&mut self, server: &mut WaylandServer) {
        self.presenter = None;
        if let Some(session) = &mut self.active
            && session.presenter.take().is_some()
        {
            self.present(server);
        }
    }

    pub fn request(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        publisher: &Publisher,
        connection: u64,
        request: Request,
    ) -> Reply {
        if self
            .presenter
            .is_some_and(|owner| !publisher.connection_is_live(owner))
        {
            self.release(server);
        }
        let params = &request.params;
        if request.method == "switcher.set_presenter" {
            let enabled = params
                .get("enabled")
                .and_then(|value| value.as_bool())
                .filter(|_| params.len() == 1)
                .ok_or_else(|| {
                    Failure::new("invalid_params", "Expected only an enabled boolean")
                })?;
            if enabled {
                if self.presenter.is_some_and(|owner| owner != connection) {
                    return Err(Failure::new("busy", "The switcher already has a presenter"));
                }
                self.presenter = Some(connection);
            } else if self.presenter == Some(connection) {
                self.release(server);
            }
            return Ok(json!({"enabled": enabled}));
        }
        let parsed = (|| {
            let wire_id = params.get("session")?.as_str()?;
            let id = wire_id
                .parse::<u64>()
                .ok()
                .filter(|id| *id > 0 && id.to_string() == wire_id)?;
            let action = params.get("action")?.as_str()?;
            let window = match (action, params.len()) {
                ("confirm" | "cancel", 2) => None,
                ("confirm", 3) => Some(params.get("window")?.as_str()?),
                _ => return None,
            };
            Some((id, action, window))
        })()
        .ok_or_else(|| Failure::new("invalid_params", "Expected a switcher session and action"))?;
        if self.presenter != Some(connection) {
            return Err(Failure::new(
                "not_presenter",
                "Connection does not own the switcher",
            ));
        }
        self.refresh(server, shortcuts);
        let (id, action, window) = parsed;
        let session = self
            .active
            .as_ref()
            .filter(|session| session.id == id && session.presenter == Some(connection))
            .ok_or_else(stale)?;
        if action == "confirm" {
            let target = window
                .map(|identifier| {
                    session
                        .targets
                        .iter()
                        .find(|mapping| {
                            server
                                .window(mapping.id())
                                .and_then(Window::foreign_identifier)
                                .as_deref()
                                == Some(identifier)
                        })
                        .cloned()
                        .ok_or_else(stale)
                })
                .transpose()?;
            self.confirm(server, shortcuts, target.as_ref())?;
        } else {
            self.cancel(server, shortcuts);
        }
        Ok(json!({}))
    }

    pub fn publish(
        &mut self,
        server: &mut WaylandServer,
        publisher: &Publisher,
    ) -> io::Result<bool> {
        let mut fallback = false;
        if self
            .presenter
            .is_some_and(|owner| !publisher.connection_is_live(owner))
        {
            fallback = self
                .active
                .as_ref()
                .is_some_and(|session| session.presenter.is_some());
            self.release(server);
        }
        let current = self
            .active
            .as_ref()
            .and_then(|session| Some((session.presenter?, session.id, session.revision)));
        if current == self.published {
            return Ok(fallback);
        }
        if let Some((owner, id, _)) = self.published
            && !current.is_some_and(|(next, next_id, _)| next == owner && next_id == id)
        {
            publisher.send_to(
                owner,
                &json!({"v":1, "event":"switcher.changed", "data":{"session":null}}),
            )?;
        }
        if let Some((owner, _, _)) = current {
            let session = self.active.as_ref().unwrap();
            let windows: Vec<_> = session
                .targets
                .iter()
                .map(|mapping| {
                    server
                        .window(mapping.id())
                        .and_then(Window::foreign_identifier)
                        .expect("a switcher candidate has a foreign toplevel identifier")
                })
                .collect();
            let output = session
                .output
                .upgrade()
                .expect("switcher output is live")
                .name();
            publisher.send_to(
                owner,
                &json!({"v":1, "event":"switcher.changed", "data":{"session":{
                    "id":session.id.to_string(), "output":output, "windows":windows,
                    "selected":windows[session.index]
                }}}),
            )?;
        }
        self.published = current;
        Ok(fallback)
    }
}

fn stale() -> Failure {
    Failure::new("stale_target", "The switcher session or window has expired")
}
