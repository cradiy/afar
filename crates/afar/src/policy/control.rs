use afar_control::{Action, Direction, Failure, Invocation, Mode, SpawnGpu};
use afar_core::wayland::{
    LayoutError, OperationError, OperationOutcome, WaylandServer, Window, WindowId,
    WindowModeAction, WindowOperation,
};
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::{DesktopPolicy, reachable_position, switching, window_work_area};

#[derive(Debug)]
pub(crate) enum ControlEffect {
    Window(OperationOutcome),
    Spawn(std::sync::Arc<[String]>, crate::launch::LaunchGpu),
    Quit,
}

fn failure(error: OperationError) -> Failure {
    let code = match error {
        OperationError::Locked => "locked",
        OperationError::StaleTarget => "stale_target",
        OperationError::Inactive => "inactive",
        OperationError::NoOutput => "no_output",
        OperationError::BlockedTarget => "blocked_target",
        OperationError::Busy => "busy",
        OperationError::Unsupported => "unsupported_operation",
        OperationError::Failed => "internal_error",
    };
    Failure::new(code, error.to_string())
}

fn layout_failure(error: LayoutError) -> Failure {
    match error {
        LayoutError::Operation(error) => failure(error),
        LayoutError::ConstraintConflict => Failure::new("constraint_conflict", error.to_string()),
        LayoutError::DuplicateWindow | LayoutError::InvalidSize => {
            panic!("Invalid built-in floating override: {error}")
        }
    }
}

impl DesktopPolicy {
    pub(crate) fn execute_control(
        &mut self,
        server: &mut WaylandServer,
        invocation: Invocation,
    ) -> Result<ControlEffect, Failure> {
        if let Action::Spawn { argv, gpu } = invocation.action {
            let launch_gpu = match gpu.unwrap_or(SpawnGpu::Auto) {
                SpawnGpu::Auto => crate::launch::LaunchGpu::Auto,
                SpawnGpu::Integrated => crate::launch::LaunchGpu::Integrated,
                SpawnGpu::Discrete => crate::launch::LaunchGpu::Discrete,
            };
            return Self::prepare_spawn(server, argv.into(), invocation.target.is_some(), false)
                .map(|argv| ControlEffect::Spawn(argv, launch_gpu));
        }
        match invocation.action {
            Action::Screenshot {} => {
                if invocation.target.is_some() {
                    return Err(Failure::new(
                        "invalid_params",
                        "screenshot does not accept a window target",
                    ));
                }
                if server.session_locked() {
                    return Err(failure(OperationError::Locked));
                }
                self.control_focus_admission(server)?;
                if server.outputs().len() == 0 {
                    return Err(failure(OperationError::NoOutput));
                }
                if server.screenshot_active() {
                    return Ok(ControlEffect::Window(OperationOutcome::Unchanged));
                }
                if !self.trigger_screenshot_region(server) || !server.screenshot_active() {
                    return Err(failure(OperationError::Busy));
                }
                return Ok(ControlEffect::Window(OperationOutcome::Applied));
            }
            Action::ScreenshotScreen {} => {
                if invocation.target.is_some() {
                    return Err(Failure::new(
                        "invalid_params",
                        "screenshot.screen does not accept a window target",
                    ));
                }
                if server.session_locked() {
                    return Err(failure(OperationError::Locked));
                }
                if server.outputs().len() == 0 {
                    return Err(failure(OperationError::NoOutput));
                }
                if !self.trigger_screenshot_screen(server) {
                    return Err(failure(OperationError::NoOutput));
                }
                return Ok(ControlEffect::Window(OperationOutcome::Applied));
            }
            Action::SessionQuit {} => {
                if invocation.target.is_some() {
                    return Err(Failure::new(
                        "invalid_params",
                        "session.quit does not accept a window target",
                    ));
                }
                if server.session_locked() {
                    return Err(failure(OperationError::Locked));
                }
                return Ok(ControlEffect::Quit);
            }
            Action::SpaceSwitch { slot } => {
                if invocation.target.is_some() {
                    return Err(Failure::new(
                        "invalid_params",
                        "space.switch does not accept a window target",
                    ));
                }
                if server.session_locked() {
                    return Err(failure(OperationError::Locked));
                }
                self.control_focus_admission(server)?;
                let target = server
                    .ensure_interactive_space(slot)
                    .ok_or_else(|| Failure::new("invalid_params", "Space slot must be in 1..=9"))?;
                let changed = self.switch_to_space(server, Some(target));
                return Ok(ControlEffect::Window(if changed {
                    OperationOutcome::Applied
                } else {
                    OperationOutcome::Unchanged
                }));
            }
            Action::SpaceStep { previous } => {
                if invocation.target.is_some() {
                    return Err(Failure::new(
                        "invalid_params",
                        "space.step does not accept a window target",
                    ));
                }
                if server.session_locked() {
                    return Err(failure(OperationError::Locked));
                }
                self.control_focus_admission(server)?;
                let target = server.step_interactive_space(previous);
                let changed = self.switch_to_space(server, target);
                return Ok(ControlEffect::Window(if changed {
                    OperationOutcome::Applied
                } else {
                    OperationOutcome::Unchanged
                }));
            }
            _ => {}
        }
        self.execute_window_control(server, invocation)
            .map(ControlEffect::Window)
    }

    pub(super) fn prepare_spawn(
        server: &WaylandServer,
        argv: std::sync::Arc<[String]>,
        has_target: bool,
        allow_when_locked: bool,
    ) -> Result<std::sync::Arc<[String]>, Failure> {
        if !allow_when_locked && server.session_locked() {
            return Err(failure(OperationError::Locked));
        }
        if has_target {
            return Err(Failure::new(
                "invalid_params",
                "app.spawn does not accept a window target",
            ));
        }
        Ok(argv)
    }

    pub(super) fn execute_window_control(
        &mut self,
        server: &mut WaylandServer,
        invocation: Invocation,
    ) -> Result<OperationOutcome, Failure> {
        if server.session_locked() {
            return Err(failure(OperationError::Locked));
        }
        // Resolve once, before any operation or asynchronous client handshake.
        let target = if let Some(handle) = invocation
            .target
            .as_deref()
            .filter(|target| *target != "focused")
        {
            let mapping = handle[1..].parse::<u64>().ok();
            Some(
                server
                    .mapped_windows()
                    .find(|window| {
                        window
                            .mapping_order()
                            .is_some_and(|value| Some(value) == mapping)
                    })
                    .ok_or_else(|| failure(OperationError::StaleTarget))?
                    .id()
                    .clone(),
            )
        } else {
            server.keyboard_focus().cloned()
        };
        let Some(target) = target else {
            return if let Action::FocusCycle { previous } = invocation.action {
                self.control_focus_admission(server)?;
                self.cycle_focus(server, None, previous).map_err(failure)
            } else {
                Err(Failure::new(
                    "no_focused_window",
                    "No managed window has keyboard focus",
                ))
            };
        };
        let operation = match invocation.action {
            Action::SnapPicker => return self.request_snap_picker(server, &target),
            Action::ScreenshotWindow {} => {
                if !self.trigger_screenshot_window(server, Some(&target)) {
                    return Err(failure(OperationError::BlockedTarget));
                }
                return Ok(OperationOutcome::Applied);
            }
            Action::Spawn { .. }
            | Action::SpaceSwitch { .. }
            | Action::SpaceStep { .. }
            | Action::Screenshot {}
            | Action::ScreenshotScreen {}
            | Action::SessionQuit {} => {
                unreachable!("non-window actions do not resolve a window target")
            }
            Action::WindowMoveToSpace { slot } => {
                self.control_focus_admission(server)?;
                let dest = server.ensure_interactive_space(slot).ok_or_else(|| {
                    Failure::new("invalid_params", "Space slot must be in 1..=9")
                })?;
                if server.window(&target).is_some_and(|w| w.space() == dest) {
                    return Ok(OperationOutcome::Unchanged);
                }
                if server.move_window_to_space(&target, dest) {
                    return Ok(OperationOutcome::Applied);
                }
                return Err(failure(OperationError::BlockedTarget));
            }
            Action::LayoutCenterColumn {} => {
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::CenterColumn,
                    )
                    .map_err(layout_failure);
            }
            Action::LayoutCycleWidth {} => {
                return self
                    .request_layout(server, &target, super::layout::LayoutOperation::CycleWidth)
                    .map_err(layout_failure);
            }
            Action::LayoutToggleFullWidth {} => {
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::ToggleFullWidth,
                    )
                    .map_err(layout_failure);
            }
            Action::LayoutSetTabbed { enabled } => {
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::Tabbed(Some(enabled)),
                    )
                    .map_err(layout_failure);
            }
            Action::LayoutToggleTabbed {} => {
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::Tabbed(None),
                    )
                    .map_err(layout_failure);
            }
            Action::LayoutMove { direction } => {
                let direction = match direction {
                    Direction::Left => crate::commands::Direction::Left,
                    Direction::Right => crate::commands::Direction::Right,
                    Direction::Up => crate::commands::Direction::Up,
                    Direction::Down => crate::commands::Direction::Down,
                };
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::Move(direction),
                    )
                    .map_err(layout_failure);
            }
            Action::LayoutJoin { direction } => {
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::Join(direction),
                    )
                    .map_err(layout_failure);
            }
            Action::LayoutSplit { direction } => {
                return self
                    .request_layout(
                        server,
                        &target,
                        super::layout::LayoutOperation::Split(direction),
                    )
                    .map_err(layout_failure);
            }

            Action::Focus {} => {
                self.control_focus_admission(server)?;
                WindowOperation::Focus
            }
            Action::Close {} => WindowOperation::Close,
            Action::SetFloating { floating } => {
                return self
                    .request_floating(server, &target, Some(floating))
                    .map_err(layout_failure);
            }
            Action::ToggleFloating {} => {
                return self
                    .request_floating(server, &target, None)
                    .map_err(layout_failure);
            }
            Action::SetAlwaysOnTop { enabled } => WindowOperation::SetAlwaysOnTop(Some(enabled)),
            Action::ToggleAlwaysOnTop {} => WindowOperation::SetAlwaysOnTop(None),
            Action::Move { dx, dy } => {
                return self
                    .move_relative(server, &target, (dx, dy).into())
                    .map_err(failure);
            }
            Action::Resize { dx, dy } => WindowOperation::Resize((dx, dy).into()),
            Action::SetMinimized { minimized } => {
                if minimized
                    && self.switching.is_active()
                    && switching::in_branch(server, server.keyboard_focus(), &target)
                {
                    return Err(failure(OperationError::Busy));
                }
                WindowOperation::SetMinimized(minimized)
            }
            Action::SetMode { mode } => WindowOperation::SetMode(match mode {
                Mode::Normal => WindowModeAction::Restore,
                Mode::Maximized => WindowModeAction::SetMaximized(true),
                Mode::Fullscreen => WindowModeAction::SetFullscreen(true),
            }),
            Action::ToggleFullscreen {} => {
                WindowOperation::SetMode(WindowModeAction::ToggleFullscreen)
            }
            Action::ToggleMaximized {} => {
                WindowOperation::SetMode(WindowModeAction::ToggleMaximize)
            }
            Action::FocusCycle { previous } => {
                self.control_focus_admission(server)?;
                return self
                    .cycle_focus(server, Some(&target), previous)
                    .map_err(failure);
            }
            Action::FocusDirection { direction } => {
                self.control_focus_admission(server)?;
                if server.keyboard_focus_target(&target).as_ref() != Some(&target) {
                    return Err(failure(OperationError::BlockedTarget));
                }
                let direction = match direction {
                    Direction::Left => crate::commands::Direction::Left,
                    Direction::Down => crate::commands::Direction::Down,
                    Direction::Up => crate::commands::Direction::Up,
                    Direction::Right => crate::commands::Direction::Right,
                };
                let Some(target) = self.layout.focus_target(
                    server,
                    self.settings.borrow().layout,
                    &target,
                    direction,
                ) else {
                    return Ok(OperationOutcome::Unchanged);
                };
                return self
                    .request_window(server, &target, WindowOperation::Focus)
                    .map_err(failure);
            }
        };
        self.request_window(server, &target, operation)
            .map_err(failure)
    }

    pub(super) fn request_snap_picker(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
    ) -> Result<OperationOutcome, Failure> {
        self.control_focus_admission(server)?;
        self.snap
            .show(server, target, &self.shortcuts)
            .map_err(failure)
    }

    fn control_focus_admission(&self, server: &WaylandServer) -> Result<(), Failure> {
        if self.switching.is_active() {
            return Err(failure(OperationError::Busy));
        }
        if !server.input_active() {
            return Err(failure(OperationError::Inactive));
        }
        Ok(())
    }

    pub(super) fn request_layout(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        operation: super::layout::LayoutOperation,
    ) -> Result<OperationOutcome, LayoutError> {
        if self.switching.is_active() {
            return Err(OperationError::Busy.into());
        }
        let selected_layout = self.settings.borrow().layout.selected;
        if let super::layout::LayoutOperation::Move(direction) = operation
            && server.window(target).is_some_and(|window| {
                window.tiled_geometry().is_none()
                    && (selected_layout == crate::config::LayoutKind::Floating
                        || window.has_floating_override())
            })
        {
            let result = self.snap.keyboard_snap(
                server,
                target,
                direction,
                &mut self.recovery,
                &self.shortcuts,
            );
            log::info!(target: "afar::layout", "Floating snap operation target={target:?} direction={direction:?} result={result:?}");
            return result;
        }
        let settings = self.settings.borrow();
        let result = self.layout.operation(
            server,
            settings.layout,
            &settings.width_presets,
            target,
            operation,
        );
        log::info!(target: "afar::layout", "Layout operation target={target:?} operation={operation:?} result={result:?}");
        if let Ok(outcome) = result
            && outcome != OperationOutcome::Unchanged
        {
            self.initial_rules.settle(server, target);
        }
        result
    }

    pub(super) fn request_floating(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        enabled: Option<bool>,
    ) -> Result<OperationOutcome, LayoutError> {
        if self.switching.is_active() {
            return Err(OperationError::Busy.into());
        }
        let window = server
            .window(target)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        let enabled =
            enabled.unwrap_or(!(window.has_floating_override() || window.is_constraint_floating()));
        if let Some(outcome) = super::layout::floating_admission(server, target, enabled)? {
            return Ok(outcome);
        }
        let user_size = window.floating_user_size();
        let natural_size = window.floating_natural_size();
        let geometry = if enabled {
            let area =
                window_work_area(&server.layout_view(), window).ok_or(OperationError::NoOutput)?;
            let settings = self.settings.borrow();
            let configured = settings
                .matching_window_rule(window.app_id().as_deref(), window.title().as_deref())
                .and_then(|rule| rule.floating_size);
            Some(floating_geometry(window, area, configured, None))
        } else {
            None
        };
        let result =
            self.layout
                .set_floating(server, self.settings.borrow().layout, target, geometry);
        log::info!(target: "afar::layout", "Floating request target={target:?} enabled={enabled} user_size={user_size:?} natural_size={natural_size:?} geometry={geometry:?} result={result:?}");
        let outcome = result?;
        self.initial_rules.settle(server, target);
        if outcome != OperationOutcome::Unchanged && !self.recovery.contains(target) {
            self.recovery.push(target.clone());
        }
        Ok(outcome)
    }

    pub(super) fn request_window(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        operation: WindowOperation,
    ) -> Result<OperationOutcome, OperationError> {
        if let WindowOperation::Resize(delta) = operation
            && server
                .window(target)
                .is_some_and(|window| window.tiled_geometry().is_some())
        {
            let outcome = self.layout.resize_by(
                server,
                self.settings.borrow().layout,
                target,
                delta,
            )?;
            if outcome != OperationOutcome::Unchanged {
                self.initial_rules.settle(server, target);
            }
            return Ok(outcome);
        }
        let outcome = server.execute_window_operation(target, operation)?;
        if outcome != OperationOutcome::Unchanged
            && matches!(
                operation,
                WindowOperation::Resize(_) | WindowOperation::Move(_) | WindowOperation::SetMode(_)
            )
        {
            self.initial_rules.settle(server, target);
        }
        if outcome != OperationOutcome::Unchanged
            && matches!(
                operation,
                WindowOperation::Resize(_) | WindowOperation::SetMode(_)
            )
            && !self.recovery.contains(target)
        {
            self.recovery.push(target.clone());
        }
        Ok(outcome)
    }

    pub(super) fn move_relative(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        delta: Point<i32, Logical>,
    ) -> Result<OperationOutcome, OperationError> {
        let window = server
            .window(target)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        let current = window.location().ok_or(OperationError::BlockedTarget)?;
        let geometry = window.geometry().unwrap();
        let position = if delta == (0, 0).into() {
            current
        } else {
            let bounds =
                window_work_area(&server.layout_view(), window).ok_or(OperationError::NoOutput)?;
            reachable_position(
                bounds,
                geometry.size,
                (
                    i64::from(current.x) + i64::from(delta.x),
                    i64::from(current.y) + i64::from(delta.y),
                )
                    .into(),
            )
        };
        self.request_window(server, target, WindowOperation::Move(position))
    }

    pub(super) fn center_window(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
    ) -> Result<OperationOutcome, OperationError> {
        let window = server
            .window(target)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        if window.tiled_geometry().is_some()
            || window.mode() != afar_core::wayland::WindowMode::Normal
        {
            return Err(OperationError::BlockedTarget);
        }
        let geometry = window.geometry().ok_or(OperationError::BlockedTarget)?;
        let bounds =
            window_work_area(&server.layout_view(), window).ok_or(OperationError::NoOutput)?;
        let position = reachable_position(
            bounds,
            geometry.size,
            (
                i64::from(bounds.loc.x) + (i64::from(bounds.size.w) - i64::from(geometry.size.w)) / 2,
                i64::from(bounds.loc.y) + (i64::from(bounds.size.h) - i64::from(geometry.size.h)) / 2,
            )
                .into(),
        );
        self.request_window(server, target, WindowOperation::Move(position))
    }

    pub(super) fn cycle_focus(
        &mut self,
        server: &mut WaylandServer,
        origin: Option<&WindowId>,
        previous: bool,
    ) -> Result<OperationOutcome, OperationError> {
        let active = server.active_space();
        let index = origin
            .map(|origin| {
                server
                    .mapped_windows()
                    .position(|window| {
                        window.id() == origin
                            && window.space() == active
                            && window.location().is_some()
                    })
                    .ok_or(OperationError::StaleTarget)
            })
            .transpose()?;
        let count = server.mapped_windows().len();
        for step in usize::from(index.is_some())..count {
            let next = match (index, previous) {
                (Some(index), true) => (index + count - step) % count,
                (Some(index), false) => (index + step) % count,
                (None, true) => count - 1 - step,
                (None, false) => step,
            };
            let window = server.mapped_windows().nth(next).unwrap();
            if window.space() != active || window.location().is_none() {
                continue;
            }
            let target = window.id().clone();
            let resolved = server.keyboard_focus_target(&target);
            if (resolved.is_none()
                && !server
                    .window(&target)
                    .is_some_and(|window| window.is_minimized()))
                || origin.is_some_and(|origin| resolved.as_ref() == Some(origin))
            {
                continue;
            }
            return self.request_window(server, &target, WindowOperation::Focus);
        }
        Ok(OperationOutcome::Unchanged)
    }
}

const CURSOR_PLACEMENT_OFFSET: i64 = 12;

fn cursor_anchored_location(
    area: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    cursor: Point<f64, Logical>,
) -> Point<i64, Logical> {
    let axis = |coord: i64, extent: i32, area_min: i32, area_extent: i32| {
        let extent = i64::from(extent);
        let min = i64::from(area_min);
        let max = min + i64::from(area_extent);
        let after = coord + CURSOR_PLACEMENT_OFFSET;
        if after >= min && after + extent <= max {
            return after;
        }
        let before = coord - CURSOR_PLACEMENT_OFFSET - extent;
        if before >= min && before + extent <= max {
            return before;
        }
        if (max - coord) >= (coord - min) {
            after
        } else {
            before
        }
    };
    (
        axis(cursor.x.round() as i64, size.w, area.loc.x, area.size.w),
        axis(cursor.y.round() as i64, size.h, area.loc.y, area.size.h),
    )
        .into()
}

pub(super) fn floating_geometry(
    window: &Window,
    area: Rectangle<i32, Logical>,
    configured: Option<Size<i32, Logical>>,
    cursor_anchor: Option<Point<f64, Logical>>,
) -> Rectangle<i32, Logical> {
    let natural = window.floating_natural_size().or_else(|| {
        window
            .location()
            .is_none()
            .then(|| window.geometry().map(|geometry| geometry.size))
            .flatten()
    });
    let prefers_natural = window
        .floating_natural_size()
        .or_else(|| window.geometry().map(|geometry| geometry.size));
    let size = window
        .floating_user_size()
        .or(configured)
        .or_else(|| window.prefers_floating().then_some(prefers_natural).flatten())
        .unwrap_or_else(|| initial_floating_size(natural, area.size));
    let size = window
        .size_constraints()
        .constrain((size.w.min(area.size.w), size.h.min(area.size.h)).into());
    let location = if let Some(restore) = window.floating_restore_location() {
        (i64::from(restore.x), i64::from(restore.y)).into()
    } else if let Some(cursor) = cursor_anchor {
        cursor_anchored_location(area, size, cursor)
    } else if let Some(requested) = window.x11_requested_location() {
        (i64::from(requested.x), i64::from(requested.y)).into()
    } else {
        (
            i64::from(area.loc.x) + (i64::from(area.size.w) - i64::from(size.w)) / 2,
            i64::from(area.loc.y) + (i64::from(area.size.h) - i64::from(size.h)) / 2,
        )
            .into()
    };
    Rectangle::new(reachable_position(area, size, location), size)
}

fn floating_fraction(area: Size<i32, Logical>) -> Size<i32, Logical> {
    Size::from((
        (i64::from(area.w) * 7 / 10).max(1) as i32,
        (i64::from(area.h) * 7 / 10).max(1) as i32,
    ))
}

fn initial_floating_size(
    natural: Option<Size<i32, Logical>>,
    area: Size<i32, Logical>,
) -> Size<i32, Logical> {
    let bounds = floating_fraction(area);
    let max_area = i64::from(bounds.w) * i64::from(bounds.h);
    natural
        .filter(|size| {
            size.w <= area.w
                && size.h <= area.h
                && (size.w <= bounds.w || size.h <= bounds.h)
                && i64::from(size.w) * i64::from(size.h) <= max_area
        })
        .unwrap_or(bounds)
}
