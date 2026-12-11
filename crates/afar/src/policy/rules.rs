use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use afar_core::wayland::{WaylandServer, Window, WindowId, WindowMapping};

use crate::config::{Settings, WindowRule, WindowRuleEntry, matching_window_rule_in};

const LATE_TITLE_WINDOW: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct InitialRules {
    observed: u64,
    windows: HashMap<WindowMapping, Initial>,
    pending_title: HashMap<WindowMapping, PendingTitle>,
}

struct Initial {
    rule: WindowRule,
    placed: bool,
    background: bool,
}

struct PendingTitle {
    initial_title: Option<String>,
    mapped_at: Instant,
    rules: Vec<WindowRuleEntry>,
}

impl InitialRules {
    pub(super) fn observe(&mut self, server: &WaylandServer, settings: &Settings) {
        let now = Instant::now();
        self.windows.retain(|mapping, _| {
            server
                .window(mapping.id())
                .and_then(Window::mapping)
                .as_ref()
                == Some(mapping)
        });
        self.pending_title.retain(|mapping, entry| {
            server.window(mapping.id()).is_some_and(|window| {
                window.mapping().as_ref() == Some(mapping) && window.parent().is_none()
            }) && now.saturating_duration_since(entry.mapped_at) <= LATE_TITLE_WINDOW
        });
        for window in server.mapped_windows() {
            let sequence = window.mapping_order().unwrap();
            if sequence <= self.observed {
                continue;
            }
            self.observed = sequence;
            if window.parent().is_some() {
                continue;
            }
            let mapping = window.mapping().unwrap();
            let app_id = window.app_id();
            let title = window.title();
            if let Some(rule) = settings.matching_window_rule(app_id.as_deref(), title.as_deref())
            {
                log::info!(target: "afar::rules", "Initial window rule target={:?} rule={rule:?}", window.id());
                let background = rule.focus_on_open == Some(false);
                self.windows.insert(
                    mapping.clone(),
                    Initial {
                        rule,
                        placed: false,
                        background,
                    },
                );
            }
            let has_unmatched_title_rule = settings.window_rules.iter().any(|entry| {
                entry.matcher.title.is_some()
                    && entry.rule.has_initial_effect()
                    && !entry.matcher.matches(app_id.as_deref(), title.as_deref())
            });
            if has_unmatched_title_rule {
                self.pending_title.insert(
                    mapping,
                    PendingTitle {
                        initial_title: title,
                        mapped_at: now,
                        rules: settings.window_rules.clone(),
                    },
                );
            }
        }
        let mut resolved = Vec::new();
        for (mapping, entry) in &self.pending_title {
            let window = server.window(mapping.id()).unwrap();
            let title = window.title();
            if !title.as_deref().is_some_and(|text| !text.is_empty()) || title == entry.initial_title
            {
                continue;
            }
            let app_id = window.app_id();
            let matches_title_rule = entry.rules.iter().any(|rule_entry| {
                rule_entry.matcher.title.is_some()
                    && rule_entry.rule.has_initial_effect()
                    && rule_entry
                        .matcher
                        .matches(app_id.as_deref(), title.as_deref())
            });
            if matches_title_rule
                && let Some(rule) =
                    matching_window_rule_in(&entry.rules, app_id.as_deref(), title.as_deref())
            {
                resolved.push((mapping.clone(), rule));
            }
        }
        for (mapping, rule) in resolved {
            self.pending_title.remove(&mapping);
            log::info!(target: "afar::rules", "Late-title initial window rule target={:?} rule={rule:?}", mapping.id());
            self.windows.insert(
                mapping,
                Initial {
                    rule,
                    placed: false,
                    background: false,
                },
            );
        }
        if let Some(mapping) = server
            .keyboard_focus()
            .and_then(|id| server.window(id))
            .and_then(Window::mapping)
            && let Some(initial) = self.windows.get_mut(&mapping)
        {
            // Once selected, this is an ordinary window for later focus recovery.
            initial.background = false;
        }
    }

    pub(super) fn settle(&mut self, server: &WaylandServer, target: &WindowId) {
        if let Some(mapping) = server.window(target).and_then(Window::mapping) {
            self.pending_title.remove(&mapping);
        }
    }

    pub(super) fn placement(&self, window: &Window) -> Option<WindowRule> {
        window
            .parent()
            .is_none()
            .then(|| {
                self.windows
                    .get(&window.mapping().unwrap())
                    .filter(|initial| !initial.placed)
                    .map(|initial| initial.rule.clone())
            })
            .flatten()
    }

    pub(super) fn allows_focus(&self, window: &Window) -> bool {
        window.parent().is_some()
            || self
                .windows
                .get(&window.mapping().unwrap())
                .is_none_or(|initial| !initial.background)
    }

    pub(super) fn explicit_focus_on_open(&self, window: &Window) -> Option<bool> {
        self.placement(window).and_then(|rule| rule.focus_on_open)
    }

    pub(super) fn placed(&mut self, mappings: &[WindowMapping]) {
        for mapping in mappings {
            self.windows.get_mut(mapping).unwrap().placed = true;
        }
    }
}
