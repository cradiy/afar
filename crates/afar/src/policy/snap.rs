use afar_core::wayland::{
    EdgeSnapView, LayoutError, OperationError, OperationOutcome, SnapCell, SnapPickerView,
    WaylandServer, Window, WindowId, WindowMapping, WindowMode, WindowModeAction, WindowMove,
    WindowOperation,
};
use smithay::{
    output::WeakOutput,
    utils::{Logical, Point, Rectangle},
};

use crate::{
    commands::{Direction, Shortcuts, SnapKey as Key},
    config::Pointer,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EdgeZone {
    LeftHalf,
    RightHalf,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    TopMaximize,
}

impl EdgeZone {
    fn bounds(self) -> Option<(i32, i32, i32, i32)> {
        match self {
            Self::LeftHalf => Some((0, 0, 6, 4)),
            Self::RightHalf => Some((6, 0, 12, 4)),
            Self::TopLeft => Some((0, 0, 6, 2)),
            Self::TopRight => Some((6, 0, 12, 2)),
            Self::BottomLeft => Some((0, 2, 6, 4)),
            Self::BottomRight => Some((6, 2, 12, 4)),
            Self::TopMaximize => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Snap {
    picker: Option<Picker>,
    active_edge: Option<(WindowMapping, EdgeZone)>,
}

struct Picker {
    mapping: WindowMapping,
    area: Rectangle<i32, Logical>,
    templates: &'static [&'static [(i32, i32, i32, i32)]],
    group_ranges: Vec<(usize, usize)>,
    view: SnapPickerView,
}

const TEMPLATES_COMPACT: &[&[(i32, i32, i32, i32)]] = &[
    &[(0, 0, 6, 4), (6, 0, 12, 4)],
    &[(0, 0, 8, 4), (8, 0, 12, 4)],
    &[(0, 0, 6, 2), (6, 0, 12, 2), (0, 2, 6, 4), (6, 2, 12, 4)],
];

const TEMPLATES_STANDARD: &[&[(i32, i32, i32, i32)]] = &[
    &[(0, 0, 6, 4), (6, 0, 12, 4)],
    &[(0, 0, 8, 4), (8, 0, 12, 4)],
    &[(0, 0, 6, 4), (6, 0, 12, 2), (6, 2, 12, 4)],
    &[(0, 0, 6, 2), (6, 0, 12, 2), (0, 2, 6, 4), (6, 2, 12, 4)],
];

const TEMPLATES_WIDE: &[&[(i32, i32, i32, i32)]] = &[
    &[(0, 0, 6, 4), (6, 0, 12, 4)],
    &[(0, 0, 8, 4), (8, 0, 12, 4)],
    &[(0, 0, 4, 4), (4, 0, 8, 4), (8, 0, 12, 4)],
    &[(0, 0, 6, 4), (6, 0, 12, 2), (6, 2, 12, 4)],
    &[(0, 0, 6, 2), (6, 0, 12, 2), (0, 2, 6, 4), (6, 2, 12, 4)],
    &[(0, 0, 3, 4), (3, 0, 9, 4), (9, 0, 12, 4)],
];

const TEMPLATES_PORTRAIT: &[&[(i32, i32, i32, i32)]] = &[
    &[(0, 0, 12, 2), (0, 2, 12, 4)],
    &[(0, 0, 12, 2), (0, 2, 6, 4), (6, 2, 12, 4)],
    &[(0, 0, 6, 2), (6, 0, 12, 2), (0, 2, 6, 4), (6, 2, 12, 4)],
];

fn templates_for(area: Rectangle<i32, Logical>) -> &'static [&'static [(i32, i32, i32, i32)]] {
    if area.size.h > area.size.w && area.size.w < 900 {
        TEMPLATES_PORTRAIT
    } else if area.size.w >= 1560 {
        TEMPLATES_WIDE
    } else if area.size.w >= 900 {
        TEMPLATES_STANDARD
    } else {
        TEMPLATES_COMPACT
    }
}

fn cell(
    area: Rectangle<i32, Logical>,
    (x1, y1, x2, y2): (i32, i32, i32, i32),
) -> Rectangle<i32, Logical> {
    let x = |part| (i64::from(area.size.w) * i64::from(part) / 12) as i32;
    let y = |part| (i64::from(area.size.h) * i64::from(part) / 4) as i32;
    Rectangle::new(
        area.loc + Point::from((x(x1), y(y1))),
        (x(x2) - x(x1), y(y2) - y(y1)).into(),
    )
}

fn snap_bar_rect(bounds: Rectangle<f64, Logical>) -> Rectangle<i32, Logical> {
    let w = (bounds.size.w * 0.12).round().clamp(88.0, 148.0) as i32;
    let h = 7;
    let x = (bounds.loc.x + (bounds.size.w - f64::from(w)) * 0.5).round() as i32;
    let y = bounds.loc.y.round() as i32 + 5;
    Rectangle::new((x, y).into(), (w, h).into())
}

fn in_snap_bar_trigger(bounds: Rectangle<f64, Logical>, point: Point<f64, Logical>) -> bool {
    let center_x = bounds.loc.x + bounds.size.w * 0.5;
    let half_w = (bounds.size.w * 0.20).clamp(110.0, 220.0);
    bounds.contains(point) && (point.x - center_x).abs() <= half_w && point.y < bounds.loc.y + 12.0
}

fn detect_edge_zone(
    bounds: Rectangle<f64, Logical>,
    point: Point<f64, Logical>,
    pointer: &Pointer,
    previous: Option<EdgeZone>,
) -> Option<EdgeZone> {
    if !bounds.contains(point) {
        return None;
    }
    let enter = f64::from(pointer.edge_threshold.max(1));
    let keep = enter + 12.0;
    let corner = (bounds.size.w.min(bounds.size.h) * 0.14).clamp(48.0, 92.0);

    let left_dist = point.x - bounds.loc.x;
    let right_dist = (bounds.loc.x + bounds.size.w) - point.x;
    let top_dist = point.y - bounds.loc.y;
    let bottom_dist = (bounds.loc.y + bounds.size.h) - point.y;

    let near_left = left_dist < enter;
    let near_right = right_dist < enter;
    let near_top = top_dist < enter;
    let near_bottom = bottom_dist < enter;

    if (near_left && top_dist < corner) || (near_top && left_dist < corner) {
        return Some(EdgeZone::TopLeft);
    }
    if (near_right && top_dist < corner) || (near_top && right_dist < corner) {
        return Some(EdgeZone::TopRight);
    }
    if (near_left && bottom_dist < corner) || (near_bottom && left_dist < corner) {
        return Some(EdgeZone::BottomLeft);
    }
    if (near_right && bottom_dist < corner) || (near_bottom && right_dist < corner) {
        return Some(EdgeZone::BottomRight);
    }
    if near_left {
        return Some(EdgeZone::LeftHalf);
    }
    if near_right {
        return Some(EdgeZone::RightHalf);
    }
    if near_top && pointer.top_edge_maximize {
        return Some(EdgeZone::TopMaximize);
    }

    // Hysteresis for side and corner zones while pointer stays within the keep margin.
    match previous? {
        EdgeZone::LeftHalf if left_dist < keep => Some(EdgeZone::LeftHalf),
        EdgeZone::RightHalf if right_dist < keep => Some(EdgeZone::RightHalf),
        EdgeZone::TopLeft if left_dist < keep && top_dist < corner + 12.0 => {
            Some(EdgeZone::TopLeft)
        }
        EdgeZone::TopRight if right_dist < keep && top_dist < corner + 12.0 => {
            Some(EdgeZone::TopRight)
        }
        EdgeZone::BottomLeft if left_dist < keep && bottom_dist < corner + 12.0 => {
            Some(EdgeZone::BottomLeft)
        }
        EdgeZone::BottomRight if right_dist < keep && bottom_dist < corner + 12.0 => {
            Some(EdgeZone::BottomRight)
        }
        _ => None,
    }
}

impl Picker {
    fn window<'a>(&self, server: &'a WaylandServer) -> Option<&'a Window> {
        server.window(self.mapping.id()).filter(|window| {
            eligible(window)
                && window.matches_mapping(&self.mapping)
                && window.output_identity().as_ref() == Some(&self.view.output)
                && super::window_work_area(&server.layout_view(), window) == Some(self.area)
        })
    }

    fn build(
        area: Rectangle<i32, Logical>,
        output: WeakOutput,
        mapping: WindowMapping,
        keyboard: bool,
    ) -> Self {
        let templates = templates_for(area);
        let group_count = templates.len() as i32;
        let padding = 8;
        let gap = 8;
        let max_card_w = if group_count >= 6 { 98 } else { 104 };
        let card_width = ((area.size.w - 2 * padding - (group_count - 1) * gap) / group_count)
            .clamp(48, max_card_w);
        let card_height = (area.size.h - 4 * padding).clamp(36, 62);
        let panel_size = (
            card_width * group_count + gap * (group_count - 1) + padding * 2,
            card_height + padding * 2,
        );
        let panel = Rectangle::new(
            area.loc + Point::from(((area.size.w - panel_size.0) / 2, padding)),
            panel_size.into(),
        );
        let groups: Vec<_> = (0..group_count)
            .map(|column| {
                Rectangle::new(
                    panel.loc + Point::from((padding + column * (card_width + gap), padding)),
                    (card_width, card_height).into(),
                )
            })
            .collect();
        let mut cells = Vec::new();
        let mut group_ranges = Vec::with_capacity(templates.len());
        for (template, &card) in templates.iter().zip(groups.iter()) {
            let start = cells.len();
            for &part in *template {
                let mut tile = cell(card, part);
                tile.loc += Point::from((2, 2));
                tile.size = ((tile.size.w - 4).max(1), (tile.size.h - 4).max(1)).into();
                cells.push(SnapCell {
                    tile,
                    destination: None,
                });
            }
            group_ranges.push((start, cells.len()));
        }
        Self {
            mapping,
            area,
            templates,
            group_ranges,
            view: SnapPickerView {
                output,
                panel,
                groups,
                cells,
                selected: None,
                keyboard,
            },
        }
    }

    fn update_limits(&mut self, window: &Window) -> bool {
        let constraints = window.size_constraints();
        let mut changed = false;
        for (option, &bounds) in self
            .view
            .cells
            .iter_mut()
            .zip(self.templates.iter().flat_map(|card| card.iter()))
        {
            let destination = cell(self.area, bounds);
            let allowed = (constraints.constrain(destination.size) == destination.size)
                .then_some(destination);
            changed |= option.destination != allowed;
            option.destination = allowed;
        }
        changed
    }
}

fn eligible(window: &Window) -> bool {
    window.location().is_some()
        && window.tiled_geometry().is_none()
        && window.mode() == WindowMode::Normal
        && !window.is_minimized()
        && !window.is_changing_mode()
}

fn picker(server: &WaylandServer, id: &WindowId, keyboard: bool) -> Result<Picker, OperationError> {
    let window = server.window(id).ok_or(OperationError::StaleTarget)?;
    if !eligible(window) {
        return Err(OperationError::Unsupported);
    }
    let output = window.output_identity().ok_or(OperationError::NoOutput)?;
    let area =
        super::window_work_area(&server.layout_view(), window).ok_or(OperationError::NoOutput)?;
    if area.size.w < 96 || area.size.h < 64 {
        return Err(OperationError::Unsupported);
    }
    let mapping = window.mapping().ok_or(OperationError::StaleTarget)?;
    let mut picker = Picker::build(area, output, mapping, keyboard);
    picker.update_limits(window);
    Ok(picker)
}

fn hit(view: &SnapPickerView, point: Point<f64, Logical>) -> Option<usize> {
    view.cells
        .iter()
        .position(|cell| cell.destination.is_some() && cell.tile.to_f64().contains(point))
}

fn apply(
    server: &mut WaylandServer,
    output: &WeakOutput,
    mapping: WindowMapping,
    destination: Rectangle<i32, Logical>,
) -> bool {
    let result = server.place_floating_snap(output, mapping, destination);
    match result {
        Ok(_) => true,
        Err(error) => {
            log::debug!(target: "afar::layout", "Snap placement rejected: {error}");
            false
        }
    }
}

fn window_displayed_rect(window: &Window) -> Option<Rectangle<i32, Logical>> {
    let loc = window.displayed_location()?.to_i32_round();
    let size = window.displayed_size()?.to_i32_round();
    (size.w > 0 && size.h > 0).then_some(Rectangle::new(loc, size))
}

impl Snap {
    pub fn show(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        shortcuts: &Shortcuts,
    ) -> Result<OperationOutcome, OperationError> {
        if server.session_locked() {
            return Err(OperationError::Locked);
        }
        if !server.input_active() {
            return Err(OperationError::Inactive);
        }
        if server.keyboard_focus() != Some(target) {
            return Err(OperationError::BlockedTarget);
        }
        if server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.keyboard_handoff_pending()
            || server.keyboard_shortcuts_inhibited()
        {
            return Err(OperationError::Busy);
        }
        let mut candidate = picker(server, target, true)?;
        let Some(selected) = candidate
            .view
            .cells
            .iter()
            .position(|cell| cell.destination.is_some())
        else {
            return Err(OperationError::Unsupported);
        };
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.view.keyboard && p.mapping == candidate.mapping)
        {
            return Ok(OperationOutcome::Unchanged);
        }
        server.set_edge_snap(None);
        candidate.view.selected = Some(selected);
        server.set_snap_picker(Some(candidate.view.clone()));
        self.picker = Some(candidate);
        shortcuts.set_snap_picker(true);
        Ok(OperationOutcome::Applied)
    }

    pub fn refresh(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let hovered = server.take_snap_picker_hover();
        let Some(picker) = self.picker.as_mut().filter(|picker| picker.view.keyboard) else {
            return false;
        };
        if !server.input_active()
            || server.session_locked()
            || server.keyboard_focus() != Some(picker.mapping.id())
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.keyboard_handoff_pending()
            || server.keyboard_shortcuts_inhibited()
        {
            return self.clear(server, shortcuts);
        }
        let Some(window) = picker.window(server) else {
            return self.clear(server, shortcuts);
        };
        let mut changed = picker.update_limits(window);
        if let Some(point) = hovered
            && let Some(index) = hit(&picker.view, point)
            && picker.view.selected != Some(index)
        {
            picker.view.selected = Some(index);
            changed = true;
        }
        if changed {
            if picker
                .view
                .selected
                .is_none_or(|index| picker.view.cells[index].destination.is_none())
            {
                picker.view.selected = picker
                    .view
                    .cells
                    .iter()
                    .position(|cell| cell.destination.is_some());
                if picker.view.selected.is_none() {
                    return self.clear(server, shortcuts);
                }
            }
            return server.set_snap_picker(Some(picker.view.clone()));
        }
        false
    }

    fn clear(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let mut changed = false;
        if self.picker.take().is_some() {
            shortcuts.set_snap_picker(false);
            changed |= server.set_snap_picker(None);
        }
        self.active_edge = None;
        changed |= server.set_edge_snap(None);
        changed
    }

    pub fn track_drag(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        pointer: &Pointer,
    ) -> bool {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.view.keyboard)
        {
            return false;
        }
        let Some(drag) = server.window_pointer_move() else {
            return self.clear(server, shortcuts);
        };
        let delta = drag.location - drag.start;
        if delta.x.abs().max(delta.y.abs()) < 8.0 {
            self.active_edge = None;
            let mut changed = server.set_snap_picker(None);
            changed |= server.set_edge_snap(None);
            return changed;
        }
        let Some(window) = server.window(&drag.window).filter(|w| eligible(w)) else {
            return self.clear(server, shortcuts);
        };
        let Some(identity) = window.output_identity() else {
            return self.clear(server, shortcuts);
        };
        let Some((_, out_cfg)) = server.outputs().find(|(o, _)| o.downgrade() == identity) else {
            return self.clear(server, shortcuts);
        };
        let bounds = out_cfg.bounds();
        let Some(work_area) = super::window_work_area(&server.layout_view(), window) else {
            return self.clear(server, shortcuts);
        };
        let constraints = window.size_constraints();
        let origin_rect = window_displayed_rect(window);
        let mapping = drag.mapping();

        // 1. Check Top-Center Snap Bar trigger & open Flyout retention
        let mut candidate = self
            .picker
            .take()
            .filter(|picker| picker.mapping == mapping && picker.view.output == identity);
        let entered_flyout = candidate.is_none();
        if candidate.is_none() && in_snap_bar_trigger(bounds, drag.location) {
            candidate = picker(server, &drag.window, false).ok();
        }
        if let Some(mut flyout) = candidate {
            let panel = flyout.view.panel;
            let keep_flyout = drag.location.y <= f64::from(panel.loc.y + panel.size.h + 14)
                && drag.location.x >= f64::from(panel.loc.x - 20)
                && drag.location.x <= f64::from(panel.loc.x + panel.size.w + 20);
            if keep_flyout && let Some(win) = flyout.window(server) {
                let limits_changed = flyout.update_limits(win);
                let selected = hit(&flyout.view, drag.location);
                let picker_changed =
                    entered_flyout || limits_changed || selected != flyout.view.selected;
                flyout.view.selected = selected;
                let mut changed =
                    picker_changed && server.set_snap_picker(Some(flyout.view.clone()));

                // While cursor is still on the very top pixel strip above the cells,
                // preview top-edge maximize if configured; once inside a cell, picker owns preview.
                let top_max_preview = selected.is_none()
                    && pointer.top_edge_maximize
                    && drag.location.y < bounds.loc.y + f64::from(pointer.edge_threshold.max(1));
                self.active_edge = top_max_preview.then_some((mapping, EdgeZone::TopMaximize));
                changed |= server.set_edge_snap(top_max_preview.then(|| EdgeSnapView {
                    output: identity,
                    bar: None,
                    destination: Some(work_area),
                    origin: origin_rect,
                }));
                self.picker = Some(flyout);
                return changed;
            }
        }
        let mut changed = server.set_snap_picker(None);

        // 2. Check 8-Zone Aero Snap (Left/Right Halves, 4 Corners, Top Maximize)
        let prev_zone = self
            .active_edge
            .as_ref()
            .filter(|(owner, _)| *owner == mapping)
            .map(|(_, zone)| *zone);
        let zone = detect_edge_zone(bounds, drag.location, pointer, prev_zone);
        let destination = zone.and_then(|z| match z.bounds() {
            Some(part) => {
                let dest = cell(work_area, part);
                (constraints.constrain(dest.size) == dest.size).then_some(dest)
            }
            None => Some(work_area),
        });
        if destination.is_some() {
            self.active_edge = zone.map(|z| (mapping, z));
        } else {
            self.active_edge = None;
        }
        let bar = Some(snap_bar_rect(bounds));
        changed |= server.set_edge_snap(Some(EdgeSnapView {
            output: identity,
            bar,
            destination,
            origin: origin_rect,
        }));
        changed
    }

    pub fn drop(
        &mut self,
        server: &mut WaylandServer,
        drop: &WindowMove,
        pointer: &Pointer,
    ) -> bool {
        let mut flyout = self.picker.take_if(|picker| !picker.view.keyboard);
        let prev_edge = self.active_edge.take();
        server.set_snap_picker(None);
        server.set_edge_snap(None);

        // 1. Flyout cell drop
        if let Some(picker) = flyout.as_mut()
            && picker.mapping == drop.mapping()
            && let Some(window) = picker.window(server)
        {
            picker.update_limits(window);
            if let Some(destination) = hit(&picker.view, drop.location)
                .and_then(|index| picker.view.cells[index].destination)
            {
                return apply(
                    server,
                    &picker.view.output,
                    picker.mapping.clone(),
                    destination,
                );
            }
        }

        // 2. Aero Snap Edge / Corner drop (TopMaximize falls through to maximize_floating_drop)
        let delta = drop.location - drop.start;
        if delta.x.abs().max(delta.y.abs()) < 8.0 {
            return false;
        }
        let Some(window) = server.window(&drop.window).filter(|w| eligible(w)) else {
            return false;
        };
        let Some(identity) = window.output_identity() else {
            return false;
        };
        let Some((_, out_cfg)) = server.outputs().find(|(o, _)| o.downgrade() == identity) else {
            return false;
        };
        let Some(work_area) = super::window_work_area(&server.layout_view(), window) else {
            return false;
        };
        let prev_zone = prev_edge
            .filter(|(owner, _)| *owner == drop.mapping())
            .map(|(_, zone)| zone);
        let Some(zone) = detect_edge_zone(out_cfg.bounds(), drop.location, pointer, prev_zone)
        else {
            return false;
        };
        let Some(part) = zone.bounds() else {
            // EdgeZone::TopMaximize is handled by maximize_floating_drop (including
            // uncommitted maximized restore superseding).
            return false;
        };
        let destination = cell(work_area, part);
        if window.size_constraints().constrain(destination.size) != destination.size {
            return false;
        }
        apply(server, &identity, drop.mapping(), destination)
    }

    pub fn key(&mut self, server: &mut WaylandServer, key: Key, shortcuts: &Shortcuts) -> bool {
        let Some(picker) = self.picker.as_mut().filter(|picker| picker.view.keyboard) else {
            return false;
        };
        let view = &mut picker.view;
        let selected = view.selected.unwrap();
        let destination = view.cells[selected].destination;
        match key {
            Key::Cancel => self.clear(server, shortcuts),
            Key::Confirm => self.confirm(server, shortcuts, destination),
            Key::Group(group) => {
                if let Some(&(start, end)) = picker.group_ranges.get(group)
                    && let Some(index) = (start..end).find(|&i| view.cells[i].destination.is_some())
                    && view.selected != Some(index)
                {
                    view.selected = Some(index);
                    return server.set_snap_picker(Some(view.clone()));
                }
                false
            }
            Key::Move(direction) => {
                let center = |cell: &SnapCell| cell.tile.loc + (cell.tile.size / 2).to_point();
                let origin = center(&view.cells[selected]);
                let next = view
                    .cells
                    .iter()
                    .enumerate()
                    .filter_map(|(index, cell)| {
                        cell.destination?;
                        let delta = center(cell) - origin;
                        let (forward, lateral) = match direction {
                            Direction::Left => (-delta.x, delta.y),
                            Direction::Right => (delta.x, delta.y),
                            Direction::Up => (-delta.y, delta.x),
                            Direction::Down => (delta.y, delta.x),
                        };
                        (forward > 0)
                            .then_some((i64::from(forward) + i64::from(lateral.abs()) * 2, index))
                    })
                    .min()
                    .map(|(_, index)| index);
                if let Some(next) = next {
                    view.selected = Some(next);
                    return server.set_snap_picker(Some(view.clone()));
                }
                false
            }
        }
    }

    pub fn press(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let Some((point, button)) = server.take_snap_picker_press() else {
            return false;
        };
        let Some(view) = self.picker.as_ref().map(|picker| &picker.view) else {
            return false;
        };
        if !view.panel.to_f64().contains(point) {
            return self.clear(server, shortcuts);
        }
        if button == 0x110
            && let Some(index) = hit(view, point)
        {
            return self.confirm(server, shortcuts, view.cells[index].destination);
        }
        false
    }

    fn confirm(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        destination: Option<Rectangle<i32, Logical>>,
    ) -> bool {
        let picker = self.picker.take().unwrap();
        shortcuts.set_snap_picker(false);
        server.set_snap_picker(None);
        if let Some(destination) = destination {
            apply(server, &picker.view.output, picker.mapping, destination);
        }
        true
    }

    pub fn keyboard_snap(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        direction: Direction,
        recovery: &mut Vec<WindowId>,
    ) -> Result<OperationOutcome, LayoutError> {
        if server.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if !server.input_active() {
            return Err(OperationError::Inactive.into());
        }
        if server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed() {
            return Err(OperationError::Busy.into());
        }
        let window = server
            .window(target)
            .filter(|w| w.is_mapped() && w.location().is_some())
            .ok_or(OperationError::StaleTarget)?;
        if window.is_minimized() || server.keyboard_focus_target(target).as_ref() != Some(target) {
            return Err(OperationError::BlockedTarget.into());
        }
        if window.is_changing_mode() || window.is_resizing() {
            return Err(OperationError::Busy.into());
        }
        if window.mode() == WindowMode::Fullscreen {
            return Err(OperationError::Unsupported.into());
        }
        let output = window.output_identity().ok_or(OperationError::NoOutput)?;
        let area = super::window_work_area(&server.layout_view(), window)
            .ok_or(OperationError::NoOutput)?;
        let mapping = window.mapping().ok_or(OperationError::StaleTarget)?;

        // Handle Maximized state transitions (Win+Down restores; Win+Left/Right unmaximizes & snaps)
        if window.mode() == WindowMode::Maximized {
            return match direction {
                Direction::Up => Ok(OperationOutcome::Unchanged),
                Direction::Down => {
                    let outcome = server.execute_window_operation(
                        target,
                        WindowOperation::SetMode(WindowModeAction::Restore),
                    )?;
                    if outcome != OperationOutcome::Unchanged && !recovery.contains(target) {
                        recovery.push(target.clone());
                    }
                    Ok(outcome)
                }
                Direction::Left | Direction::Right => {
                    let part = if direction == Direction::Left {
                        (0, 0, 6, 4)
                    } else {
                        (6, 0, 12, 4)
                    };
                    let dest = cell(area, part);
                    if window.size_constraints().constrain(dest.size) != dest.size {
                        return Err(LayoutError::ConstraintConflict);
                    }
                    let outcome = server.execute_window_operation(
                        target,
                        WindowOperation::SetMode(WindowModeAction::Restore),
                    )?;
                    // Stage the target half-screen slot as the post-restore normal geometry
                    // while retaining any original pre-snap floating restore size.
                    server.stage_post_unmaximize_snap(&mapping, dest);
                    if outcome != OperationOutcome::Unchanged && !recovery.contains(target) {
                        recovery.push(target.clone());
                    }
                    Ok(outcome)
                }
            };
        }

        let current_snap = window.floating_snap();
        let left_half = cell(area, (0, 0, 6, 4));
        let right_half = cell(area, (6, 0, 12, 4));
        let top_left = cell(area, (0, 0, 6, 2));
        let top_right = cell(area, (6, 0, 12, 2));
        let bottom_left = cell(area, (0, 2, 6, 4));
        let bottom_right = cell(area, (6, 2, 12, 4));

        #[derive(Clone, Copy)]
        enum NextSnap {
            Slot(Rectangle<i32, Logical>),
            Unsnap,
            Maximize,
            Minimize,
            Unchanged,
        }

        let next = match current_snap.map(|s| s.slot) {
            None => match direction {
                Direction::Left => NextSnap::Slot(left_half),
                Direction::Right => NextSnap::Slot(right_half),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Minimize,
            },
            Some(slot) if slot == left_half => match direction {
                Direction::Left => NextSnap::Unchanged,
                Direction::Right => NextSnap::Unsnap,
                Direction::Up => NextSnap::Slot(top_left),
                Direction::Down => NextSnap::Slot(bottom_left),
            },
            Some(slot) if slot == right_half => match direction {
                Direction::Right => NextSnap::Unchanged,
                Direction::Left => NextSnap::Unsnap,
                Direction::Up => NextSnap::Slot(top_right),
                Direction::Down => NextSnap::Slot(bottom_right),
            },
            Some(slot) if slot == top_left => match direction {
                Direction::Left => NextSnap::Unchanged,
                Direction::Right => NextSnap::Slot(top_right),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Slot(left_half),
            },
            Some(slot) if slot == top_right => match direction {
                Direction::Right => NextSnap::Unchanged,
                Direction::Left => NextSnap::Slot(top_left),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Slot(right_half),
            },
            Some(slot) if slot == bottom_left => match direction {
                Direction::Left => NextSnap::Unchanged,
                Direction::Right => NextSnap::Slot(bottom_right),
                Direction::Up => NextSnap::Slot(left_half),
                Direction::Down => NextSnap::Unsnap,
            },
            Some(slot) if slot == bottom_right => match direction {
                Direction::Right => NextSnap::Unchanged,
                Direction::Left => NextSnap::Slot(bottom_left),
                Direction::Up => NextSnap::Slot(right_half),
                Direction::Down => NextSnap::Unsnap,
            },
            Some(_) => match direction {
                Direction::Left => NextSnap::Slot(left_half),
                Direction::Right => NextSnap::Slot(right_half),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Unsnap,
            },
        };

        match next {
            NextSnap::Unchanged => Ok(OperationOutcome::Unchanged),
            NextSnap::Slot(dest) => server.place_floating_snap(&output, mapping, dest),
            NextSnap::Unsnap => {
                let snap = current_snap.unwrap();
                let size = window.size_constraints().constrain(
                    (
                        snap.restore.size.w.min(area.size.w),
                        snap.restore.size.h.min(area.size.h),
                    )
                        .into(),
                );
                let loc = super::reachable_position(
                    area,
                    size,
                    (i64::from(snap.restore.loc.x), i64::from(snap.restore.loc.y)).into(),
                );
                server.unsnap_floating_window(&output, mapping, Rectangle::new(loc, size))
            }
            NextSnap::Maximize => {
                let outcome = server.execute_window_operation(
                    target,
                    WindowOperation::SetMode(WindowModeAction::SetMaximized(true)),
                )?;
                if outcome != OperationOutcome::Unchanged && !recovery.contains(target) {
                    recovery.push(target.clone());
                }
                Ok(outcome)
            }
            NextSnap::Minimize => {
                Ok(server.execute_window_operation(target, WindowOperation::SetMinimized(true))?)
            }
        }
    }
}
