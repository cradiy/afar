use std::collections::HashMap;

use elara_core::wayland::{WindowLayoutResize, WindowMapping};
use smithay::utils::{Logical, Rectangle, Serial, Size};

use super::*;

#[derive(Default)]
pub(super) struct Scrolling {
    offset: i64,
    focused: Option<WindowMapping>,
    configured_width: Option<f64>,
    widths: HashMap<WindowMapping, i32>,
    heights: HashMap<WindowMapping, i32>,
    resizing: Option<Resize>,
}

struct Resize {
    serial: Serial,
    widths: HashMap<WindowMapping, i32>,
    heights: HashMap<WindowMapping, i32>,
    delta: Option<smithay::utils::Point<f64, Logical>>,
}

struct Projection {
    placements: Vec<WindowPlacement>,
    offset: i64,
    waiting: bool,
}

impl Scrolling {
    pub(super) fn focus_changed(&self, server: &WaylandServer) -> bool {
        self.focused != focused_mapping(server)
    }

    fn retain(&mut self, server: &WaylandServer) {
        let live = |mapping: &WindowMapping| {
            server
                .window(mapping.id())
                .and_then(Window::mapping)
                .as_ref()
                == Some(mapping)
        };
        self.widths.retain(|mapping, _| live(mapping));
        self.heights.retain(|mapping, _| live(mapping));
    }

    pub(super) fn apply(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        order: &[WindowMapping],
        request: Option<(&WindowId, bool)>,
        resize: Option<&WindowLayoutResize>,
    ) -> Result<OperationOutcome, LayoutError> {
        if server.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if resize.is_none()
            && (server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed())
        {
            return Err(OperationError::Busy.into());
        }
        self.retain(server);
        let focus = server.keyboard_focus().cloned();
        let mut projection = None;
        let mut error = None;
        let propose = |view: &LayoutView<'_>| match self.project(
            view,
            layout,
            order,
            focus.as_ref(),
            request,
        ) {
            Ok(plan) => {
                let placements = if plan.waiting {
                    Vec::new()
                } else {
                    plan.placements
                };
                projection = Some((plan.offset, plan.waiting));
                placements
            }
            Err(failure) => {
                error = Some(failure);
                Vec::new()
            }
        };
        let outcome = if let Some(resize) = resize {
            server.arrange_layout_resize(resize, propose)
        } else {
            server.arrange_windows(propose)
        }?;
        if let Some(error) = error {
            return Err(error);
        }
        if let Some((offset, waiting)) = projection {
            if waiting {
                return Err(OperationError::Busy.into());
            }
            let focused = focused_mapping(server);
            if focused != self.focused {
                log::info!(target: "elara::layout", "Scrolling focus={focused:?} viewport_offset={offset}");
            }
            self.offset = offset;
            self.focused = focused;
            if self
                .configured_width
                .is_some_and(|previous| previous != layout.column_width)
            {
                self.widths.clear();
            }
            self.configured_width = Some(layout.column_width);
        }
        Ok(outcome)
    }

    fn project(
        &self,
        view: &LayoutView<'_>,
        layout: Layout,
        order: &[WindowMapping],
        focus: Option<&WindowId>,
        request: Option<(&WindowId, bool)>,
    ) -> Result<Projection, LayoutError> {
        let mut placements = Vec::new();
        for window in view
            .windows()
            .filter(|window| window.parent().is_some() && window.tiled_geometry().is_some())
        {
            placements.push(WindowPlacement::RestoreFloating {
                target: window.mapping().unwrap(),
            });
        }
        if let Some((target, true)) = request {
            placements.push(WindowPlacement::FloatingOverride {
                target: view.window(target).unwrap().mapping().unwrap(),
                enabled: true,
            });
        }
        let Some(area) = view.work_area() else {
            if request.is_some_and(|(_, enabled)| !enabled) {
                return Err(OperationError::NoOutput.into());
            }
            return Ok(Projection {
                placements,
                offset: self.offset,
                waiting: false,
            });
        };
        let mut columns = Vec::new();
        let output = view.output_area().unwrap();
        let mut x = 0i64;
        let base = (f64::from(area.size.w.saturating_sub(layout.column_gap).max(1))
            * layout.column_width)
            .round()
            .max(1.) as i32;
        for mapping in order {
            let Some(window) = view.window(mapping.id()).filter(|window| {
                window.mapping().as_ref() == Some(mapping)
                    && window.location().is_some()
                    && window.parent().is_none()
                    && !window.is_minimized()
                    && !request
                        .filter(|(target, _)| *target == window.id())
                        .map_or(window.has_floating_override(), |(_, enabled)| enabled)
            }) else {
                continue;
            };
            let width = if self
                .configured_width
                .is_none_or(|configured| configured == layout.column_width)
            {
                self.widths.get(mapping).copied().unwrap_or(base)
            } else {
                base
            };
            let height = self
                .heights
                .get(mapping)
                .copied()
                .unwrap_or(area.size.h)
                .min(area.size.h);
            let size = window.size_constraints().constrain((width, height).into());
            let extent = match window.mode() {
                WindowMode::Normal => size.w,
                WindowMode::Maximized => area.size.w,
                WindowMode::Fullscreen => output.size.w,
            };
            columns.push((window, x, size, extent));
            x += i64::from(extent) + i64::from(layout.column_gap);
        }
        let total = (x - i64::from(layout.column_gap)).max(0);
        let mut offset = self
            .offset
            .clamp(0, (total - i64::from(area.size.w)).max(0));
        let mut root = focus.and_then(|id| view.window(id));
        while let Some(window) = root
            && let Some(parent) = window.parent()
        {
            root = view.window(parent);
        }
        if let Some((window, left, _, extent)) = columns
            .iter()
            .find(|(window, _, _, _)| root.is_some_and(|root| root.id() == window.id()))
        {
            let right = *left + i64::from(*extent);
            if window.mode() == WindowMode::Fullscreen {
                offset = *left + i64::from(area.loc.x) - i64::from(output.loc.x);
            } else if *left < offset || *extent > area.size.w {
                offset = *left;
            } else if right > offset + i64::from(area.size.w) {
                offset = right - i64::from(area.size.w);
            }
        }
        let mut branches: HashMap<&WindowId, Vec<&Window>> = HashMap::new();
        for child in view.windows().filter(|child| {
            child.parent().is_some()
                && child.tiled_geometry().is_none()
                && child.mode() == WindowMode::Normal
                && !child.is_changing_mode()
                && !child.is_minimized()
        }) {
            let mut parent = child.parent().and_then(|id| view.window(id));
            while let Some(ancestor) = parent
                && ancestor.parent().is_some()
            {
                parent = ancestor.parent().and_then(|id| view.window(id));
            }
            if let Some(parent) = parent {
                branches.entry(parent.id()).or_default().push(child);
            }
        }
        let mut waiting = false;
        for (window, left, size, extent) in &columns {
            // Content coordinates remain wide; only far-offscreen scene positions saturate.
            let x = (i64::from(area.loc.x) + left - offset).clamp(
                i64::from(i32::MIN),
                i64::from(i32::MAX) - i64::from(size.w.max(*extent)),
            ) as i32;
            let geometry = Rectangle::new((x, area.loc.y).into(), *size);
            let joining =
                request.is_some_and(|(target, floating)| target == window.id() && !floating);
            let mode_origin = (
                x,
                if window.mode() == WindowMode::Fullscreen {
                    output.loc.y
                } else {
                    area.loc.y
                },
            )
                .into();
            let changed = window.tiled_geometry() != Some(geometry)
                || window.location_for_placement(geometry.loc) != window.location()
                || window.mode() != WindowMode::Normal
                || window.is_constraint_floating()
                || joining;
            if changed {
                if window.is_changing_mode() && window.tiled_geometry().is_some() {
                    waiting = true;
                } else if window.tiled_geometry().is_some()
                    || (window.mode() == WindowMode::Normal && !window.is_changing_mode())
                {
                    placements.push(if joining {
                        WindowPlacement::JoinTiled {
                            target: window.mapping().unwrap(),
                            geometry,
                        }
                    } else {
                        WindowPlacement::Scrolling {
                            target: window.mapping().unwrap(),
                            geometry,
                            mode_origin,
                        }
                    });
                }
            }
            if let Some(old) = window.tiled_geometry()
                && !window.is_changing_mode()
            {
                let dx = i64::from(geometry.loc.x) - i64::from(old.loc.x);
                if dx != 0 {
                    for child in branches.get(window.id()).into_iter().flatten() {
                        if let Some(location) = child.location() {
                            placements.push(WindowPlacement::Floating {
                                target: child.mapping().unwrap(),
                                location: (
                                    (i64::from(location.x) + dx)
                                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                                        as i32,
                                    location.y,
                                )
                                    .into(),
                                size: None,
                            });
                        }
                    }
                }
            }
        }
        if let Some((target, false)) = request
            && !placements.iter().any(|placement| matches!(placement, WindowPlacement::JoinTiled { target: mapping, .. } if mapping.id() == target))
        {
            placements.push(WindowPlacement::FloatingOverride { target: view.window(target).unwrap().mapping().unwrap(), enabled: false });
        }
        Ok(Projection {
            placements,
            offset,
            waiting,
        })
    }

    pub(super) fn resize_by(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        order: &[WindowMapping],
        target: &WindowId,
        delta: smithay::utils::Point<i32, Logical>,
    ) -> Result<OperationOutcome, OperationError> {
        if server.session_locked() {
            return Err(OperationError::Locked);
        }
        let window = server
            .window(target)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        if window.is_minimized() {
            return Err(OperationError::BlockedTarget);
        }
        if window.mode() != WindowMode::Normal {
            return Err(OperationError::Unsupported);
        }
        if delta == (0, 0).into() {
            return Ok(OperationOutcome::Unchanged);
        }
        if window.is_changing_mode() {
            return Err(OperationError::Busy);
        }
        let mapping = window.mapping().unwrap();
        let current = window.tiled_geometry().unwrap().size;
        let size = window.size_constraints().constrain(
            (
                current.w.saturating_add(delta.x).max(1),
                current.h.saturating_add(delta.y).max(1),
            )
                .into(),
        );
        self.resize_to(server, layout, order, &mapping, size, None)
            .map_err(|error| match error {
                LayoutError::Operation(error) => error,
                LayoutError::ConstraintConflict => OperationError::Unsupported,
                error => panic!("Invalid scrolling resize: {error}"),
            })
    }

    fn resize_to(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        order: &[WindowMapping],
        target: &WindowMapping,
        size: Size<i32, Logical>,
        resize: Option<&WindowLayoutResize>,
    ) -> Result<OperationOutcome, LayoutError> {
        let old_width = self.widths.insert(target.clone(), size.w);
        let old_height = self.heights.remove(target);
        if server
            .output_work_area()
            .is_some_and(|area| size.h < area.size.h)
        {
            self.heights.insert(target.clone(), size.h);
        }
        let result = self.apply(server, layout, order, None, resize);
        if result.is_err() {
            restore(&mut self.widths, target, old_width);
            restore(&mut self.heights, target, old_height);
        }
        result
    }

    pub(super) fn update_resize(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        order: &[WindowMapping],
    ) -> bool {
        let Some(event) = server.take_window_layout_resize() else {
            return false;
        };
        if self
            .resizing
            .as_ref()
            .is_none_or(|session| session.serial != event.serial)
        {
            self.resizing = Some(Resize {
                serial: event.serial,
                widths: self.widths.clone(),
                heights: self.heights.clone(),
                delta: None,
            });
        }
        if event.cancelled {
            let original = self.resizing.take().unwrap();
            self.widths = original.widths;
            self.heights = original.heights;
            return true;
        }
        let session = self.resizing.as_mut().unwrap();
        if !event.finished && session.delta == Some(event.delta) {
            return false;
        }
        session.delta = Some(event.delta);
        let Some(window) = server
            .window(event.target.id())
            .filter(|window| window.mapping().as_ref() == Some(&event.target))
        else {
            self.resizing = None;
            return false;
        };
        let edge = event.edges as u32;
        let size = window.size_constraints().constrain(
            (
                (f64::from(event.initial.size.w)
                    + if edge & 4 != 0 {
                        -event.delta.x
                    } else if edge & 8 != 0 {
                        event.delta.x
                    } else {
                        0.
                    })
                .round()
                .clamp(1., f64::from(i32::MAX)) as i32,
                (f64::from(event.initial.size.h)
                    + if edge & 1 != 0 {
                        -event.delta.y
                    } else if edge & 2 != 0 {
                        event.delta.y
                    } else {
                        0.
                    })
                .round()
                .clamp(1., f64::from(i32::MAX)) as i32,
            )
                .into(),
        );
        let result = self.resize_to(
            server,
            layout,
            order,
            &event.target,
            size,
            (!event.finished).then_some(&event),
        );
        if event.finished {
            self.resizing = None;
        }
        match result {
            Ok(outcome) => event.finished || outcome != OperationOutcome::Unchanged,
            Err(LayoutError::Operation(
                OperationError::Busy
                | OperationError::Locked
                | OperationError::StaleTarget
                | OperationError::Unsupported,
            )) => event.finished,
            Err(error) => panic!("Invalid scrolling input proposal: {error}"),
        }
    }
}

fn focused_mapping(server: &WaylandServer) -> Option<WindowMapping> {
    server
        .keyboard_focus()
        .and_then(|id| server.window(id))
        .and_then(Window::mapping)
}

fn restore(map: &mut HashMap<WindowMapping, i32>, target: &WindowMapping, value: Option<i32>) {
    if let Some(value) = value {
        map.insert(target.clone(), value);
    } else {
        map.remove(target);
    }
}
