use std::collections::HashSet;

use afar_core::wayland::{
    DividerAxis, EdgeSnapView, LayoutError, OperationError, OperationOutcome, SnapAssistView,
    SnapCell, SnapDivider, SnapDividerView, SnapPickerView, WaylandServer, Window, WindowId,
    WindowMapping, WindowMode, WindowModeAction, WindowMove, WindowOperation,
};
use smithay::{
    output::WeakOutput,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{
    commands::{Direction, Shortcuts, SnapKey as Key},
    config::Pointer,
};

const MIN_SLOT_EXTENT: i32 = 96;
const MAX_ASSIST_CANDIDATES: usize = 9;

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct LocalSlot {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
}

impl LocalSlot {
    fn from_grid(size: Size<i32, Logical>, (x1, y1, x2, y2): (i32, i32, i32, i32)) -> Self {
        let x = |part| (i64::from(size.w) * i64::from(part) / 12) as i32;
        let y = |part| (i64::from(size.h) * i64::from(part) / 4) as i32;
        Self {
            x1: x(x1),
            y1: y(y1),
            x2: x(x2),
            y2: y(y2),
        }
    }

    fn rect(self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        Rectangle::new(
            area.loc + Point::from((self.x1, self.y1)),
            ((self.x2 - self.x1).max(1), (self.y2 - self.y1).max(1)).into(),
        )
    }

    fn rescale(self, old: Size<i32, Logical>, next: Size<i32, Logical>) -> Self {
        let sx = |v: i32| {
            if old.w <= 0 {
                v
            } else {
                (i64::from(v) * i64::from(next.w) / i64::from(old.w)) as i32
            }
        };
        let sy = |v: i32| {
            if old.h <= 0 {
                v
            } else {
                (i64::from(v) * i64::from(next.h) / i64::from(old.h)) as i32
            }
        };
        Self {
            x1: sx(self.x1),
            y1: sy(self.y1),
            x2: sx(self.x2),
            y2: sy(self.y2),
        }
    }
}

struct SeamSpec {
    axis: DividerAxis,
    coord: i32,
    neg_slots: Vec<usize>,
    pos_slots: Vec<usize>,
    hit: Rectangle<i32, Logical>,
    windows: Vec<WindowId>,
}

struct SnapGroup {
    output: WeakOutput,
    area: Rectangle<i32, Logical>,
    slots: Vec<LocalSlot>,
    members: Vec<Option<WindowMapping>>,
}

impl SnapGroup {
    fn contains_id(&self, id: &WindowId) -> bool {
        self.members
            .iter()
            .flatten()
            .any(|mapping| mapping.id() == id)
    }

    fn live_count(&self) -> usize {
        self.members.iter().flatten().count()
    }

    fn seams(&self) -> Vec<SeamSpec> {
        let mut seams = Vec::new();
        let w = self.area.size.w;
        let h = self.area.size.h;

        let mut xs: Vec<i32> = self
            .slots
            .iter()
            .map(|s| s.x2)
            .filter(|&x| x > 0 && x < w)
            .collect();
        xs.sort_unstable();
        xs.dedup();
        for x in xs {
            let neg_slots: Vec<usize> = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (s.x2 == x).then_some(i))
                .collect();
            let pos_slots: Vec<usize> = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (s.x1 == x).then_some(i))
                .collect();
            let has_neg = neg_slots.iter().any(|&i| self.members[i].is_some());
            let has_pos = pos_slots.iter().any(|&i| self.members[i].is_some());
            if !has_neg || !has_pos {
                continue;
            }
            let y_min = neg_slots
                .iter()
                .chain(&pos_slots)
                .map(|&i| self.slots[i].y1)
                .min()
                .unwrap_or(0);
            let y_max = neg_slots
                .iter()
                .chain(&pos_slots)
                .map(|&i| self.slots[i].y2)
                .max()
                .unwrap_or(h);
            let windows = neg_slots
                .iter()
                .chain(&pos_slots)
                .filter_map(|&i| self.members[i].as_ref().map(|m| m.id().clone()))
                .collect();
            seams.push(SeamSpec {
                axis: DividerAxis::Vertical,
                coord: x,
                neg_slots,
                pos_slots,
                hit: Rectangle::new(
                    (self.area.loc.x + x - 5, self.area.loc.y + y_min).into(),
                    (10, (y_max - y_min).max(1)).into(),
                ),
                windows,
            });
        }

        let mut ys: Vec<i32> = self
            .slots
            .iter()
            .map(|s| s.y2)
            .filter(|&y| y > 0 && y < h)
            .collect();
        ys.sort_unstable();
        ys.dedup();
        for y in ys {
            let neg_slots: Vec<usize> = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (s.y2 == y).then_some(i))
                .collect();
            let pos_slots: Vec<usize> = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (s.y1 == y).then_some(i))
                .collect();
            let has_neg = neg_slots.iter().any(|&i| self.members[i].is_some());
            let has_pos = pos_slots.iter().any(|&i| self.members[i].is_some());
            if !has_neg || !has_pos {
                continue;
            }
            let x_min = neg_slots
                .iter()
                .chain(&pos_slots)
                .map(|&i| self.slots[i].x1)
                .min()
                .unwrap_or(0);
            let x_max = neg_slots
                .iter()
                .chain(&pos_slots)
                .map(|&i| self.slots[i].x2)
                .max()
                .unwrap_or(w);
            let windows = neg_slots
                .iter()
                .chain(&pos_slots)
                .filter_map(|&i| self.members[i].as_ref().map(|m| m.id().clone()))
                .collect();
            seams.push(SeamSpec {
                axis: DividerAxis::Horizontal,
                coord: y,
                neg_slots,
                pos_slots,
                hit: Rectangle::new(
                    (self.area.loc.x + x_min, self.area.loc.y + y - 5).into(),
                    ((x_max - x_min).max(1), 10).into(),
                ),
                windows,
            });
        }

        seams
    }
}

struct AssistSession {
    output: WeakOutput,
    slot_index: usize,
    slot_rect: Rectangle<i32, Logical>,
    candidates: Vec<WindowMapping>,
    selected: usize,
    anchor_focus: Option<WindowId>,
}

#[derive(Default)]
pub(super) struct Snap {
    picker: Option<Picker>,
    active_edge: Option<(WindowMapping, EdgeZone)>,
    groups: Vec<SnapGroup>,
    assist: Option<AssistSession>,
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

const EDGE_TEMPLATE_HALVES: &[(i32, i32, i32, i32)] = &[(0, 0, 6, 4), (6, 0, 12, 4)];
const EDGE_TEMPLATE_LEFT_STACK_RIGHT: &[(i32, i32, i32, i32)] =
    &[(0, 0, 6, 4), (6, 0, 12, 2), (6, 2, 12, 4)];
const EDGE_TEMPLATE_RIGHT_STACK_LEFT: &[(i32, i32, i32, i32)] =
    &[(0, 0, 6, 2), (0, 2, 6, 4), (6, 0, 12, 4)];
const EDGE_TEMPLATE_QUADRANTS: &[(i32, i32, i32, i32)] =
    &[(0, 0, 6, 2), (6, 0, 12, 2), (0, 2, 6, 4), (6, 2, 12, 4)];

fn assist_cols(slot: Rectangle<i32, Logical>, count: usize) -> usize {
    let panel_w = (f64::from(slot.size.w) - 12.0).max(0.0);
    let pad = 14.0_f64.min(panel_w.min((f64::from(slot.size.h) - 12.0).max(0.0)) * 0.1);
    let avail_w = (panel_w - pad * 2.0).max(24.0);
    let max_cols = ((avail_w / 148.0).floor() as usize).clamp(1, 3);
    count.min(max_cols).max(1)
}

struct SnapTarget<'a> {
    output: &'a WeakOutput,
    area: Rectangle<i32, Logical>,
    mapping: WindowMapping,
    open_assist: bool,
}

impl Snap {
    pub fn picker_active(&self) -> bool {
        self.picker.is_some()
    }

    pub fn assist_active(&self) -> bool {
        self.assist.is_some()
    }

    pub fn cancel_overlays(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        self.clear(server, shortcuts) | self.clear_assist(server, shortcuts)
    }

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
        self.clear_assist(server, shortcuts);
        server.set_edge_snap(None);
        candidate.view.selected = Some(selected);
        server.set_snap_picker(Some(candidate.view.clone()));
        self.picker = Some(candidate);
        shortcuts.set_snap_picker(true);
        Ok(OperationOutcome::Applied)
    }

    pub fn refresh(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
        switching_active: bool,
    ) -> bool {
        let mut changed = self.handle_divider_drag(server);
        changed |= self.reconcile_groups(server);
        changed |= self.refresh_assist(server, shortcuts, recent_order, switching_active);
        changed |= self.sync_dividers(server);

        let hovered = server.take_snap_picker_hover();
        let Some(picker) = self.picker.as_mut().filter(|picker| picker.view.keyboard) else {
            return changed;
        };
        if !server.input_active()
            || server.session_locked()
            || switching_active
            || server.keyboard_focus() != Some(picker.mapping.id())
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.keyboard_handoff_pending()
            || server.keyboard_shortcuts_inhibited()
        {
            return changed | self.clear(server, shortcuts);
        }
        let Some(window) = picker.window(server) else {
            return changed | self.clear(server, shortcuts);
        };
        let mut picker_changed = picker.update_limits(window);
        if let Some(point) = hovered
            && let Some(index) = hit(&picker.view, point)
            && picker.view.selected != Some(index)
        {
            picker.view.selected = Some(index);
            picker_changed = true;
        }
        if picker_changed {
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
                    return changed | self.clear(server, shortcuts);
                }
            }
            changed |= server.set_snap_picker(Some(picker.view.clone()));
        }
        changed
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

    fn clear_assist(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let had = self.assist.take().is_some();
        shortcuts.set_snap_assist(false);
        let overlay_changed = server.set_snap_assist(None);
        had || overlay_changed
    }

    fn reconcile_groups(&mut self, server: &mut WaylandServer) -> bool {
        if self.groups.is_empty() {
            return false;
        }
        let mut changed = false;
        let view_areas: Vec<(WeakOutput, Rectangle<i32, Logical>)> = {
            let view = server.layout_view();
            server
                .outputs()
                .filter_map(|(output, _)| {
                    let id = output.downgrade();
                    let area = view.for_output(&id)?.work_area()?;
                    Some((id, area))
                })
                .collect()
        };

        for group in &mut self.groups {
            let Some((_, current_area)) = view_areas.iter().find(|(o, _)| *o == group.output)
            else {
                group.members.fill(None);
                changed = true;
                continue;
            };
            if group.area != *current_area {
                let old_size = group.area.size;
                group.area = *current_area;
                for slot in &mut group.slots {
                    *slot = slot.rescale(old_size, current_area.size);
                }
                let updates: Vec<(WindowMapping, Rectangle<i32, Logical>)> = group
                    .slots
                    .iter()
                    .zip(group.members.iter())
                    .filter_map(|(slot, member)| Some((member.clone()?, slot.rect(group.area))))
                    .collect();
                if !updates.is_empty() {
                    let _ = server.place_floating_snap_coupled(&group.output, &updates);
                }
                changed = true;
            }
            for (slot, member) in group.slots.iter().zip(group.members.iter_mut()) {
                let Some(mapping) = member.as_ref() else {
                    continue;
                };
                let expected = slot.rect(group.area);
                let valid = server.window(mapping.id()).is_some_and(|w| {
                    eligible(w)
                        && w.matches_mapping(mapping)
                        && w.output_identity().as_ref() == Some(&group.output)
                        && w.floating_snap().is_some_and(|fs| fs.slot == expected)
                });
                if !valid {
                    *member = None;
                    changed = true;
                }
            }
        }
        let before = self.groups.len();
        self.groups.retain(|g| g.live_count() > 0);
        changed || self.groups.len() != before
    }

    fn sync_dividers(&self, server: &mut WaylandServer) -> bool {
        let mut views = Vec::new();
        for group in &self.groups {
            let dividers: Vec<SnapDivider> = group
                .seams()
                .into_iter()
                .map(|seam| SnapDivider {
                    hit: seam.hit,
                    axis: seam.axis,
                    windows: seam.windows,
                })
                .collect();
            if !dividers.is_empty() {
                views.push(SnapDividerView {
                    output: group.output.clone(),
                    dividers,
                });
            }
        }
        server.set_snap_dividers(views)
    }

    fn handle_divider_drag(&mut self, server: &mut WaylandServer) -> bool {
        let Some(drag) = server.take_snap_divider_drag() else {
            return false;
        };
        let Some(group) = self.groups.iter_mut().find(|g| g.output == drag.output) else {
            return false;
        };
        let seams = group.seams();
        let Some(seam) = seams.get(drag.index).filter(|s| s.axis == drag.axis) else {
            return false;
        };

        match seam.axis {
            DividerAxis::Vertical => {
                let wanted = (drag.location.x - f64::from(group.area.loc.x)).round() as i32;
                let mut min_x = 0;
                let mut max_x = group.area.size.w;
                for &idx in &seam.neg_slots {
                    let s = group.slots[idx];
                    let h = (s.y2 - s.y1).max(1);
                    let mut min_w = MIN_SLOT_EXTENT.min((seam.coord - s.x1).max(1));
                    if let Some(win) = group.members[idx]
                        .as_ref()
                        .and_then(|m| server.window(m.id()))
                    {
                        let c = win.size_constraints();
                        min_w = min_w.max(c.constrain((1, h).into()).w);
                        let max_w = c.constrain((group.area.size.w, h).into()).w;
                        max_x = max_x.min(s.x1.saturating_add(max_w));
                    }
                    min_x = min_x.max(s.x1.saturating_add(min_w));
                }
                for &idx in &seam.pos_slots {
                    let s = group.slots[idx];
                    let h = (s.y2 - s.y1).max(1);
                    let mut min_w = MIN_SLOT_EXTENT.min((s.x2 - seam.coord).max(1));
                    if let Some(win) = group.members[idx]
                        .as_ref()
                        .and_then(|m| server.window(m.id()))
                    {
                        let c = win.size_constraints();
                        min_w = min_w.max(c.constrain((1, h).into()).w);
                        let max_w = c.constrain((group.area.size.w, h).into()).w;
                        min_x = min_x.max(s.x2.saturating_sub(max_w));
                    }
                    max_x = max_x.min(s.x2.saturating_sub(min_w));
                }
                if min_x > max_x {
                    return false;
                }
                let base = wanted.clamp(min_x, max_x);
                let span = (base - min_x).max(max_x - base);
                let mut chosen = None;
                for d in 0..=span {
                    for cand in [base.saturating_add(d), base.saturating_sub(d)] {
                        if cand < min_x || cand > max_x {
                            continue;
                        }
                        let ok = seam.neg_slots.iter().all(|&i| {
                            let s = group.slots[i];
                            let req: Size<i32, Logical> =
                                ((cand - s.x1).max(1), (s.y2 - s.y1).max(1)).into();
                            group.members[i]
                                .as_ref()
                                .and_then(|m| server.window(m.id()))
                                .is_none_or(|w| w.size_constraints().constrain(req) == req)
                        }) && seam.pos_slots.iter().all(|&i| {
                            let s = group.slots[i];
                            let req: Size<i32, Logical> =
                                ((s.x2 - cand).max(1), (s.y2 - s.y1).max(1)).into();
                            group.members[i]
                                .as_ref()
                                .and_then(|m| server.window(m.id()))
                                .is_none_or(|w| w.size_constraints().constrain(req) == req)
                        });
                        if ok {
                            chosen = Some(cand);
                            break;
                        }
                    }
                    if chosen.is_some() {
                        break;
                    }
                }
                let Some(next_x) = chosen.filter(|&x| x != seam.coord) else {
                    return false;
                };
                let mut updates = Vec::new();
                for &idx in &seam.neg_slots {
                    let mut s = group.slots[idx];
                    s.x2 = next_x;
                    if let Some(m) = &group.members[idx] {
                        updates.push((m.clone(), s.rect(group.area)));
                    }
                }
                for &idx in &seam.pos_slots {
                    let mut s = group.slots[idx];
                    s.x1 = next_x;
                    if let Some(m) = &group.members[idx] {
                        updates.push((m.clone(), s.rect(group.area)));
                    }
                }
                if server
                    .place_floating_snap_coupled(&group.output, &updates)
                    .is_ok()
                {
                    for &idx in &seam.neg_slots {
                        group.slots[idx].x2 = next_x;
                    }
                    for &idx in &seam.pos_slots {
                        group.slots[idx].x1 = next_x;
                    }
                    return true;
                }
                false
            }
            DividerAxis::Horizontal => {
                let wanted = (drag.location.y - f64::from(group.area.loc.y)).round() as i32;
                let mut min_y = 0;
                let mut max_y = group.area.size.h;
                for &idx in &seam.neg_slots {
                    let s = group.slots[idx];
                    let w = (s.x2 - s.x1).max(1);
                    let mut min_h = MIN_SLOT_EXTENT.min((seam.coord - s.y1).max(1));
                    if let Some(win) = group.members[idx]
                        .as_ref()
                        .and_then(|m| server.window(m.id()))
                    {
                        let c = win.size_constraints();
                        min_h = min_h.max(c.constrain((w, 1).into()).h);
                        let max_h = c.constrain((w, group.area.size.h).into()).h;
                        max_y = max_y.min(s.y1.saturating_add(max_h));
                    }
                    min_y = min_y.max(s.y1.saturating_add(min_h));
                }
                for &idx in &seam.pos_slots {
                    let s = group.slots[idx];
                    let w = (s.x2 - s.x1).max(1);
                    let mut min_h = MIN_SLOT_EXTENT.min((s.y2 - seam.coord).max(1));
                    if let Some(win) = group.members[idx]
                        .as_ref()
                        .and_then(|m| server.window(m.id()))
                    {
                        let c = win.size_constraints();
                        min_h = min_h.max(c.constrain((w, 1).into()).h);
                        let max_h = c.constrain((w, group.area.size.h).into()).h;
                        min_y = min_y.max(s.y2.saturating_sub(max_h));
                    }
                    max_y = max_y.min(s.y2.saturating_sub(min_h));
                }
                if min_y > max_y {
                    return false;
                }
                let base = wanted.clamp(min_y, max_y);
                let span = (base - min_y).max(max_y - base);
                let mut chosen = None;
                for d in 0..=span {
                    for cand in [base.saturating_add(d), base.saturating_sub(d)] {
                        if cand < min_y || cand > max_y {
                            continue;
                        }
                        let ok = seam.neg_slots.iter().all(|&i| {
                            let s = group.slots[i];
                            let req: Size<i32, Logical> =
                                ((s.x2 - s.x1).max(1), (cand - s.y1).max(1)).into();
                            group.members[i]
                                .as_ref()
                                .and_then(|m| server.window(m.id()))
                                .is_none_or(|w| w.size_constraints().constrain(req) == req)
                        }) && seam.pos_slots.iter().all(|&i| {
                            let s = group.slots[i];
                            let req: Size<i32, Logical> =
                                ((s.x2 - s.x1).max(1), (s.y2 - cand).max(1)).into();
                            group.members[i]
                                .as_ref()
                                .and_then(|m| server.window(m.id()))
                                .is_none_or(|w| w.size_constraints().constrain(req) == req)
                        });
                        if ok {
                            chosen = Some(cand);
                            break;
                        }
                    }
                    if chosen.is_some() {
                        break;
                    }
                }
                let Some(next_y) = chosen.filter(|&y| y != seam.coord) else {
                    return false;
                };
                let mut updates = Vec::new();
                for &idx in &seam.neg_slots {
                    let mut s = group.slots[idx];
                    s.y2 = next_y;
                    if let Some(m) = &group.members[idx] {
                        updates.push((m.clone(), s.rect(group.area)));
                    }
                }
                for &idx in &seam.pos_slots {
                    let mut s = group.slots[idx];
                    s.y1 = next_y;
                    if let Some(m) = &group.members[idx] {
                        updates.push((m.clone(), s.rect(group.area)));
                    }
                }
                if server
                    .place_floating_snap_coupled(&group.output, &updates)
                    .is_ok()
                {
                    for &idx in &seam.neg_slots {
                        group.slots[idx].y2 = next_y;
                    }
                    for &idx in &seam.pos_slots {
                        group.slots[idx].y1 = next_y;
                    }
                    return true;
                }
                false
            }
        }
    }

    fn collect_assist_candidates(
        server: &WaylandServer,
        group: &SnapGroup,
        slot_rect: Rectangle<i32, Logical>,
        recent_order: &[WindowMapping],
    ) -> Vec<WindowMapping> {
        let mut seen = HashSet::new();
        recent_order
            .iter()
            .map(WindowMapping::id)
            .chain(server.stacked_windows().map(Window::id))
            .filter_map(|id| {
                let win = server.window(id)?;
                if !eligible(win)
                    || win.is_resizing()
                    || win.parent().is_some()
                    || win.output_identity().as_ref() != Some(&group.output)
                    || group.contains_id(id)
                    || win.size_constraints().constrain(slot_rect.size) != slot_rect.size
                {
                    return None;
                }
                win.mapping()
            })
            .filter(|mapping| seen.insert(mapping.clone()))
            .take(MAX_ASSIST_CANDIDATES)
            .collect()
    }

    fn open_next_assist(
        &mut self,
        server: &mut WaylandServer,
        output: &WeakOutput,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) -> bool {
        let Some(group) = self.groups.iter().find(|g| &g.output == output) else {
            return self.clear_assist(server, shortcuts);
        };
        let Some(slot_index) = group.members.iter().position(Option::is_none) else {
            return self.clear_assist(server, shortcuts);
        };
        let slot_rect = group.slots[slot_index].rect(group.area);
        let candidates = Self::collect_assist_candidates(server, group, slot_rect, recent_order);
        if candidates.is_empty() {
            return self.clear_assist(server, shortcuts);
        }
        let selected = 0;
        let anchor_focus = server.keyboard_focus().cloned();
        let changed = server.set_snap_assist(Some(SnapAssistView {
            output: output.clone(),
            slot: slot_rect,
            candidates: candidates.clone(),
            selected,
        }));
        shortcuts.set_snap_assist(true);
        self.assist = Some(AssistSession {
            output: output.clone(),
            slot_index,
            slot_rect,
            candidates,
            selected,
            anchor_focus,
        });
        changed
    }

    fn refresh_assist(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
        switching_active: bool,
    ) -> bool {
        let pressed = server.take_snap_assist_press();
        let dismissed = server.take_snap_assist_dismissed();
        if dismissed {
            return self.clear_assist(server, shortcuts);
        }
        if let Some(chosen) = pressed {
            return self.accept_assist_candidate(server, chosen, shortcuts, recent_order);
        }
        let Some(assist) = &mut self.assist else {
            return false;
        };
        if !server.input_active()
            || server.session_locked()
            || switching_active
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.keyboard_handoff_pending()
            || server.keyboard_shortcuts_inhibited()
            || server.keyboard_focus() != assist.anchor_focus.as_ref()
        {
            return self.clear_assist(server, shortcuts);
        }
        let Some(group) = self.groups.iter().find(|g| g.output == assist.output) else {
            return self.clear_assist(server, shortcuts);
        };
        if group.members.get(assist.slot_index) != Some(&None) {
            return self.clear_assist(server, shortcuts);
        }
        let slot_rect = group.slots[assist.slot_index].rect(group.area);
        let candidates = Self::collect_assist_candidates(server, group, slot_rect, recent_order);
        if candidates.is_empty() {
            return self.clear_assist(server, shortcuts);
        }
        let current_target = assist.candidates.get(assist.selected).cloned();
        let selected = current_target
            .and_then(|m| candidates.iter().position(|c| *c == m))
            .unwrap_or_else(|| assist.selected.min(candidates.len() - 1));
        if assist.slot_rect != slot_rect
            || assist.candidates != candidates
            || assist.selected != selected
        {
            assist.slot_rect = slot_rect;
            assist.candidates = candidates.clone();
            assist.selected = selected;
            return server.set_snap_assist(Some(SnapAssistView {
                output: assist.output.clone(),
                slot: slot_rect,
                candidates,
                selected,
            }));
        }
        false
    }

    fn accept_assist_candidate(
        &mut self,
        server: &mut WaylandServer,
        chosen: WindowMapping,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) -> bool {
        let Some(assist) = self.assist.take() else {
            return false;
        };
        shortcuts.set_snap_assist(false);
        let Some(group_idx) = self.groups.iter().position(|g| g.output == assist.output) else {
            server.set_snap_assist(None);
            return false;
        };
        let (output, slot_rect) = {
            let group = &self.groups[group_idx];
            if group.members.get(assist.slot_index) != Some(&None) {
                server.set_snap_assist(None);
                return false;
            }
            (
                group.output.clone(),
                group.slots[assist.slot_index].rect(group.area),
            )
        };
        if apply(server, &output, chosen.clone(), slot_rect) {
            let _ = server.execute_window_operation(chosen.id(), WindowOperation::Focus);
            self.groups[group_idx].members[assist.slot_index] = Some(chosen);
            self.open_next_assist(server, &output, shortcuts, recent_order);
            self.sync_dividers(server);
            return true;
        }
        self.open_next_assist(server, &output, shortcuts, recent_order);
        self.sync_dividers(server);
        false
    }

    pub fn assist_key(
        &mut self,
        server: &mut WaylandServer,
        key: Key,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) -> bool {
        let Some(assist) = &mut self.assist else {
            return false;
        };
        match key {
            Key::Cancel => self.clear_assist(server, shortcuts),
            Key::Confirm => {
                let chosen = assist.candidates[assist.selected].clone();
                self.accept_assist_candidate(server, chosen, shortcuts, recent_order)
            }
            Key::Group(_) => false,
            Key::Move(direction) => {
                let len = assist.candidates.len();
                if len <= 1 {
                    return false;
                }
                let cols = assist_cols(assist.slot_rect, len);
                let next = match direction {
                    Direction::Left => (assist.selected + len - 1) % len,
                    Direction::Right => (assist.selected + 1) % len,
                    Direction::Up => assist.selected.checked_sub(cols).unwrap_or(assist.selected),
                    Direction::Down => {
                        if assist.selected + cols < len {
                            assist.selected + cols
                        } else {
                            assist.selected
                        }
                    }
                };
                if next != assist.selected {
                    assist.selected = next;
                    return server.set_snap_assist(Some(SnapAssistView {
                        output: assist.output.clone(),
                        slot: assist.slot_rect,
                        candidates: assist.candidates.clone(),
                        selected: next,
                    }));
                }
                false
            }
        }
    }

    fn record_template_snap(
        &mut self,
        server: &mut WaylandServer,
        target: SnapTarget<'_>,
        template: &[(i32, i32, i32, i32)],
        slot_in_group: usize,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) {
        let slots: Vec<LocalSlot> = template
            .iter()
            .map(|&part| LocalSlot::from_grid(target.area.size, part))
            .collect();
        let prev_group = self
            .groups
            .iter()
            .position(|g| &g.output == target.output)
            .map(|idx| self.groups.remove(idx));

        // If an existing group already uses a customized split layout whose slot at
        // `slot_in_group` still matches the target destination, preserve its custom ratios.
        let use_slots = if let Some(ref prev) = prev_group
            && prev.area == target.area
            && prev.slots.len() == slots.len()
            && prev.slots[slot_in_group] == slots[slot_in_group]
        {
            prev.slots.clone()
        } else {
            slots
        };

        let mut used = HashSet::new();
        used.insert(target.mapping.id().clone());
        let mut members = vec![None; use_slots.len()];
        members[slot_in_group] = Some(target.mapping);

        for (idx, slot) in use_slots.iter().enumerate() {
            if idx == slot_in_group {
                continue;
            }
            let rect = slot.rect(target.area);
            let existing = prev_group
                .as_ref()
                .and_then(|prev| prev.members.get(idx)?.clone())
                .filter(|m| {
                    !used.contains(m.id())
                        && server.window(m.id()).is_some_and(|w| {
                            eligible(w)
                                && w.matches_mapping(m)
                                && w.output_identity().as_ref() == Some(target.output)
                                && w.floating_snap().is_some_and(|fs| fs.slot == rect)
                        })
                })
                .or_else(|| {
                    server.stacked_windows().find_map(|w| {
                        if used.contains(w.id())
                            || !eligible(w)
                            || w.output_identity().as_ref() != Some(target.output)
                            || w.floating_snap().is_none_or(|fs| fs.slot != rect)
                        {
                            return None;
                        }
                        w.mapping()
                    })
                });
            if let Some(found) = existing {
                used.insert(found.id().clone());
                members[idx] = Some(found);
            }
        }

        self.groups.push(SnapGroup {
            output: target.output.clone(),
            area: target.area,
            slots: use_slots,
            members,
        });

        if target.open_assist {
            self.open_next_assist(server, target.output, shortcuts, recent_order);
        } else {
            self.clear_assist(server, shortcuts);
        }
        self.sync_dividers(server);
    }

    fn record_edge_snap(
        &mut self,
        server: &mut WaylandServer,
        target: SnapTarget<'_>,
        zone: EdgeZone,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) {
        let has_other_at = |part: (i32, i32, i32, i32)| {
            let target_rect = cell(target.area, part);
            server.stacked_windows().any(|w| {
                w.id() != target.mapping.id()
                    && eligible(w)
                    && w.output_identity().as_ref() == Some(target.output)
                    && w.floating_snap().is_some_and(|fs| fs.slot == target_rect)
            })
        };
        let (template, slot_idx): (&[(i32, i32, i32, i32)], usize) = match zone {
            EdgeZone::LeftHalf => {
                if has_other_at((6, 0, 12, 2)) || has_other_at((6, 2, 12, 4)) {
                    (EDGE_TEMPLATE_LEFT_STACK_RIGHT, 0)
                } else {
                    (EDGE_TEMPLATE_HALVES, 0)
                }
            }
            EdgeZone::RightHalf => {
                if has_other_at((0, 0, 6, 2)) || has_other_at((0, 2, 6, 4)) {
                    (EDGE_TEMPLATE_RIGHT_STACK_LEFT, 2)
                } else {
                    (EDGE_TEMPLATE_HALVES, 1)
                }
            }
            EdgeZone::TopRight if has_other_at((0, 0, 6, 4)) => (EDGE_TEMPLATE_LEFT_STACK_RIGHT, 1),
            EdgeZone::BottomRight if has_other_at((0, 0, 6, 4)) => {
                (EDGE_TEMPLATE_LEFT_STACK_RIGHT, 2)
            }
            EdgeZone::TopLeft if has_other_at((6, 0, 12, 4)) => (EDGE_TEMPLATE_RIGHT_STACK_LEFT, 0),
            EdgeZone::BottomLeft if has_other_at((6, 0, 12, 4)) => {
                (EDGE_TEMPLATE_RIGHT_STACK_LEFT, 1)
            }
            EdgeZone::TopLeft => (EDGE_TEMPLATE_QUADRANTS, 0),
            EdgeZone::TopRight => (EDGE_TEMPLATE_QUADRANTS, 1),
            EdgeZone::BottomLeft => (EDGE_TEMPLATE_QUADRANTS, 2),
            EdgeZone::BottomRight => (EDGE_TEMPLATE_QUADRANTS, 3),
            EdgeZone::TopMaximize => return,
        };
        self.record_template_snap(server, target, template, slot_idx, shortcuts, recent_order);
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
        let mut changed = self.clear_assist(server, shortcuts);
        let delta = drag.location - drag.start;
        if delta.x.abs().max(delta.y.abs()) < 8.0 {
            self.active_edge = None;
            changed |= server.set_snap_picker(None);
            changed |= server.set_edge_snap(None);
            return changed;
        }
        let Some(window) = server.window(&drag.window).filter(|w| eligible(w)) else {
            return changed | self.clear(server, shortcuts);
        };
        let Some(identity) = window.output_identity() else {
            return changed | self.clear(server, shortcuts);
        };
        let Some((_, out_cfg)) = server.outputs().find(|(o, _)| o.downgrade() == identity) else {
            return changed | self.clear(server, shortcuts);
        };
        let bounds = out_cfg.bounds();
        let Some(work_area) = super::window_work_area(&server.layout_view(), window) else {
            return changed | self.clear(server, shortcuts);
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
                changed |= picker_changed && server.set_snap_picker(Some(flyout.view.clone()));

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
        changed |= server.set_snap_picker(None);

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
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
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
            if let Some(index) = hit(&picker.view, drop.location)
                && let Some(destination) = picker.view.cells[index].destination
            {
                let applied = apply(
                    server,
                    &picker.view.output,
                    picker.mapping.clone(),
                    destination,
                );
                if applied
                    && let Some((group_idx, &(start, _))) = picker
                        .group_ranges
                        .iter()
                        .enumerate()
                        .find(|(_, (s, e))| index >= *s && index < *e)
                {
                    self.record_template_snap(
                        server,
                        SnapTarget {
                            output: &picker.view.output,
                            area: picker.area,
                            mapping: picker.mapping.clone(),
                            open_assist: true,
                        },
                        picker.templates[group_idx],
                        index - start,
                        shortcuts,
                        recent_order,
                    );
                }
                return applied;
            }
        }

        // 2. Aero Snap Edge / Corner drop (TopMaximize falls through to maximize_floating_drop)
        let delta = drop.location - drop.start;
        if delta.x.abs().max(delta.y.abs()) < 8.0 {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        }
        let Some(window) = server.window(&drop.window).filter(|w| eligible(w)) else {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        };
        let Some(identity) = window.output_identity() else {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        };
        let Some((_, out_cfg)) = server.outputs().find(|(o, _)| o.downgrade() == identity) else {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        };
        let Some(work_area) = super::window_work_area(&server.layout_view(), window) else {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        };
        let prev_zone = prev_edge
            .filter(|(owner, _)| *owner == drop.mapping())
            .map(|(_, zone)| zone);
        let Some(zone) = detect_edge_zone(out_cfg.bounds(), drop.location, pointer, prev_zone)
        else {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        };
        let Some(part) = zone.bounds() else {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        };
        let destination = cell(work_area, part);
        if window.size_constraints().constrain(destination.size) != destination.size {
            self.reconcile_groups(server);
            self.sync_dividers(server);
            return false;
        }
        let applied = apply(server, &identity, drop.mapping(), destination);
        if applied {
            self.record_edge_snap(
                server,
                SnapTarget {
                    output: &identity,
                    area: work_area,
                    mapping: drop.mapping(),
                    open_assist: true,
                },
                zone,
                shortcuts,
                recent_order,
            );
        }
        applied
    }

    pub fn key(
        &mut self,
        server: &mut WaylandServer,
        key: Key,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) -> bool {
        let Some(picker) = self.picker.as_mut().filter(|picker| picker.view.keyboard) else {
            return false;
        };
        let view = &mut picker.view;
        let selected = view.selected.unwrap();
        match key {
            Key::Cancel => self.clear(server, shortcuts),
            Key::Confirm => self.confirm(server, shortcuts, selected, recent_order),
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

    pub fn press(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        recent_order: &[WindowMapping],
    ) -> bool {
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
            return self.confirm(server, shortcuts, index, recent_order);
        }
        false
    }

    fn confirm(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        cell_index: usize,
        recent_order: &[WindowMapping],
    ) -> bool {
        let picker = self.picker.take().unwrap();
        shortcuts.set_snap_picker(false);
        server.set_snap_picker(None);
        if let Some(destination) = picker.view.cells[cell_index].destination
            && apply(
                server,
                &picker.view.output,
                picker.mapping.clone(),
                destination,
            )
            && let Some((group_idx, &(start, _))) = picker
                .group_ranges
                .iter()
                .enumerate()
                .find(|(_, (s, e))| cell_index >= *s && cell_index < *e)
        {
            self.record_template_snap(
                server,
                SnapTarget {
                    output: &picker.view.output,
                    area: picker.area,
                    mapping: picker.mapping,
                    open_assist: true,
                },
                picker.templates[group_idx],
                cell_index - start,
                shortcuts,
                recent_order,
            );
        }
        true
    }

    pub fn keyboard_snap(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        direction: Direction,
        recovery: &mut Vec<WindowId>,
        shortcuts: &Shortcuts,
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
        let mode = window.mode();
        let constraints = window.size_constraints();
        let current_snap = window.floating_snap();
        self.clear_assist(server, shortcuts);

        if mode == WindowMode::Maximized {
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
                    let zone = if direction == Direction::Left {
                        EdgeZone::LeftHalf
                    } else {
                        EdgeZone::RightHalf
                    };
                    let dest = cell(area, zone.bounds().unwrap());
                    if constraints.constrain(dest.size) != dest.size {
                        return Err(LayoutError::ConstraintConflict);
                    }
                    let outcome = server.execute_window_operation(
                        target,
                        WindowOperation::SetMode(WindowModeAction::Restore),
                    )?;
                    server.stage_post_unmaximize_snap(&mapping, dest);
                    self.record_edge_snap(
                        server,
                        SnapTarget {
                            output: &output,
                            area,
                            mapping,
                            open_assist: false,
                        },
                        zone,
                        shortcuts,
                        &[],
                    );
                    if outcome != OperationOutcome::Unchanged && !recovery.contains(target) {
                        recovery.push(target.clone());
                    }
                    Ok(outcome)
                }
            };
        }

        let left_half = cell(area, (0, 0, 6, 4));
        let right_half = cell(area, (6, 0, 12, 4));
        let top_left = cell(area, (0, 0, 6, 2));
        let top_right = cell(area, (6, 0, 12, 2));
        let bottom_left = cell(area, (0, 2, 6, 4));
        let bottom_right = cell(area, (6, 2, 12, 4));

        #[derive(Clone, Copy)]
        enum NextSnap {
            Zone(EdgeZone, Rectangle<i32, Logical>),
            Unsnap,
            Maximize,
            Minimize,
            Unchanged,
        }

        let next = match current_snap.map(|s| s.slot) {
            None => match direction {
                Direction::Left => NextSnap::Zone(EdgeZone::LeftHalf, left_half),
                Direction::Right => NextSnap::Zone(EdgeZone::RightHalf, right_half),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Minimize,
            },
            Some(slot) if slot == left_half => match direction {
                Direction::Left => NextSnap::Unchanged,
                Direction::Right => NextSnap::Unsnap,
                Direction::Up => NextSnap::Zone(EdgeZone::TopLeft, top_left),
                Direction::Down => NextSnap::Zone(EdgeZone::BottomLeft, bottom_left),
            },
            Some(slot) if slot == right_half => match direction {
                Direction::Right => NextSnap::Unchanged,
                Direction::Left => NextSnap::Unsnap,
                Direction::Up => NextSnap::Zone(EdgeZone::TopRight, top_right),
                Direction::Down => NextSnap::Zone(EdgeZone::BottomRight, bottom_right),
            },
            Some(slot) if slot == top_left => match direction {
                Direction::Left => NextSnap::Unchanged,
                Direction::Right => NextSnap::Zone(EdgeZone::TopRight, top_right),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Zone(EdgeZone::LeftHalf, left_half),
            },
            Some(slot) if slot == top_right => match direction {
                Direction::Right => NextSnap::Unchanged,
                Direction::Left => NextSnap::Zone(EdgeZone::TopLeft, top_left),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Zone(EdgeZone::RightHalf, right_half),
            },
            Some(slot) if slot == bottom_left => match direction {
                Direction::Left => NextSnap::Unchanged,
                Direction::Right => NextSnap::Zone(EdgeZone::BottomRight, bottom_right),
                Direction::Up => NextSnap::Zone(EdgeZone::LeftHalf, left_half),
                Direction::Down => NextSnap::Unsnap,
            },
            Some(slot) if slot == bottom_right => match direction {
                Direction::Right => NextSnap::Unchanged,
                Direction::Left => NextSnap::Zone(EdgeZone::BottomLeft, bottom_left),
                Direction::Up => NextSnap::Zone(EdgeZone::RightHalf, right_half),
                Direction::Down => NextSnap::Unsnap,
            },
            Some(_) => match direction {
                Direction::Left => NextSnap::Zone(EdgeZone::LeftHalf, left_half),
                Direction::Right => NextSnap::Zone(EdgeZone::RightHalf, right_half),
                Direction::Up => NextSnap::Maximize,
                Direction::Down => NextSnap::Unsnap,
            },
        };

        match next {
            NextSnap::Unchanged => Ok(OperationOutcome::Unchanged),
            NextSnap::Zone(zone, dest) => {
                let res = server.place_floating_snap(&output, mapping.clone(), dest)?;
                self.record_edge_snap(
                    server,
                    SnapTarget {
                        output: &output,
                        area,
                        mapping,
                        open_assist: false,
                    },
                    zone,
                    shortcuts,
                    &[],
                );
                Ok(res)
            }
            NextSnap::Unsnap => {
                let snap = current_snap.unwrap();
                let size = constraints.constrain(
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
                let res =
                    server.unsnap_floating_window(&output, mapping, Rectangle::new(loc, size))?;
                self.reconcile_groups(server);
                self.sync_dividers(server);
                Ok(res)
            }
            NextSnap::Maximize => {
                let outcome = server.execute_window_operation(
                    target,
                    WindowOperation::SetMode(WindowModeAction::SetMaximized(true)),
                )?;
                if outcome != OperationOutcome::Unchanged && !recovery.contains(target) {
                    recovery.push(target.clone());
                }
                self.reconcile_groups(server);
                self.sync_dividers(server);
                Ok(outcome)
            }
            NextSnap::Minimize => {
                let outcome =
                    server.execute_window_operation(target, WindowOperation::SetMinimized(true))?;
                self.reconcile_groups(server);
                self.sync_dividers(server);
                Ok(outcome)
            }
        }
    }
}
