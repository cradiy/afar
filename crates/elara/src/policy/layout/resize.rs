use std::collections::HashMap;

use elara_core::wayland::WindowMapping;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{Logical, Point, Rectangle, Serial};

use super::*;

#[derive(Clone, Default)]
pub(super) struct Adjustments {
    ratio: Option<(f64, f64)>,
    pub(super) weights: HashMap<WindowMapping, f64>,
}

impl Adjustments {
    fn record(&mut self, layout: Layout, slots: &[(WindowMapping, Rectangle<i32, Logical>)]) {
        let master = slots[0].1;
        let width = master.size.w + slots[1].1.size.w;
        self.ratio = Some((
            layout.master_ratio,
            (f64::from(master.size.w) + 0.25) / f64::from(width),
        ));
        let total: f64 = slots[1..]
            .iter()
            .map(|(_, slot)| f64::from(slot.size.h))
            .sum();
        let unit = (slots.len() - 1) as f64 / total;
        for (mapping, slot) in &slots[1..] {
            self.weights
                .insert(mapping.clone(), f64::from(slot.size.h) * unit);
        }
    }

    pub(super) fn effective(&self, mut layout: Layout) -> Layout {
        if let Some((configured, ratio)) = self.ratio
            && configured == layout.master_ratio
        {
            layout.master_ratio = ratio;
        }
        layout
    }

    pub(super) fn configuration_applied(&mut self, layout: Layout) {
        if self
            .ratio
            .is_some_and(|(configured, _)| configured != layout.master_ratio)
        {
            self.ratio = None;
        }
    }

    pub(super) fn retain(&mut self, server: &WaylandServer) {
        self.weights.retain(|mapping, _| {
            server
                .window(mapping.id())
                .and_then(Window::mapping)
                .as_ref()
                == Some(mapping)
        });
    }
}

pub(super) struct Session {
    serial: Serial,
    original: Adjustments,
    slots: Vec<(WindowMapping, Rectangle<i32, Logical>)>,
    delta: Option<Point<f64, Logical>>,
}

impl Arrangement {
    pub(in super::super) fn resize_by(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowId,
        delta: Point<i32, Logical>,
    ) -> Result<OperationOutcome, OperationError> {
        if layout.selected == LayoutKind::Scrolling {
            self.refresh(server);
            return self
                .scrolling
                .resize_by(server, layout, &self.order, target, delta);
        }
        if server.session_locked() {
            return Err(OperationError::Locked);
        }
        let window = server
            .window(target)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        if window.mode() != WindowMode::Normal {
            return Err(OperationError::Unsupported);
        }
        if window.is_minimized() || window.location().is_none() {
            return Err(OperationError::BlockedTarget);
        }
        if delta == (0, 0).into() {
            return Ok(OperationOutcome::Unchanged);
        }
        if server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || window.is_changing_mode()
        {
            return Err(OperationError::Busy);
        }
        let target = window.mapping().unwrap();
        self.refresh(server);
        let mut slots: Vec<_> = self
            .order
            .iter()
            .filter_map(|mapping| {
                let window = server.window(mapping.id())?;
                (!window.is_minimized()).then_some(())?;
                Some((mapping.clone(), window.tiled_geometry()?))
            })
            .collect();
        let index = slots
            .iter()
            .position(|(mapping, _)| *mapping == target)
            .unwrap();
        if slots.len() < 2 {
            return Ok(OperationOutcome::Unchanged);
        }
        let last = index == slots.len() - 1;
        let edge = ResizeEdge::try_from(if index == 0 {
            8
        } else {
            4 | if last { 1 } else { 2 }
        })
        .unwrap();
        let delta = (
            if index == 0 {
                f64::from(delta.x)
            } else {
                -f64::from(delta.x)
            },
            if last {
                -f64::from(delta.y)
            } else {
                f64::from(delta.y)
            },
        )
            .into();
        if !resize_slots(server, &target, edge, delta, &mut slots) {
            return Err(OperationError::Busy);
        }
        let outcome = server
            .arrange_windows(|_| {
                slots
                    .iter()
                    .map(|(target, geometry)| WindowPlacement::Tiled {
                        target: target.clone(),
                        geometry: *geometry,
                    })
                    .collect()
            })
            .map_err(|error| match error {
                LayoutError::Operation(error) => error,
                LayoutError::ConstraintConflict => OperationError::Unsupported,
                error => panic!("Invalid discrete layout resize: {error}"),
            })?;
        self.adjustments.record(layout, &slots);
        Ok(outcome)
    }

    pub(in super::super) fn update_resize(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
    ) -> bool {
        if layout.selected == LayoutKind::Scrolling {
            self.refresh(server);
            return self.scrolling.update_resize(server, layout, &self.order);
        }
        let Some(resize) = server.take_window_layout_resize() else {
            return false;
        };
        self.refresh(server);
        if self
            .resize
            .as_ref()
            .is_none_or(|session| session.serial != resize.serial)
        {
            let slots = self
                .order
                .iter()
                .filter_map(|mapping| {
                    let window = server.window(mapping.id())?;
                    (!window.is_minimized()).then_some(())?;
                    Some((mapping.clone(), window.tiled_geometry()?))
                })
                .collect();
            self.resize = Some(Session {
                serial: resize.serial,
                original: self.adjustments.clone(),
                slots,
                delta: None,
            });
        }
        if resize.cancelled {
            self.adjustments = self.resize.take().unwrap().original;
            return true;
        }
        let session = self.resize.as_mut().unwrap();
        if !resize.finished && session.delta == Some(resize.delta) {
            return false;
        }
        session.delta = Some(resize.delta);
        let mut slots = session.slots.clone();
        let result = resize_slots(
            server,
            &resize.target,
            resize.edges,
            resize.delta,
            &mut slots,
        );
        let mut changed = false;
        if result && layout.selected == LayoutKind::MasterStack {
            let placements = slots
                .iter()
                .map(|(target, geometry)| WindowPlacement::Tiled {
                    target: target.clone(),
                    geometry: *geometry,
                })
                .collect();
            let applied = if resize.finished {
                server.arrange_windows(|_| placements)
            } else {
                server.arrange_layout_resize(&resize, |_| placements)
            };
            match applied {
                Ok(outcome) => {
                    self.adjustments.record(layout, &slots);
                    changed = outcome != OperationOutcome::Unchanged;
                }
                Err(LayoutError::Operation(
                    OperationError::Busy
                    | OperationError::Locked
                    | OperationError::StaleTarget
                    | OperationError::Unsupported,
                ))
                | Err(LayoutError::ConstraintConflict) => (),
                Err(error) => panic!("Invalid interactive layout proposal: {error}"),
            }
        }
        if resize.finished {
            self.resize = None;
        }
        changed || resize.finished
    }
}

fn resize_slots(
    server: &WaylandServer,
    target: &WindowMapping,
    edges: ResizeEdge,
    delta: Point<f64, Logical>,
    slots: &mut [(WindowMapping, Rectangle<i32, Logical>)],
) -> bool {
    if slots.len() < 2
        || slots.iter().any(|(mapping, _)| {
            server.window(mapping.id()).is_none_or(|window| {
                window.mapping().as_ref() != Some(mapping)
                    || window.is_minimized()
                    || !window.is_mapped()
                    || window.is_changing_mode()
                    || window.mode() != WindowMode::Normal
            })
        })
    {
        return false;
    }
    let Some(index) = slots.iter().position(|(mapping, _)| mapping == target) else {
        return false;
    };
    let edge = edges as u32;
    let master = slots[0].1;
    let width = master.size.w + slots[1].1.size.w;
    let gap = slots[1].1.loc.x - master.loc.x - master.size.w;
    if (index == 0 && edge & 8 != 0) || (index != 0 && edge & 4 != 0) {
        let limits = |index: usize| {
            let constraints = server
                .window(slots[index].0.id())
                .unwrap()
                .size_constraints();
            (
                constraints.constrain((1, 1).into()).w,
                constraints.constrain((i32::MAX, i32::MAX).into()).w,
            )
        };
        let (mut min, mut max) = limits(0);
        min = min.max(1);
        max = max.min(width - 1);
        for i in 1..slots.len() {
            let (stack_min, stack_max) = limits(i);
            min = min.max(width.saturating_sub(stack_max));
            max = max.min(width.saturating_sub(stack_min));
        }
        if min > max {
            return false;
        }
        let wanted = (f64::from(master.size.w) + delta.x)
            .round()
            .clamp(f64::from(min), f64::from(max)) as i32;
        slots[0].1.size.w = wanted;
        for (_, slot) in &mut slots[1..] {
            slot.loc.x = master.loc.x + wanted + gap;
            slot.size.w = width - wanted;
        }
    }
    let pair = if index > 1 && edge & 1 != 0 {
        Some(index - 1)
    } else if index > 0 && index + 1 < slots.len() && edge & 2 != 0 {
        Some(index)
    } else {
        None
    };
    if let Some(upper) = pair {
        let lower = upper + 1;
        let total = slots[upper].1.size.h + slots[lower].1.size.h;
        let gap = slots[lower].1.loc.y - slots[upper].1.loc.y - slots[upper].1.size.h;
        let limits = |index: usize| {
            let constraints = server
                .window(slots[index].0.id())
                .unwrap()
                .size_constraints();
            (
                constraints.constrain((1, 1).into()).h,
                constraints.constrain((i32::MAX, i32::MAX).into()).h,
            )
        };
        let (min_a, max_a) = limits(upper);
        let (min_b, max_b) = limits(lower);
        let min = min_a.max(total.saturating_sub(max_b)).max(1);
        let max = max_a.min(total.saturating_sub(min_b)).min(total - 1);
        if min > max {
            return false;
        }
        let wanted = (f64::from(slots[upper].1.size.h) + delta.y)
            .round()
            .clamp(f64::from(min), f64::from(max)) as i32;
        slots[upper].1.size.h = wanted;
        slots[lower].1.size.h = total - wanted;
        slots[lower].1.loc.y = slots[upper].1.loc.y + wanted + gap;
    }
    true
}
