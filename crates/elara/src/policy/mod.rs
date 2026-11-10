use elara_core::wayland::{KeyboardWindowOperation, WaylandServer, WindowId, WindowMode};
use smithay::{
    backend::input::InputTime,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, Rectangle, Size},
};
use std::{cell::RefCell, io, os::fd::BorrowedFd, rc::Rc};

use crate::config::{Pointer, Settings};

use crate::commands::{self, Command, Shortcut, Shortcuts};

mod navigation;
mod switching;

#[cfg(test)]
mod tests;

pub(super) struct FloatingPolicy {
    order: Vec<WindowId>,
    last_mapping: u64,
    shortcuts: Shortcuts,
    bounds: Option<Rectangle<i32, Logical>>,
    recovery: Vec<WindowId>,
    switching: switching::Switching,
    settings: Rc<RefCell<Settings>>,
    pending_settings: Option<Settings>,
    configuration_revision: u64,
}

impl FloatingPolicy {
    pub fn new(server: &mut WaylandServer, settings: Settings) -> io::Result<Self> {
        let settings = Rc::new(RefCell::new(settings));
        Ok(Self {
            order: Vec::new(),
            last_mapping: 0,
            shortcuts: Shortcuts::install(server, settings.clone())?,
            bounds: None,
            recovery: Vec::new(),
            switching: switching::Switching::default(),
            settings,
            pending_settings: None,
            configuration_revision: 1,
        })
    }

    pub fn configuration_revision(&self) -> u64 {
        self.configuration_revision
    }

    pub fn configuration_deferred(&self) -> bool {
        self.pending_settings.is_some()
    }

    pub fn discard_pending_configuration(&mut self) {
        self.pending_settings = None;
    }

    pub fn offer_configuration(
        &mut self,
        server: &mut WaylandServer,
        settings: Settings,
    ) -> io::Result<bool> {
        self.pending_settings = Some(settings);
        self.apply_configuration(server)
    }

    fn apply_configuration(&mut self, server: &mut WaylandServer) -> io::Result<bool> {
        if self.pending_settings.is_none()
            || !server.input_active()
            || server.session_locked()
            || server.keyboard_handoff_pending()
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || self.switching.is_active()
        {
            return Ok(false);
        }
        let settings = self.pending_settings.take().unwrap();
        if settings == *self.settings.borrow() {
            return Ok(false);
        }
        // A completed pointer grab still has one drop decision belonging to
        // its original settings before the replacement can affect new gestures.
        self.maximize_top_drop(server);
        self.shortcuts.reconfigure(server)?;
        *self.settings.borrow_mut() = settings;
        self.configuration_revision = self
            .configuration_revision
            .checked_add(1)
            .expect("configuration revision exhausted");
        log::info!("Configuration reloaded");
        Ok(true)
    }

    pub fn pointer_press(&self, server: &mut WaylandServer, button: u32, time: InputTime) -> bool {
        pointer_press(server, button, time, &self.settings.borrow().pointer)
    }

    pub fn repeat_fd(&self) -> BorrowedFd<'_> {
        self.shortcuts.repeat_fd()
    }

    pub fn reconcile_windows(&mut self, server: &mut WaylandServer, active: bool) {
        self.switching.prune(server);
        self.switching.refresh(server, &self.shortcuts);
        let Some(bounds) = server.output_work_area() else {
            self.bounds = None;
            self.recovery.clear();
            return;
        };
        self.order.retain(|id| {
            server.window(id).is_some_and(|window| {
                window.is_mapped()
                    && window.location().is_some()
                    && window.mapping_order().unwrap() <= self.last_mapping
            })
        });
        let mut pending: Vec<_> = server
            .windows()
            .filter(|window| {
                window.is_mapped()
                    && (window.mapping_order().unwrap() > self.last_mapping
                        || window.location().is_none())
            })
            .map(|window| {
                (
                    window.mapping_order().unwrap(),
                    window.id().clone(),
                    window.geometry().unwrap().size,
                )
            })
            .collect();
        pending.sort_unstable_by_key(|(order, _, _)| *order);
        for (mapping, id, size) in pending {
            self.last_mapping = self.last_mapping.max(mapping);
            if server.window(&id).unwrap().location().is_none() {
                let reference = server
                    .window(&id)
                    .unwrap()
                    .parent()
                    .and_then(|parent| {
                        let parent = server.window(parent).unwrap();
                        Some(Rectangle::new(parent.location()?, parent.geometry()?.size))
                    })
                    .unwrap_or(bounds);
                let requested = (
                    i64::from(reference.loc.x)
                        + (i64::from(reference.size.w) - i64::from(size.w)).div_euclid(2),
                    i64::from(reference.loc.y)
                        + (i64::from(reference.size.h) - i64::from(size.h)).div_euclid(2),
                )
                    .into();
                server.place_window(&id, reachable_position(bounds, size, requested));
            }
            self.order.push(id.clone());
            if active && !server.window(&id).unwrap().is_minimized() {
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
        if active && !server.has_keyboard_focus() {
            let candidates: Vec<_> = server
                .stacked_windows()
                .filter(|window| !window.is_minimized())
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
        self.switching.refresh(server, &self.shortcuts);
    }

    pub fn recover_windows(&mut self, server: &mut WaylandServer) {
        self.maximize_top_drop(server);
        if let Some((target, _)) = server.keyboard_window_interaction()
            && !self.recovery.contains(target)
        {
            self.recovery.push(target.clone());
        }
        if server.pointer_grabbed() || server.touch_grabbed() {
            return;
        }
        self.normalize_keyboard_move(server);
        if self.recovery.is_empty() || server.window_interacting() {
            return;
        }
        let Some(bounds) = server.output_work_area() else {
            return;
        };
        self.recovery.retain(|id| {
            let Some(window) = server
                .window(id)
                .filter(|window| window.is_mapped() && window.location().is_some())
            else {
                return false;
            };
            if window.is_minimized()
                || window.mode() != WindowMode::Floating
                || window.is_resizing()
                || window.is_changing_mode()
            {
                return true;
            }
            let current = window.location().unwrap();
            let size = window.geometry().unwrap().size;
            let position = reachable_position(
                bounds,
                size,
                (i64::from(current.x), i64::from(current.y)).into(),
            );
            if position != current {
                commands::execute(server, Command::Move(id.clone(), position));
            }
            false
        });
    }

    fn maximize_top_drop(&mut self, server: &mut WaylandServer) {
        let Some(drop) = server.take_window_move_drop() else {
            return;
        };
        if !self.settings.borrow().pointer.top_edge_maximize
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.window_interacting()
        {
            return;
        }
        let Some(output) = server.output_configuration() else {
            return;
        };
        let bounds = output.bounds();
        let delta = drop.location - drop.start;
        if !bounds.contains(drop.location)
            || drop.location.y
                >= bounds.loc.y + f64::from(self.settings.borrow().pointer.edge_threshold)
            || delta.x.abs().max(delta.y.abs()) < 8.
        {
            return;
        }
        if commands::execute(
            server,
            Command::Mode(
                drop.window.clone(),
                elara_core::wayland::WindowModeAction::SetMaximized(true),
            ),
        ) && !self.recovery.contains(&drop.window)
        {
            self.recovery.push(drop.window);
        }
    }

    fn normalize_keyboard_move(&self, server: &mut WaylandServer) {
        let Some((target, KeyboardWindowOperation::Move)) = server.keyboard_window_interaction()
        else {
            return;
        };
        let window = server.window(target).unwrap();
        if window.mode() != WindowMode::Floating || window.is_changing_mode() {
            return;
        }
        let Some(bounds) = server.output_work_area() else {
            return;
        };
        let current = window.location().unwrap();
        let position = reachable_position(
            bounds,
            window.geometry().unwrap().size,
            (i64::from(current.x), i64::from(current.y)).into(),
        );
        if position != current {
            commands::execute(
                server,
                Command::KeyboardInteractionStep {
                    target: target.clone(),
                    delta: movement_delta(current, position),
                },
            );
        }
    }

    pub fn dispatch_shortcuts(&mut self, server: &mut WaylandServer) -> io::Result<bool> {
        let mut changed = self.switching.refresh(server, &self.shortcuts);
        changed |= self.apply_configuration(server)?;
        while let Some(invocation) = self.shortcuts.next(server)? {
            let (operation, target) = match invocation {
                commands::Invocation::Window {
                    operation, target, ..
                } => (operation, target),
                commands::Invocation::Switch { origin, previous } => {
                    changed |= self
                        .switching
                        .step(server, origin, previous, &self.shortcuts);
                    continue;
                }
                commands::Invocation::CancelSwitch => {
                    changed |= self.switching.cancel(server, &self.shortcuts);
                    continue;
                }
                commands::Invocation::Cycle { origin, previous } => {
                    let index = if let Some(origin) = origin.as_ref() {
                        let Some(index) = self.order.iter().position(|id| id == origin) else {
                            continue;
                        };
                        Some(index)
                    } else {
                        None
                    };
                    let count = self.order.len();
                    for step in usize::from(index.is_some())..count {
                        let next = match (index, previous) {
                            (Some(index), true) => (index + count - step) % count,
                            (Some(index), false) => (index + step) % count,
                            (None, true) => count - 1 - step,
                            (None, false) => step,
                        };
                        let target = self.order[next].clone();
                        if origin.as_ref().is_some_and(|origin| {
                            server.keyboard_focus_target(&target).as_ref() == Some(origin)
                        }) {
                            continue;
                        }
                        changed |= commands::execute(server, Command::Focus(target.clone()));
                        if server.keyboard_focus().is_some()
                            && server.keyboard_focus()
                                == server.keyboard_focus_target(&target).as_ref()
                        {
                            break;
                        }
                    }
                    continue;
                }
            };
            match operation {
                Shortcut::KeyboardOperation(operation) => {
                    if commands::execute(
                        server,
                        Command::KeyboardInteraction {
                            target: target.clone(),
                            operation,
                        },
                    ) {
                        changed = true;
                        if !self.recovery.contains(&target) {
                            self.recovery.push(target);
                        }
                    }
                }
                Shortcut::FinishKeyboardOperation => {
                    changed |=
                        commands::execute(server, Command::FinishKeyboardInteraction(target));
                }
                Shortcut::KeyboardStep(mut delta) => {
                    let Some((id, operation)) = server.keyboard_window_interaction() else {
                        continue;
                    };
                    if *id != target {
                        continue;
                    }
                    if operation == KeyboardWindowOperation::Move
                        && server.window(&target).unwrap().mode() == WindowMode::Floating
                        && !server.window(&target).unwrap().is_changing_mode()
                    {
                        let window = server.window(&target).unwrap();
                        let (Some(bounds), Some(current), Some(geometry)) =
                            (self.bounds, window.location(), window.geometry())
                        else {
                            continue;
                        };
                        let requested = (
                            i64::from(current.x) + i64::from(delta.x),
                            i64::from(current.y) + i64::from(delta.y),
                        )
                            .into();
                        let position = reachable_position(bounds, geometry.size, requested);
                        delta = movement_delta(current, position);
                    }
                    changed |= commands::execute(
                        server,
                        Command::KeyboardInteractionStep { target, delta },
                    );
                }
                Shortcut::Focus(direction) => {
                    if let Some(target) = navigation::target(server, &target, direction) {
                        changed |= commands::execute(server, Command::Focus(target));
                    }
                }
                Shortcut::ReleasePointer => {
                    changed |= commands::execute(server, Command::ReleasePointer(target));
                }
                Shortcut::Resize(delta) => {
                    if commands::execute(server, Command::Resize(target.clone(), delta)) {
                        changed = true;
                        if !self.recovery.contains(&target) {
                            self.recovery.push(target);
                        }
                    }
                }
                Shortcut::Mode(action) => {
                    if commands::execute(server, Command::Mode(target.clone(), action)) {
                        changed = true;
                        if !self.recovery.contains(&target) {
                            self.recovery.push(target);
                        }
                    }
                }
                Shortcut::Move(delta) => {
                    let Some(window) = server.window(&target) else {
                        continue;
                    };
                    let (Some(bounds), Some(current), Some(geometry)) =
                        (self.bounds, window.location(), window.geometry())
                    else {
                        continue;
                    };
                    let requested = (
                        i64::from(current.x) + i64::from(delta.x),
                        i64::from(current.y) + i64::from(delta.y),
                    )
                        .into();
                    let position = reachable_position(bounds, geometry.size, requested);
                    changed |= commands::execute(server, Command::Move(target, position));
                }
                Shortcut::Close => changed |= commands::execute(server, Command::Close(target)),
                Shortcut::Minimize => {
                    changed |= commands::execute(server, Command::SetMinimized(target, true))
                }
            }
        }
        changed |= self.switching.refresh(server, &self.shortcuts);
        changed |= self.apply_configuration(server)?;
        Ok(changed)
    }
}

fn movement_delta(
    current: Point<i32, Logical>,
    position: Point<i32, Logical>,
) -> Point<i32, Logical> {
    let difference = |a: i32, b: i32| {
        (i64::from(a) - i64::from(b)).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };
    (
        difference(position.x, current.x),
        difference(position.y, current.y),
    )
        .into()
}

fn reachable_position(
    bounds: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    requested: Point<i64, Logical>,
) -> Point<i32, Logical> {
    let clamp = |minimum: i32, extent: i32, window: i32, wanted: i64| {
        let minimum = i64::from(minimum);
        let maximum =
            (minimum + (i64::from(extent) - i64::from(window)).max(0)).min(i64::from(i32::MAX));
        wanted.clamp(minimum, maximum) as i32
    };
    (
        clamp(bounds.loc.x, bounds.size.w, size.w, requested.x),
        clamp(bounds.loc.y, bounds.size.h, size.h, requested.y),
    )
        .into()
}

fn pointer_press(
    server: &mut WaylandServer,
    button: u32,
    time: InputTime,
    settings: &Pointer,
) -> bool {
    if let Some((target, _)) = server.keyboard_window_interaction() {
        return commands::execute(server, Command::FinishKeyboardInteraction(target.clone()));
    }
    if server.pointer_grabbed() {
        return false;
    }
    let Some(point) = server.cursor_position() else {
        return false;
    };
    let Some(hit) = server.window_under(point) else {
        return false;
    };
    if server.pointer_focus() != Some(hit.surface) {
        return false;
    }
    let target = hit.window;
    commands::execute(server, Command::Focus(target.clone()));
    let mods = server.physical_keyboard_modifiers();
    let modifier = match button {
        0x110 => settings.move_modifier,
        0x111 => settings.resize_modifier,
        _ => return false,
    };
    if !modifier.matches(&mods) || server.keyboard_shortcuts_inhibited() {
        return false;
    }
    let edge = match button {
        0x110 => None,
        0x111 => {
            let window = server.window(&target).unwrap();
            let point = point - window.location().unwrap().to_f64();
            let size = window.geometry().unwrap().size;
            Some(
                match (
                    point.x < f64::from(size.w) / 2.,
                    point.y < f64::from(size.h) / 2.,
                ) {
                    (true, true) => ResizeEdge::TopLeft,
                    (false, true) => ResizeEdge::TopRight,
                    (true, false) => ResizeEdge::BottomLeft,
                    (false, false) => ResizeEdge::BottomRight,
                },
            )
        }
        _ => return false,
    };
    commands::execute(
        server,
        Command::PointerInteraction {
            target,
            button,
            time,
            edge,
        },
    )
}

pub(super) fn focus_touch(server: &mut WaylandServer, location: Point<f64, Logical>) {
    if !server.pointer_grabbed()
        && let Some(hit) = server.window_under(location)
    {
        commands::execute(server, Command::Focus(hit.window));
    }
}
