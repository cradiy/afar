use elara_core::wayland::{WaylandServer, WindowId, WindowMode};
use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::commands::{self, Command, Shortcut, Shortcuts};

#[cfg(test)]
mod tests;

pub(super) struct FloatingPolicy {
    order: Vec<WindowId>,
    shortcuts: Shortcuts,
    bounds: Option<Rectangle<i32, Logical>>,
    recovery: Vec<WindowId>,
}

impl FloatingPolicy {
    pub fn new(server: &mut WaylandServer) -> Self {
        Self {
            order: Vec::new(),
            shortcuts: Shortcuts::install(server),
            bounds: None,
            recovery: Vec::new(),
        }
    }

    pub fn reconcile_windows(&mut self, server: &mut WaylandServer, active: bool) {
        let Some(output) = server.output_configuration() else {
            self.bounds = None;
            self.recovery.clear();
            return;
        };
        let area = output
            .size
            .to_f64()
            .to_logical(output.scale)
            .to_i32_round::<i32>();
        let bounds = Rectangle::new(output.location, area);
        self.order.retain(|id| {
            server
                .window(id)
                .is_some_and(|window| window.is_mapped() && window.location().is_some())
        });
        let mut pending: Vec<_> = server
            .windows()
            .filter(|window| window.is_mapped() && window.location().is_none())
            .map(|window| {
                (
                    window.mapping_order().unwrap(),
                    window.id().clone(),
                    window.geometry().unwrap().size,
                )
            })
            .collect();
        pending.sort_unstable_by_key(|(order, _, _)| *order);
        for (_, id, size) in pending {
            server.place_window(
                &id,
                (
                    output.location.x + ((area.w - size.w) / 2).max(0),
                    output.location.y + ((area.h - size.h) / 2).max(0),
                )
                    .into(),
            );
            self.order.push(id.clone());
            if active {
                commands::execute(server, Command::Focus(id));
            }
        }
        if self.bounds != Some(bounds) {
            self.bounds = Some(bounds);
            self.recovery.clone_from(&self.order);
        } else {
            self.recovery.retain(|id| {
                server
                    .window(id)
                    .is_some_and(|window| window.is_mapped() && window.location().is_some())
            });
        }
        self.recover_windows(server);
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
        if active && let Some(target) = server.take_activation_request() {
            commands::execute(server, Command::Focus(target));
        }
    }

    pub fn recover_windows(&mut self, server: &mut WaylandServer) {
        if self.recovery.is_empty() || server.pointer_grabbed() || server.window_interacting() {
            return;
        }
        let Some(output) = server.output_configuration() else {
            return;
        };
        let area = output
            .size
            .to_f64()
            .to_logical(output.scale)
            .to_i32_round::<i32>();
        self.recovery.retain(|id| {
            let Some(window) = server
                .window(id)
                .filter(|window| window.is_mapped() && window.location().is_some())
            else {
                return false;
            };
            if window.mode() != WindowMode::Floating
                || window.is_resizing()
                || window.is_changing_mode()
            {
                return true;
            }
            let current = window.location().unwrap();
            let size = window.geometry().unwrap().size;
            let position = reachable_position(Rectangle::new(output.location, area), size, current);
            if position != current {
                commands::execute(server, Command::Move(id.clone(), position));
            }
            false
        });
    }

    pub fn dispatch_shortcuts(&mut self, server: &mut WaylandServer) -> bool {
        let mut changed = false;
        while let Some(invocation) = self.shortcuts.next() {
            match invocation.operation {
                Shortcut::ReleasePointer => {
                    changed |=
                        commands::execute(server, Command::ReleasePointer(invocation.target));
                }
                Shortcut::Resize(delta) => {
                    if commands::execute(server, Command::Resize(invocation.target.clone(), delta))
                    {
                        changed = true;
                        if !self.recovery.contains(&invocation.target) {
                            self.recovery.push(invocation.target);
                        }
                    }
                }
                Shortcut::Mode(action) => {
                    if commands::execute(server, Command::Mode(invocation.target.clone(), action)) {
                        changed = true;
                        if !self.recovery.contains(&invocation.target) {
                            self.recovery.push(invocation.target);
                        }
                    }
                }
                Shortcut::Move(delta) => {
                    let Some(window) = server.window(&invocation.target) else {
                        continue;
                    };
                    let (Some(bounds), Some(current), Some(geometry)) =
                        (self.bounds, window.location(), window.geometry())
                    else {
                        continue;
                    };
                    let requested = (
                        current.x.saturating_add(delta.x),
                        current.y.saturating_add(delta.y),
                    )
                        .into();
                    let position = reachable_position(bounds, geometry.size, requested);
                    changed |=
                        commands::execute(server, Command::Move(invocation.target, position));
                }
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

fn reachable_position(
    bounds: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    requested: Point<i32, Logical>,
) -> Point<i32, Logical> {
    (
        requested
            .x
            .clamp(bounds.loc.x, bounds.loc.x + (bounds.size.w - size.w).max(0)),
        requested
            .y
            .clamp(bounds.loc.y, bounds.loc.y + (bounds.size.h - size.h).max(0)),
    )
        .into()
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

pub(super) fn focus_touch(server: &mut WaylandServer, location: Point<f64, Logical>) {
    if !server.pointer_grabbed()
        && let Some(hit) = server.window_under(location)
    {
        commands::execute(server, Command::Focus(hit.window));
    }
}
