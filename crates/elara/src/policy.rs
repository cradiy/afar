use elara_core::wayland::{WaylandServer, WindowId};

use crate::commands::{self, Command, Shortcut, Shortcuts};

pub(super) struct FloatingPolicy {
    order: Vec<WindowId>,
    shortcuts: Shortcuts,
}

impl FloatingPolicy {
    pub fn new(server: &mut WaylandServer) -> Self {
        Self {
            order: Vec::new(),
            shortcuts: Shortcuts::install(server),
        }
    }

    pub fn reconcile_windows(&mut self, server: &mut WaylandServer, active: bool) {
        let Some(output) = server.output_configuration() else {
            return;
        };
        let area = output
            .size
            .to_f64()
            .to_logical(output.scale)
            .to_i32_round::<i32>();
        self.order.retain(|id| {
            server
                .window(id)
                .is_some_and(|window| window.is_mapped() && window.location().is_some())
        });
        let pending: Vec<_> = server
            .windows()
            .filter(|window| window.is_mapped() && window.location().is_none())
            .map(|window| (window.id().clone(), window.geometry().unwrap().size))
            .collect();
        for (id, size) in pending {
            server.place_window(
                &id,
                (
                    ((area.w - size.w) / 2).max(0),
                    ((area.h - size.h) / 2).max(0),
                )
                    .into(),
            );
            self.order.push(id.clone());
            if active {
                commands::execute(server, Command::Focus(id));
            }
        }
        if active && server.keyboard_focus().is_none() {
            let candidates: Vec<_> = server
                .stacked_windows()
                .map(|window| window.id().clone())
                .collect();
            for id in candidates {
                commands::execute(server, Command::Focus(id));
                if server.keyboard_focus().is_some() {
                    break;
                }
            }
        }
    }

    pub fn dispatch_shortcuts(&mut self, server: &mut WaylandServer) -> bool {
        let mut changed = false;
        while let Some(invocation) = self.shortcuts.next() {
            match invocation.operation {
                Shortcut::Close => {
                    changed |= commands::execute(server, Command::Close(invocation.target))
                }
                Shortcut::Next | Shortcut::Previous => {
                    let Some(index) = self.order.iter().position(|id| *id == invocation.target)
                    else {
                        continue;
                    };
                    let count = self.order.len();
                    for step in 1..count {
                        let next = match invocation.operation {
                            Shortcut::Previous => (index + count - step) % count,
                            _ => (index + step) % count,
                        };
                        let target = self.order[next].clone();
                        changed |= commands::execute(server, Command::Focus(target.clone()));
                        if server.keyboard_focus() == Some(&target) {
                            break;
                        }
                    }
                }
            }
        }
        changed
    }
}

pub(super) fn focus_click(server: &mut WaylandServer) {
    if !server.pointer_grabbed()
        && let Some(point) = server.cursor_position()
        && let Some(hit) = server.window_under(point)
        && server.pointer_focus() == Some(hit.surface)
    {
        commands::execute(server, Command::Focus(hit.window));
    }
}
