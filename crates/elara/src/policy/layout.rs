use std::collections::{HashMap, HashSet};

use elara_core::wayland::{
    LayoutError, LayoutView, OperationError, OperationOutcome, WaylandServer, Window, WindowId,
    WindowMapping, WindowMode, WindowPlacement,
};
use smithay::utils::{Logical, Rectangle};

use crate::{
    commands::Direction,
    config::{Layout, LayoutKind},
};

mod resize;
mod scrolling;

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
    Join(elara_control::HorizontalDirection),
    Split(elara_control::HorizontalDirection),
    ToggleFullWidth,
    CycleWidth,
    CenterColumn,
}

#[derive(Default)]
pub(super) struct Arrangement {
    order: Vec<WindowMapping>,
    adjustments: resize::Adjustments,
    resize: Option<resize::Session>,
    scrolling: scrolling::Scrolling,
}

impl Arrangement {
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
        movement: &elara_core::wayland::WindowMove,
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
            return self
                .scrolling
                .operation(server, layout, width_presets, source, operation);
        }
        if server.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if !server.input_active() {
            return Err(OperationError::Inactive.into());
        }
        if server.output_work_area().is_none() {
            return Err(OperationError::NoOutput.into());
        }
        if server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed() {
            return Err(OperationError::Busy.into());
        }
        let window = server
            .window(source)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        if window.is_changing_mode() {
            return Err(OperationError::Busy.into());
        }
        if window.tiled_geometry().is_none() || window.mode() != WindowMode::Normal {
            return Err(OperationError::Unsupported.into());
        }
        if window.is_minimized() || server.keyboard_focus_target(source).as_ref() != Some(source) {
            return Err(OperationError::BlockedTarget.into());
        }
        let LayoutOperation::Move(direction) = operation else {
            return Err(OperationError::Unsupported.into());
        };
        let Some(target) = super::navigation::tiled_target(server, source, direction) else {
            return Ok(OperationOutcome::Unchanged);
        };
        if server
            .mapped_windows()
            .any(|window| window.tiled_geometry().is_some() && window.is_changing_mode())
        {
            return Err(OperationError::Busy.into());
        }
        if server.window(&target).unwrap().mode() != WindowMode::Normal {
            return Err(OperationError::Unsupported.into());
        }
        if self.swap(server, layout, source, &target) {
            Ok(OperationOutcome::Applied)
        } else {
            Err(LayoutError::ConstraintConflict)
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

    fn refresh(&mut self, server: &WaylandServer) {
        self.adjustments.retain(server);
        self.order.retain(|mapping| {
            server
                .window(mapping.id())
                .and_then(Window::mapping)
                .as_ref()
                == Some(mapping)
        });
        let mut present: HashSet<_> = self.order.iter().cloned().collect();
        for window in server.mapped_windows() {
            let mapping = window.mapping().unwrap();
            if present.insert(mapping.clone()) {
                self.order.push(mapping);
            }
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
            return match self.scrolling.apply(server, layout, None, None, strict) {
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
        self.refresh(server);
        let progress = apply(
            server,
            self.adjustments.effective(layout),
            &self.order,
            &self.adjustments.weights,
            strict,
        );
        if progress == Progress::Applied {
            self.scrolling.clear_center();
            self.adjustments.configuration_applied(layout);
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
            return self
                .scrolling
                .apply(server, layout, Some((target, geometry)), None, false)
                .map(|applied| applied.outcome);
        }
        self.refresh(server);
        set_floating(
            server,
            self.adjustments.effective(layout),
            &self.order,
            &self.adjustments.weights,
            target,
            geometry,
        )
    }

    pub(super) fn swap(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        source: &WindowId,
        target: &WindowId,
    ) -> bool {
        if layout.selected == LayoutKind::Scrolling {
            return self.scrolling.swap(server, layout, source, target);
        }
        if server.session_locked()
            || !server.input_active()
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
        {
            return false;
        }
        self.refresh(server);
        let eligible = |id: &WindowId| {
            server.window(id).is_some_and(|window| {
                window.tiled_geometry().is_some()
                    && !window.is_minimized()
                    && window.mode() == WindowMode::Normal
                    && !window.is_changing_mode()
            })
        };
        if source == target || !eligible(source) || !eligible(target) {
            return false;
        }
        let a = self
            .order
            .iter()
            .position(|mapping| mapping.id() == source)
            .unwrap();
        let b = self
            .order
            .iter()
            .position(|mapping| mapping.id() == target)
            .unwrap();
        let layout = self.adjustments.effective(layout);
        let mut order = self.order.clone();
        let mut weights = self.adjustments.weights.clone();
        let source_weight = weights.get(&order[a]).copied().unwrap_or(1.);
        let target_weight = weights.get(&order[b]).copied().unwrap_or(1.);
        weights.insert(order[a].clone(), target_weight);
        weights.insert(order[b].clone(), source_weight);
        order.swap(a, b);
        let mut conflicts = Vec::new();
        let mut waiting = false;
        let result = server.arrange_windows(|view| {
            let placements = plan(view, layout, &order, &weights, None, &mut conflicts).unwrap();
            waiting = view
                .windows()
                .any(|window| window.tiled_geometry().is_some() && window.is_changing_mode());
            if conflicts.is_empty() && !waiting {
                placements
            } else {
                Vec::new()
            }
        });
        if super::accepted_layout(result) && conflicts.is_empty() && !waiting {
            self.order = order;
            self.adjustments.weights = weights;
            true
        } else {
            false
        }
    }
}

fn apply(
    server: &mut WaylandServer,
    layout: Layout,
    order: &[WindowMapping],
    weights: &HashMap<WindowMapping, f64>,
    strict: bool,
) -> Progress {
    if server.session_locked()
        || server.window_interacting()
        || server.pointer_grabbed()
        || server.touch_grabbed()
    {
        return Progress::Input;
    }
    let mut waiting = false;
    let mut conflicts = Vec::new();
    let result = server.arrange_windows(|view| {
        let mut placements = plan(view, layout, order, weights, None, &mut conflicts)
            .expect("automatic planning has no forced insertion");
        waiting = defer_mode_transitions(view, &mut placements);
        if strict && waiting {
            Vec::new()
        } else {
            placements
        }
    });
    match result {
        Ok(outcome) => {
            if outcome != OperationOutcome::Unchanged
                && layout.selected != LayoutKind::Floating
                && server
                    .output_work_area()
                    .is_some_and(|area| layout.area(area).is_none())
            {
                log::warn!("No layout area remains after padding; windows retained as floating");
            }
            for mapping in conflicts {
                log::warn!(
                    "Window w{mapping} cannot fit the master-stack arrangement; retained as floating"
                );
            }
            if waiting {
                Progress::Commit
            } else {
                Progress::Applied
            }
        }
        Err(LayoutError::Operation(OperationError::Busy | OperationError::Locked)) => {
            Progress::Input
        }
        Err(error) => panic!("Invalid built-in layout proposal: {error}"),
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

fn set_floating(
    server: &mut WaylandServer,
    layout: Layout,
    order: &[WindowMapping],
    weights: &HashMap<WindowMapping, f64>,
    target: &WindowId,
    geometry: Option<Rectangle<i32, Logical>>,
) -> Result<OperationOutcome, LayoutError> {
    let mut rejected = None;
    let mut conflicts = Vec::new();
    let outcome = server.arrange_windows(|view| {
        match plan(
            view,
            layout,
            order,
            weights,
            Some((target, geometry)),
            &mut conflicts,
        ) {
            Ok(placements) => placements,
            Err(error) => {
                rejected = Some(error);
                Vec::new()
            }
        }
    })?;
    if let Some(error) = rejected {
        return Err(error);
    }
    for mapping in conflicts {
        log::warn!(
            "Window w{mapping} cannot fit the master-stack arrangement; retained as floating"
        );
    }
    Ok(outcome)
}

fn plan(
    view: &LayoutView<'_>,
    layout: Layout,
    order: &[WindowMapping],
    weights: &HashMap<WindowMapping, f64>,
    request: Option<(&WindowId, Option<Rectangle<i32, Logical>>)>,
    conflicts: &mut Vec<u64>,
) -> Result<Vec<WindowPlacement>, LayoutError> {
    let mut placements: Vec<_> = view
        .windows()
        .filter(|window| {
            request.is_none_or(|(target, _)| window.id() != target)
                && ((layout.selected == LayoutKind::Floating
                    && (window.tiled_geometry().is_some() || window.is_constraint_floating()))
                    || (window.tiled_geometry().is_some() && window.parent().is_some()))
        })
        .map(|window| WindowPlacement::RestoreFloating {
            target: window.mapping().unwrap(),
        })
        .collect();
    if let Some((target, Some(geometry))) = request {
        placements.push(WindowPlacement::FloatingOverride {
            target: view.window(target).unwrap().mapping().unwrap(),
            geometry: Some(geometry),
        });
    }
    if layout.selected == LayoutKind::Floating {
        if let Some((target, None)) = request {
            placements.push(WindowPlacement::FloatingOverride {
                target: view.window(target).unwrap().mapping().unwrap(),
                geometry: None,
            });
        }
        return Ok(placements);
    }
    let Some(work_area) = view
        .work_area()
        .filter(|area| area.size.w > 0 && area.size.h > 0)
    else {
        return if request.is_some_and(|(_, geometry)| geometry.is_none()) {
            Err(OperationError::NoOutput.into())
        } else {
            Ok(placements)
        };
    };
    let Some(area) = layout.area(work_area) else {
        if request.is_some_and(|(_, geometry)| geometry.is_none()) {
            return Err(LayoutError::ConstraintConflict);
        }
        placements.extend(without_layout_area(view, request.map(|(target, _)| target)));
        return Ok(placements);
    };
    let mut eligible: Vec<_> = view
        .windows()
        .filter(|window| {
            window.location().is_some()
                && window.parent().is_none()
                && !window.is_minimized()
                && !request
                    .filter(|(target, _)| window.id() == *target)
                    .map_or(window.has_floating_override(), |(_, geometry)| {
                        geometry.is_some()
                    })
                && (request
                    .is_some_and(|(target, geometry)| window.id() == target && geometry.is_none())
                    || !window.is_constraint_floating())
        })
        .collect();
    let ranks: HashMap<_, _> = order
        .iter()
        .enumerate()
        .map(|(index, mapping)| (mapping.id(), index))
        .collect();
    let rank = |window: &Window| ranks[window.id()];
    eligible.sort_by_key(|window| rank(window));
    let mut windows: Vec<_> = eligible
        .iter()
        .copied()
        .filter(|window| window.tiled_geometry().is_some())
        .collect();
    let mut geometry = loop {
        match fit(area, layout, &windows, weights) {
            Ok(slots) => break slots,
            Err(index) => {
                // Output or committed constraints can invalidate an old slot.
                // Release the affected member rather than retain an unreachable tile.
                let window = windows.remove(index.unwrap_or(windows.len() - 1));
                if request
                    .is_some_and(|(target, geometry)| target == window.id() && geometry.is_none())
                {
                    return Err(LayoutError::ConstraintConflict);
                }
                conflicts.push(window.mapping_order().unwrap());
                placements.push(WindowPlacement::ConstraintFloating {
                    target: window.mapping().unwrap(),
                });
            }
        }
    };
    for candidate in eligible
        .into_iter()
        .filter(|window| window.tiled_geometry().is_none())
    {
        let index = windows.partition_point(|window| rank(window) < rank(candidate));
        windows.insert(index, candidate);
        match fit(area, layout, &windows, weights) {
            Ok(slots) => geometry = slots,
            Err(_) => {
                if request.is_some_and(|(target, geometry)| {
                    target == candidate.id() && geometry.is_none()
                }) {
                    return Err(LayoutError::ConstraintConflict);
                }
                windows.remove(index);
                conflicts.push(candidate.mapping_order().unwrap());
                placements.push(WindowPlacement::ConstraintFloating {
                    target: candidate.mapping().unwrap(),
                });
            }
        }
    }
    for (window, geometry) in windows.iter().zip(geometry) {
        // A newly mapped maximized/fullscreen client has no established
        // floating size yet. Reserve its order and join after restoration.
        let joining =
            request.is_some_and(|(target, geometry)| target == window.id() && geometry.is_none());
        if (joining
            || window.tiled_geometry() != Some(geometry)
            || (window.mode() == WindowMode::Normal && window.location() != Some(geometry.loc)))
            && (window.tiled_geometry().is_some()
                || (window.mode() == WindowMode::Normal && !window.is_changing_mode()))
        {
            placements.push(if joining {
                WindowPlacement::JoinTiled {
                    target: window.mapping().unwrap(),
                    geometry,
                }
            } else {
                WindowPlacement::Tiled {
                    target: window.mapping().unwrap(),
                    geometry,
                }
            });
        }
    }
    if let Some((target, None)) = request
        && !placements.iter().any(|placement| matches!(placement, WindowPlacement::JoinTiled { target: mapping, .. } if mapping.id() == target))
    {
        placements.push(WindowPlacement::FloatingOverride { target: view.window(target).unwrap().mapping().unwrap(), geometry: None });
    }
    Ok(placements)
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

fn fit(
    area: Rectangle<i32, Logical>,
    layout: Layout,
    windows: &[&Window],
    weights: &HashMap<WindowMapping, f64>,
) -> Result<Vec<Rectangle<i32, Logical>>, Option<usize>> {
    if windows.is_empty() {
        return Ok(Vec::new());
    }
    let slots = slots(area, layout, windows, weights).ok_or(None)?;
    if let Some(index) = windows
        .iter()
        .zip(&slots)
        .position(|(window, slot)| window.size_constraints().constrain(slot.size) != slot.size)
    {
        return Err(Some(index));
    }
    Ok(slots)
}

fn slots(
    area: Rectangle<i32, Logical>,
    layout: Layout,
    windows: &[&Window],
    weights: &HashMap<WindowMapping, f64>,
) -> Option<Vec<Rectangle<i32, Logical>>> {
    let count = windows.len();
    if count == 1 {
        return Some(vec![area]);
    }
    let rows = i64::try_from(count - 1).ok()?;
    let gap = i64::from(layout.gap);
    let width = i64::from(area.size.w) - gap;
    let height = i64::from(area.size.h) - gap.checked_mul(rows - 1)?;
    if width < 2 || height < rows {
        return None;
    }
    let master = ((width as f64 * layout.master_ratio).floor() as i64).clamp(1, width - 1);
    let stack_x = i32::try_from(i64::from(area.loc.x) + master + gap).ok()?;
    let mut result = Vec::with_capacity(count);
    result.push(Rectangle::new(
        area.loc,
        (master as i32, area.size.h).into(),
    ));
    let mut y = i64::from(area.loc.y);
    let row_weights: Vec<_> = windows[1..]
        .iter()
        .map(|window| {
            weights
                .get(&window.mapping().unwrap())
                .copied()
                .unwrap_or(1.)
        })
        .collect();
    let sum: f64 = row_weights.iter().sum();
    let equal = row_weights.iter().all(|weight| *weight == row_weights[0]);
    let mut remaining = height;
    for row in 0..rows {
        let size = if equal {
            height / rows + i64::from(row < height % rows)
        } else if row == rows - 1 {
            remaining
        } else {
            ((height as f64 * row_weights[row as usize] / sum).round() as i64)
                .clamp(1, remaining - (rows - row - 1))
        };
        remaining -= size;
        result.push(Rectangle::new(
            (stack_x, i32::try_from(y).ok()?).into(),
            ((width - master) as i32, size as i32).into(),
        ));
        y += size + gap;
    }
    Some(result)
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
