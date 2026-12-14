use afar_core::wayland::{
    LayoutError, LayoutView, OperationError, OperationOutcome, WaylandServer, Window, WindowId,
    WindowMapping, WindowMode, WindowPlacement,
};
use smithay::utils::{Logical, Point, Rectangle};

use crate::{
    commands::Direction,
    config::{Layout, LayoutKind},
};

mod master_stack;
mod scrolling;

fn swap_direction(direction: Direction) -> Point<i32, Logical> {
    match direction {
        Direction::Left => (-1, 0),
        Direction::Right => (1, 0),
        Direction::Up => (0, -1),
        Direction::Down => (0, 1),
    }
    .into()
}

impl Layout {
    pub(super) fn area(
        self,
        work_area: Rectangle<i32, Logical>,
    ) -> Option<Rectangle<i32, Logical>> {
        let width = work_area
            .size
            .w
            .checked_sub(self.padding.left)?
            .checked_sub(self.padding.right)?;
        let height = work_area
            .size
            .h
            .checked_sub(self.padding.top)?
            .checked_sub(self.padding.bottom)?;
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(Rectangle::new(
            (
                work_area.loc.x.checked_add(self.padding.left)?,
                work_area.loc.y.checked_add(self.padding.top)?,
            )
                .into(),
            (width, height).into(),
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Progress {
    Applied,
    Input,
    Commit,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum LayoutOperation {
    Move(Direction),
    Join(afar_control::HorizontalDirection),
    Split(afar_control::HorizontalDirection),
    ToggleFullWidth,
    Tabbed(Option<bool>),
    CycleWidth,
    CenterColumn,
}

#[derive(Default)]
pub(super) struct Arrangement {
    master_stack: master_stack::MasterStacks,
    scrolling: scrolling::Scrollings,
}

impl Arrangement {
    pub(super) fn set_tabbed_rules(
        &mut self,
        rules: std::rc::Rc<[(crate::config::WindowMatch, bool)]>,
    ) {
        self.scrolling.tabbed_rules = rules;
    }

    pub(super) fn update_edge_scroll(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        timer: &mut super::edge_scroll::EdgeScroll,
    ) -> std::io::Result<bool> {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling.update_edge_scroll(server, layout, timer)
        } else {
            timer.step(None)?;
            Ok(self.scrolling.restore_pan())
        }
    }

    pub(super) fn step_scrolling_drag(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        direction: crate::commands::Direction,
    ) -> bool {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling.step_drag(server, layout, direction)
        } else {
            false
        }
    }

    pub(super) fn update_drop_preview(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        force: bool,
    ) -> bool {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling.update_drop_preview(server, layout, force)
        } else {
            server.set_window_move_preview(None)
        }
    }

    pub(super) fn drop_window(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        movement: &afar_core::wayland::WindowMove,
    ) -> Result<OperationOutcome, LayoutError> {
        self.scrolling.drop_window(server, layout, movement)
    }

    pub(super) fn initialize_widths(
        &mut self,
        server: &WaylandServer,
        widths: &[(WindowMapping, f64)],
    ) {
        self.scrolling.initialize_widths(server, widths);
    }

    pub(super) fn operation(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        width_presets: &[f64],
        source: &WindowId,
        operation: LayoutOperation,
    ) -> Result<OperationOutcome, LayoutError> {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling
                .operation(server, layout, width_presets, source, operation)
        } else {
            self.master_stack
                .operation(server, layout, source, operation)
        }
    }

    pub(super) fn focus_target(
        &mut self,
        server: &WaylandServer,
        layout: Layout,
        source: &WindowId,
        direction: Direction,
    ) -> Option<WindowId> {
        if server.keyboard_focus_target(source).as_ref() != Some(source) {
            return None;
        }
        if layout.selected == LayoutKind::Scrolling
            && server
                .window(source)
                .is_some_and(|window| window.tiled_geometry().is_some())
        {
            self.scrolling.focus_target(server, source, direction)
        } else {
            super::navigation::target(server, source, direction)
        }
    }

    pub(super) fn focus_changed(&self, server: &WaylandServer) -> bool {
        self.scrolling.focus_changed(server)
    }

    pub(super) fn apply(&mut self, server: &mut WaylandServer, layout: Layout) -> Progress {
        self.apply_inner(server, layout, false)
    }

    pub(super) fn configure(&mut self, server: &mut WaylandServer, layout: Layout) -> Progress {
        self.apply_inner(server, layout, true)
    }

    fn apply_inner(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        strict: bool,
    ) -> Progress {
        if layout.selected == LayoutKind::Scrolling {
            return match self.scrolling.apply(server, layout, None, strict) {
                Ok(applied) => {
                    if applied.waiting {
                        Progress::Commit
                    } else {
                        Progress::Applied
                    }
                }
                Err(LayoutError::Operation(OperationError::Busy | OperationError::Locked)) => {
                    Progress::Input
                }
                Err(error) => panic!("Invalid scrolling proposal: {error}"),
            };
        }
        let progress = self.master_stack.apply(server, layout, strict);
        if progress == Progress::Applied {
            self.scrolling.clear_center();
            server.clear_window_tabs();
        }
        progress
    }

    pub(super) fn set_floating(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowId,
        geometry: Option<Rectangle<i32, Logical>>,
    ) -> Result<OperationOutcome, LayoutError> {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling
                .apply(server, layout, Some((target, geometry)), false)
                .map(|applied| applied.outcome)
        } else {
            self.master_stack
                .set_floating(server, layout, target, geometry)
        }
    }

    pub(super) fn swap(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        source: &WindowId,
        target: &WindowId,
    ) -> bool {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling.swap(server, layout, source, target)
        } else {
            self.master_stack.swap(server, layout, source, target)
        }
    }

    pub(super) fn resize_by(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowId,
        delta: smithay::utils::Point<i32, Logical>,
    ) -> Result<OperationOutcome, OperationError> {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling.resize_by(server, layout, target, delta)
        } else {
            self.master_stack.resize_by(server, layout, target, delta)
        }
    }

    pub(super) fn update_resize(&mut self, server: &mut WaylandServer, layout: Layout) -> bool {
        if layout.selected == LayoutKind::Scrolling {
            self.scrolling.update_resize(server, layout)
        } else {
            self.master_stack.update_resize(server, layout)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn initial_configure_size(
        &self,
        server: &WaylandServer,
        layout: Layout,
        window: &Window,
        space: Option<afar_core::wayland::SpaceId>,
        output: &smithay::output::WeakOutput,
        column_width: Option<f64>,
        extra_pending: usize,
    ) -> Option<smithay::utils::Size<i32, Logical>> {
        match layout.selected {
            LayoutKind::Floating => None,
            LayoutKind::Scrolling => self
                .scrolling
                .initial_configure_size(server, layout, window, output, column_width),
            LayoutKind::MasterStack => self
                .master_stack
                .initial_configure_size(server, layout, window, space, output, extra_pending),
        }
    }
}

// A client's outstanding mode configure owns its geometry until it commits.
// Keep that placement intact while applying independent windows in the batch.
fn defer_mode_transitions(view: &LayoutView<'_>, placements: &mut Vec<WindowPlacement>) -> bool {
    let mut waiting = false;
    placements.retain(|placement| {
        let deferred = match placement {
            WindowPlacement::Tiled { target, .. }
            | WindowPlacement::Scrolling { target, .. }
            | WindowPlacement::JoinTiled { target, .. }
            | WindowPlacement::FloatingOverride { target, .. }
            | WindowPlacement::RestoreFloating { target }
            | WindowPlacement::ConstraintFloating { target } => {
                view.window(target.id()).is_some_and(|window| {
                    window.tiled_geometry().is_some() && window.is_changing_mode()
                })
            }
            WindowPlacement::Floating { .. } | WindowPlacement::RecoverFloating { .. } => false,
        };
        waiting |= deferred;
        !deferred
    });
    waiting
}

fn without_layout_area(view: &LayoutView<'_>, excluded: Option<&WindowId>) -> Vec<WindowPlacement> {
    view.windows()
        .filter(|window| {
            window.parent().is_none()
                && window.location().is_some()
                && !window.is_minimized()
                && !window.has_floating_override()
                && !window.is_constraint_floating()
                && excluded != Some(window.id())
        })
        .map(|window| WindowPlacement::ConstraintFloating {
            target: window.mapping().unwrap(),
        })
        .collect()
}

pub(super) fn floating_admission(
    server: &WaylandServer,
    target: &WindowId,
    enabled: bool,
) -> Result<Option<OperationOutcome>, LayoutError> {
    if server.session_locked() {
        return Err(OperationError::Locked.into());
    }
    let window = server
        .window(target)
        .filter(|window| window.is_mapped())
        .ok_or(OperationError::StaleTarget)?;
    if window.parent().is_some() {
        return Err(OperationError::Unsupported.into());
    }
    if window.location().is_none() {
        return Err(OperationError::BlockedTarget.into());
    }
    if window.has_floating_override() == enabled && (enabled || !window.is_constraint_floating()) {
        return Ok(Some(OperationOutcome::Unchanged));
    }
    if server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed() {
        return Err(OperationError::Busy.into());
    }
    Ok(None)
}
