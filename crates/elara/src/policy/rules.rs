use std::collections::HashMap;

use elara_core::wayland::{WaylandServer, Window, WindowMapping};

use crate::config::{Settings, WindowRule};

#[derive(Default)]
pub(super) struct InitialRules {
    observed: u64,
    windows: HashMap<WindowMapping, Initial>,
}

struct Initial {
    rule: WindowRule,
    placed: bool,
    background: bool,
}

impl InitialRules {
    pub(super) fn observe(&mut self, server: &WaylandServer, settings: &Settings) {
        self.windows.retain(|mapping, _| {
            server
                .window(mapping.id())
                .and_then(Window::mapping)
                .as_ref()
                == Some(mapping)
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
            if let Some(rule) = window
                .app_id()
                .and_then(|id| settings.window_rules.get(&id))
                .copied()
            {
                log::info!(target: "elara::rules", "Initial window rule target={:?} rule={rule:?}", window.id());
                self.windows.insert(
                    window.mapping().unwrap(),
                    Initial {
                        rule,
                        placed: false,
                        background: rule.focus_on_open == Some(false),
                    },
                );
            }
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

    pub(super) fn placement(&self, window: &Window) -> Option<WindowRule> {
        window
            .parent()
            .is_none()
            .then(|| {
                self.windows
                    .get(&window.mapping().unwrap())
                    .filter(|initial| !initial.placed)
                    .map(|initial| initial.rule)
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

    pub(super) fn placed(&mut self, mappings: &[WindowMapping]) {
        for mapping in mappings {
            self.windows.get_mut(mapping).unwrap().placed = true;
        }
    }
}
