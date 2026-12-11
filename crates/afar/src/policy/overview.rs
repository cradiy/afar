use std::collections::HashSet;

use afar_core::wayland::{
    OverviewAction, SpaceId, WaylandServer, Window, WindowId, WindowMapping, WindowOperation,
};
use smithay::output::WeakOutput;

use crate::commands::{Direction, OverviewKey, Shortcuts};

#[derive(Default)]
pub(super) struct Overview {
    active: Option<Session>,
}

struct Session {
    output: WeakOutput,
    space: SpaceId,
    targets: Vec<WindowMapping>,
    filtered: Vec<WindowMapping>,
    selected: usize,
    query: String,
    gesture_active: bool,
}

fn admitted(server: &WaylandServer) -> bool {
    server.input_active()
        && !server.session_locked()
        && !server.window_interacting()
        && !server.pointer_grabbed()
        && !server.touch_grabbed()
}

fn candidate(server: &WaylandServer, id: &WindowId) -> Option<WindowMapping> {
    server
        .window_switcher_target(id)
        .filter(|window| {
            window.space() == server.active_space() && !server.window_scratchpad_hidden(window.id())
        })?
        .mapping()
}

fn collect_targets(server: &WaylandServer, recent: &[WindowMapping]) -> Vec<WindowMapping> {
    let mut seen = HashSet::new();
    recent
        .iter()
        .map(WindowMapping::id)
        .chain(server.stacked_windows().map(Window::id))
        .filter_map(|id| candidate(server, id))
        .filter(|mapping| seen.insert(mapping.clone()))
        .collect()
}

fn matches_query(window: &Window, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let needle = query.to_lowercase();
    window
        .title()
        .is_some_and(|title| title.to_lowercase().contains(&needle))
        || window
            .app_id()
            .is_some_and(|app_id| app_id.to_lowercase().contains(&needle))
}

fn filter_targets(
    server: &WaylandServer,
    targets: &[WindowMapping],
    query: &str,
) -> Vec<WindowMapping> {
    targets
        .iter()
        .filter(|mapping| {
            server
                .window(mapping.id())
                .filter(|window| window.matches_mapping(mapping))
                .is_some_and(|window| matches_query(window, query))
        })
        .cloned()
        .collect()
}

impl Session {
    fn refresh_filtered(&mut self, server: &WaylandServer, preserve_selected: bool) {
        let previous = preserve_selected
            .then(|| self.filtered.get(self.selected).cloned())
            .flatten();
        self.filtered = filter_targets(server, &self.targets, &self.query);
        self.selected = previous
            .as_ref()
            .and_then(|sel| self.filtered.iter().position(|m| m == sel))
            .unwrap_or_else(|| {
                if self.filtered.is_empty() {
                    0
                } else {
                    self.selected.min(self.filtered.len() - 1)
                }
            });
    }
}

fn delete_last_word(query: &mut String) -> bool {
    if query.is_empty() {
        return false;
    }
    let trimmed = query.trim_end();
    if trimmed.is_empty() {
        query.clear();
        return true;
    }
    let next_len = trimmed.rfind(char::is_whitespace).map_or(0, |idx| {
        idx + trimmed[idx..].chars().next().map_or(0, char::len_utf8)
    });
    query.truncate(next_len);
    true
}

pub(super) fn active_output(server: &WaylandServer) -> Option<WeakOutput> {
    if let Some(id) = server.keyboard_focus()
        && let Some(output) = server.window(id).and_then(Window::output_identity)
    {
        return Some(output);
    }
    if let Some(cursor) = server.cursor_position()
        && let Some((output, _)) = server
            .outputs()
            .find(|(_, config)| config.bounds().contains(cursor))
    {
        return Some(output.downgrade());
    }
    server.output_identity()
}

impl Overview {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn present(&self, server: &mut WaylandServer) {
        if let Some(session) = &self.active {
            let selected = if session.filtered.is_empty() {
                0
            } else {
                session.selected.min(session.filtered.len() - 1)
            };
            server.show_window_overview(&session.output, &session.filtered, selected, &session.query);
        } else {
            server.hide_window_overview();
        }
    }

    pub fn open(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent: &[WindowMapping],
    ) -> bool {
        if !admitted(server) {
            return false;
        }
        let Some(output) = active_output(server) else {
            return false;
        };
        let targets = collect_targets(server, recent);
        let filtered = targets.clone();
        self.active = Some(Session {
            output,
            space: server.active_space(),
            targets,
            filtered,
            selected: 0,
            query: String::new(),
            gesture_active: false,
        });
        shortcuts.set_overview(true);
        self.present(server);
        true
    }

    pub fn close(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        if self.active.take().is_none() {
            return false;
        }
        shortcuts.set_overview(false);
        server.hide_window_overview();
        true
    }

    pub fn toggle(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent: &[WindowMapping],
    ) -> bool {
        if self.active.is_some() {
            self.close(server, shortcuts)
        } else {
            self.open(server, shortcuts, recent)
        }
    }

    pub fn set_gesture_preview(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent: &[WindowMapping],
        progress: f32,
    ) -> bool {
        if self.active.is_none() && !self.open(server, shortcuts, recent) {
            return false;
        }
        if let Some(session) = &mut self.active {
            session.gesture_active = true;
            server.set_overview_gesture_progress(Some(progress));
            return true;
        }
        false
    }

    pub fn finish_gesture_preview(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        commit_open: bool,
    ) -> bool {
        let Some(session) = &mut self.active else {
            return false;
        };
        if !session.gesture_active {
            return false;
        }
        session.gesture_active = false;
        if commit_open {
            server.set_overview_gesture_progress(None);
            true
        } else {
            self.close(server, shortcuts)
        }
    }

    pub fn reconcile(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent: &[WindowMapping],
    ) {
        let Some(session) = &mut self.active else {
            return;
        };
        if !server
            .outputs()
            .any(|(output, _)| output.downgrade() == session.output)
            || !admitted(server)
        {
            self.close(server, shortcuts);
            return;
        }
        let previous_selected = session.filtered.get(session.selected).cloned();
        let active_space = server.active_space();
        let space_changed = session.space != active_space;
        let next_targets = collect_targets(server, recent);
        let next_filtered = filter_targets(server, &next_targets, &session.query);
        if next_targets.is_empty()
            && !session.targets.is_empty()
            && !session.gesture_active
            && !space_changed
        {
            self.close(server, shortcuts);
            return;
        }
        let next_selected = previous_selected
            .as_ref()
            .and_then(|sel| next_filtered.iter().position(|m| m == sel))
            .unwrap_or_else(|| {
                if next_filtered.is_empty() {
                    0
                } else {
                    session.selected.min(next_filtered.len() - 1)
                }
            });
        if space_changed
            || next_targets != session.targets
            || next_filtered != session.filtered
            || next_selected != session.selected
        {
            session.space = active_space;
            session.targets = next_targets;
            session.filtered = next_filtered;
            session.selected = next_selected;
            self.present(server);
        }
    }

    pub fn refresh(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let action = server.take_window_overview_action();
        let Some(session) = &self.active else {
            return false;
        };
        if !admitted(server)
            || !server
                .outputs()
                .any(|(output, _)| output.downgrade() == session.output)
        {
            return self.close(server, shortcuts);
        }
        let Some(action) = action else {
            return false;
        };
        match action {
            OverviewAction::Activate(mapping) => self.activate_mapping(server, shortcuts, &mapping),
            OverviewAction::Close(mapping) => {
                if server
                    .window(mapping.id())
                    .is_some_and(|w| w.matches_mapping(&mapping))
                {
                    let _ = server.execute_window_operation(mapping.id(), WindowOperation::Close);
                }
                true
            }
            OverviewAction::Cancel => self.close(server, shortcuts),
        }
    }

    pub fn key(
        &mut self,
        server: &mut WaylandServer,
        key: OverviewKey,
        shortcuts: &Shortcuts,
    ) -> bool {
        let Some(session) = &mut self.active else {
            return false;
        };
        if !admitted(server) {
            return self.close(server, shortcuts);
        }
        match key {
            OverviewKey::Close => self.close(server, shortcuts),
            OverviewKey::Cancel => {
                if !session.query.is_empty() {
                    session.query.clear();
                    session.refresh_filtered(server, true);
                    self.present(server);
                    true
                } else {
                    self.close(server, shortcuts)
                }
            }
            OverviewKey::Confirm => {
                let Some(mapping) = session.filtered.get(session.selected).cloned() else {
                    return false;
                };
                self.activate_mapping(server, shortcuts, &mapping)
            }
            OverviewKey::CloseSelected => {
                let Some(mapping) = session.filtered.get(session.selected).cloned() else {
                    return false;
                };
                if server
                    .window(mapping.id())
                    .is_some_and(|w| w.matches_mapping(&mapping))
                {
                    let _ = server.execute_window_operation(mapping.id(), WindowOperation::Close);
                }
                true
            }
            OverviewKey::Move(direction) => {
                let count = session.filtered.len();
                if count <= 1 {
                    return false;
                }
                let cols = server.window_overview_grid_columns().max(1);
                let next = match direction {
                    Direction::Left => session.selected.saturating_sub(1),
                    Direction::Right => (session.selected + 1).min(count - 1),
                    Direction::Up => session.selected.saturating_sub(cols),
                    Direction::Down => (session.selected + cols).min(count - 1),
                };
                if next == session.selected {
                    return false;
                }
                session.selected = next;
                self.present(server);
                true
            }
            OverviewKey::First => {
                if session.filtered.is_empty() || session.selected == 0 {
                    return false;
                }
                session.selected = 0;
                self.present(server);
                true
            }
            OverviewKey::Last => {
                if session.filtered.is_empty() || session.selected + 1 == session.filtered.len() {
                    return false;
                }
                session.selected = session.filtered.len() - 1;
                self.present(server);
                true
            }
            OverviewKey::PushChar(ch) => {
                if session.query.chars().count() >= 64 {
                    return false;
                }
                session.query.push(ch);
                session.filtered = filter_targets(server, &session.targets, &session.query);
                session.selected = 0;
                self.present(server);
                true
            }
            OverviewKey::Backspace => {
                if session.query.pop().is_none() {
                    return false;
                }
                session.refresh_filtered(server, true);
                self.present(server);
                true
            }
            OverviewKey::DeleteWord => {
                if !delete_last_word(&mut session.query) {
                    return false;
                }
                session.refresh_filtered(server, true);
                self.present(server);
                true
            }
            OverviewKey::ClearQuery => {
                if session.query.is_empty() {
                    return false;
                }
                session.query.clear();
                session.refresh_filtered(server, true);
                self.present(server);
                true
            }
        }
    }

    fn activate_mapping(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        mapping: &WindowMapping,
    ) -> bool {
        let valid = server
            .window(mapping.id())
            .is_some_and(|w| w.matches_mapping(mapping));
        if !valid {
            return self.close(server, shortcuts);
        }
        if server
            .window(mapping.id())
            .is_some_and(Window::is_minimized)
        {
            let _ = server.execute_window_operation(mapping.id(), WindowOperation::SetMinimized(false));
        }
        let _ = server.execute_window_operation(mapping.id(), WindowOperation::Focus);
        self.close(server, shortcuts)
    }
}
