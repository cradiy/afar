use std::{
    cell::RefCell,
    collections::HashMap,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        input::InputTime,
        renderer::{element::Id, utils::CommitCounter},
    },
    input::pointer::AxisFrame,
    output::WeakOutput,
    utils::{Logical, Point, Rectangle},
};

use super::{
    Appearance, SceneElement, State, WaylandServer, Window, WindowId, WindowMapping,
    WindowOperation,
    appearance::{AppearanceRenderer, Shape},
    background::OverlayBlur,
    desktop_icon::AppIconSlot,
    overlay::{
        CARD_HOVER, OUTLINE, Overlay, OverlayGeometry, PANEL, PANEL_GLASS, accent_from, color,
    },
    text::{LabelCache, MonogramCache},
};

const RAIL_WIDTH: f64 = 10.0;
const DRAWER_RADIUS: u32 = 12;
const ROW_RADIUS: u32 = 8;
const PEEK_DURATION: Duration = Duration::from_millis(1100);

#[derive(PartialEq, Eq)]
pub struct WindowTabGroup {
    pub members: Vec<WindowMapping>,
    pub selected: usize,
}

impl WindowTabGroup {
    pub const WIDTH: i32 = 10;
}

#[derive(PartialEq)]
struct RenderKey {
    rect_bits: [u64; 4],
    scale_bits: [u64; 2],
    origin: Point<i32, Logical>,
    selected: usize,
    hovered_open: bool,
    hovered_row: Option<usize>,
    expand_milli: i32,
    highlight_milli: i32,
    appearance: Appearance,
    has_blur: bool,
    titles: Vec<Option<String>>,
}

struct RenderCache {
    revision: CommitCounter,
    last_key: Option<RenderKey>,
    tick_ids: Vec<Id>,
    panel_bg_id: Id,
    panel_border_id: Id,
    sel_bg_id: Id,
    sel_border_id: Id,
    sel_bar_id: Id,
    hover_bg_id: Id,
    count_bg_id: Id,
    blur: OverlayBlur,
    icon_slot: AppIconSlot,
    monogram: MonogramCache,
    header_label: LabelCache,
    count_label: LabelCache,
    row_labels: Vec<LabelCache>,
}

impl RenderCache {
    fn new(count: usize) -> Self {
        Self {
            revision: CommitCounter::default(),
            last_key: None,
            tick_ids: (0..count).map(|_| Id::new()).collect(),
            panel_bg_id: Id::new(),
            panel_border_id: Id::new(),
            sel_bg_id: Id::new(),
            sel_border_id: Id::new(),
            sel_bar_id: Id::new(),
            hover_bg_id: Id::new(),
            count_bg_id: Id::new(),
            blur: OverlayBlur::default(),
            icon_slot: AppIconSlot::default(),
            monogram: MonogramCache::default(),
            header_label: LabelCache::default(),
            count_label: LabelCache::default(),
            row_labels: (0..count).map(|_| LabelCache::default()).collect(),
        }
    }

    fn sync_member_count(&mut self, count: usize) {
        while self.tick_ids.len() < count {
            self.tick_ids.push(Id::new());
        }
        self.tick_ids.truncate(count);
        while self.row_labels.len() < count {
            self.row_labels.push(LabelCache::default());
        }
        self.row_labels.truncate(count);
    }
}

pub(super) struct Group {
    layout: WindowTabGroup,
    expand_pos: f64,
    expand_vel: f64,
    highlight_pos: f64,
    highlight_vel: f64,
    sampled: Option<Instant>,
    peek_until: Option<Instant>,
    cache: RefCell<RenderCache>,
}

impl Group {
    fn new(layout: WindowTabGroup) -> Self {
        let count = layout.members.len();
        let selected = layout.selected as f64;
        Self {
            layout,
            expand_pos: 0.0,
            expand_vel: 0.0,
            highlight_pos: selected,
            highlight_vel: 0.0,
            sampled: None,
            peek_until: None,
            cache: RefCell::new(RenderCache::new(count)),
        }
    }

    pub(super) fn member(&self, index: usize) -> &WindowMapping {
        &self.layout.members[index]
    }
}

#[derive(Default)]
pub(super) struct OutputTabs {
    groups: Vec<Group>,
    by_window: HashMap<WindowId, (usize, usize)>,
}

impl WaylandServer {
    pub fn set_window_tabs(&mut self, output: &WeakOutput, groups: Vec<WindowTabGroup>) {
        self.state
            .tabs
            .retain(|head, _| self.state.outputs.get(head).is_some());
        if groups.is_empty() {
            if self.state.tabs.remove(output).is_none() {
                return;
            }
            if self
                .state
                .hovered_tab_strip
                .as_ref()
                .is_some_and(|(id, _)| {
                    self.state
                        .window(id)
                        .and_then(Window::output_identity)
                        .as_ref()
                        == Some(output)
                })
            {
                self.state.hovered_tab_strip = None;
                self.state.tab_scroll_accum = 0.0;
            }
        } else {
            let animate = self.state.animate_placements();
            let now = Instant::now();
            let hovered_win = self
                .state
                .hovered_tab_strip
                .as_ref()
                .map(|(id, _)| id.clone());
            let current = self.state.tabs.entry(output.clone()).or_default();
            if current.groups.iter().map(|group| &group.layout).eq(&groups) {
                return;
            }
            let mut old_groups: Vec<Option<Group>> = current.groups.drain(..).map(Some).collect();
            let mut by_window = HashMap::new();
            let next_groups: Vec<Group> = groups
                .into_iter()
                .enumerate()
                .map(|(index, layout)| {
                    for (member, mapping) in layout.members.iter().enumerate() {
                        by_window.insert(mapping.id().clone(), (index, member));
                    }
                    let matched = old_groups.iter_mut().find_map(|slot| {
                        let matches = slot.as_ref().is_some_and(|prev| {
                            prev.layout
                                .members
                                .iter()
                                .any(|m| layout.members.contains(m))
                        });
                        matches.then(|| slot.take().unwrap())
                    });
                    if let Some(mut prev) = matched {
                        let prev_selected_id =
                            prev.layout.members.get(prev.layout.selected).cloned();
                        let next_selected_id = layout.members.get(layout.selected).cloned();
                        prev.cache
                            .borrow_mut()
                            .sync_member_count(layout.members.len());
                        prev.layout = layout;
                        let max_idx = prev.layout.members.len().saturating_sub(1) as f64;
                        prev.highlight_pos = prev.highlight_pos.clamp(0.0, max_idx);
                        if !animate {
                            prev.highlight_pos = prev.layout.selected as f64;
                            prev.highlight_vel = 0.0;
                            let is_hovered = prev
                                .layout
                                .members
                                .get(prev.layout.selected)
                                .is_some_and(|m| hovered_win.as_ref() == Some(m.id()));
                            prev.expand_pos = if is_hovered { 1.0 } else { 0.0 };
                            prev.expand_vel = 0.0;
                            prev.peek_until = None;
                        } else if prev_selected_id != next_selected_id {
                            prev.peek_until = Some(now + PEEK_DURATION);
                            prev.sampled.get_or_insert(now);
                        }
                        prev
                    } else {
                        let mut group = Group::new(layout);
                        let is_hovered = group
                            .layout
                            .members
                            .get(group.layout.selected)
                            .is_some_and(|m| hovered_win.as_ref() == Some(m.id()));
                        if is_hovered && !animate {
                            group.expand_pos = 1.0;
                        } else if is_hovered {
                            group.sampled = Some(now);
                        }
                        group
                    }
                })
                .collect();
            *current = OutputTabs {
                groups: next_groups,
                by_window,
            };
        }
        self.state.tabs_changed();
    }

    pub fn clear_window_tabs(&mut self) {
        if !self.state.tabs.is_empty() {
            self.state.tabs.clear();
            self.state.hovered_tab_strip = None;
            self.state.tab_scroll_accum = 0.0;
            self.state.tabs_changed();
        }
    }

    pub fn window_tab_press(&mut self, button: u32) -> bool {
        if self.state.tabs.is_empty()
            || !self.input_active()
            || self.session_locked()
            || self.pointer_grabbed()
        {
            return false;
        }
        let Some(hit) = self
            .cursor_position()
            .and_then(|point| self.state.tab_under(point))
        else {
            return false;
        };
        match button {
            0x110 | 0x112 => {
                self.state.notify_activity();
                if let Some(target) = hit
                    && self
                        .window(target.id())
                        .is_some_and(|window| window.matches_mapping(&target))
                {
                    let operation = if button == 0x112 {
                        WindowOperation::Close
                    } else {
                        WindowOperation::Focus
                    };
                    if let Err(error) = self.execute_window_operation(target.id(), operation) {
                        log::debug!(target: "afar::layout", "Could not handle window tab click: {error}");
                    }
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn window_tab_axis(&mut self, frame: &AxisFrame) -> bool {
        if self.state.tabs.is_empty()
            || !self.input_active()
            || self.session_locked()
            || self.pointer_grabbed()
        {
            return false;
        }
        let Some(point) = self.cursor_position() else {
            return false;
        };
        let Some(members) = self.state.tab_group_members_under(point) else {
            return false;
        };
        let (members, selected) = members;
        let delta = if frame.axis.1.abs() >= frame.axis.0.abs() {
            frame.axis.1
        } else {
            frame.axis.0
        };
        if delta == 0.0 {
            return true;
        }
        self.state.tab_scroll_accum += delta;
        let threshold = 15.0;
        let mut next = selected as isize;
        while self.state.tab_scroll_accum >= threshold {
            self.state.tab_scroll_accum -= threshold;
            next += 1;
        }
        while self.state.tab_scroll_accum <= -threshold {
            self.state.tab_scroll_accum += threshold;
            next -= 1;
        }
        let clamped = next.clamp(0, members.len().saturating_sub(1) as isize) as usize;
        if clamped != selected {
            let target = &members[clamped];
            if self
                .window(target.id())
                .is_some_and(|window| window.matches_mapping(target))
            {
                let _ = self.execute_window_operation(target.id(), WindowOperation::Focus);
            }
        }
        true
    }
}

impl State {
    pub(super) fn set_hovered_tab_strip(&mut self, next: Option<(WindowId, Option<usize>)>) {
        if self.hovered_tab_strip == next {
            return;
        }
        let prev_win = self.hovered_tab_strip.as_ref().map(|(id, _)| id.clone());
        let next_win = next.as_ref().map(|(id, _)| id.clone());
        self.hovered_tab_strip = next;
        if prev_win != next_win {
            self.tab_scroll_accum = 0.0;
            let animate = self.animate_placements();
            let now = Instant::now();
            for tabs in self.tabs.values_mut() {
                for group in &mut tabs.groups {
                    let active_id = group
                        .layout
                        .members
                        .get(group.layout.selected)
                        .map(WindowMapping::id);
                    let now_hovered = active_id.is_some_and(|id| next_win.as_ref() == Some(id));
                    if now_hovered {
                        group.peek_until = None;
                    }
                    if !animate {
                        group.expand_pos = if now_hovered { 1.0 } else { 0.0 };
                        group.expand_vel = 0.0;
                        group.sampled = None;
                    } else if active_id.is_some_and(|id| {
                        prev_win.as_ref() == Some(id) || next_win.as_ref() == Some(id)
                    }) {
                        group.sampled.get_or_insert(now);
                    }
                }
            }
        }
        self.output_update = true;
    }

    pub(super) fn advance_tabs(&mut self, now: Instant, speed: f64) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        let hovered_win = self.hovered_tab_strip.as_ref().map(|(id, _)| id.clone());
        let mut any_active = false;
        let mut any_changed = false;
        let omega = 28.0 * speed;

        for tabs in self.tabs.values_mut() {
            for group in &mut tabs.groups {
                let expired_at = group.peek_until.filter(|&until| now >= until);
                if expired_at.is_some() {
                    group.peek_until = None;
                    any_changed = true;
                }
                let is_hovered = group
                    .layout
                    .members
                    .get(group.layout.selected)
                    .is_some_and(|m| hovered_win.as_ref() == Some(m.id()));
                let want_expand = if is_hovered || group.peek_until.is_some() {
                    1.0
                } else {
                    0.0
                };
                let want_highlight = group.layout.selected as f64;

                let prev_time = group.sampled.replace(now);
                let prev_expand = group.expand_pos;
                let prev_highlight = group.highlight_pos;

                let step = |pos: f64, vel: f64, target: f64, dt: f64| {
                    if dt <= 0.0 {
                        return (pos, vel);
                    }
                    let decay = (-omega * dt).exp();
                    let off = pos - target;
                    let c = vel + omega * off;
                    (
                        target + (off + c * dt) * decay,
                        (vel - omega * c * dt) * decay,
                    )
                };

                if let Some(prev) = prev_time {
                    if let Some(until) = expired_at
                        && !is_hovered
                        && prev < until
                    {
                        let dt_open = until.duration_since(prev).as_secs_f64();
                        (group.expand_pos, group.expand_vel) =
                            step(group.expand_pos, group.expand_vel, 1.0, dt_open);
                        group.expand_pos = group.expand_pos.clamp(0.0, 1.0);
                        let dt_close = now.duration_since(until).as_secs_f64();
                        (group.expand_pos, group.expand_vel) =
                            step(group.expand_pos, group.expand_vel, 0.0, dt_close);
                    } else {
                        let dt = now.duration_since(prev).as_secs_f64();
                        (group.expand_pos, group.expand_vel) =
                            step(group.expand_pos, group.expand_vel, want_expand, dt);
                    }
                    group.expand_pos = group.expand_pos.clamp(0.0, 1.0);
                    let dt = now.duration_since(prev).as_secs_f64();
                    (group.highlight_pos, group.highlight_vel) =
                        step(group.highlight_pos, group.highlight_vel, want_highlight, dt);
                }

                let expand_moving = (group.expand_pos - want_expand).abs() >= 0.002
                    || group.expand_vel.abs() >= 0.01;
                let highlight_moving = (group.highlight_pos - want_highlight).abs() >= 0.002
                    || group.highlight_vel.abs() >= 0.01;

                if !expand_moving {
                    group.expand_pos = want_expand;
                    group.expand_vel = 0.0;
                }
                if !highlight_moving {
                    group.highlight_pos = want_highlight;
                    group.highlight_vel = 0.0;
                }

                if (group.expand_pos - prev_expand).abs() >= 0.0005
                    || (group.highlight_pos - prev_highlight).abs() >= 0.0005
                {
                    any_changed = true;
                }

                if expand_moving || highlight_moving || group.peek_until.is_some() {
                    any_active = true;
                } else {
                    group.sampled = None;
                }
            }
        }

        if any_changed {
            self.output_update = true;
        }
        any_active
    }

    pub(super) fn settle_tabs(&mut self, output: Option<&WeakOutput>) {
        let hovered_win = self.hovered_tab_strip.as_ref().map(|(id, _)| id.clone());
        for (head, tabs) in &mut self.tabs {
            if output.is_some_and(|target| target != head) {
                continue;
            }
            for group in &mut tabs.groups {
                let is_hovered = group
                    .layout
                    .members
                    .get(group.layout.selected)
                    .is_some_and(|m| hovered_win.as_ref() == Some(m.id()));
                group.peek_until = None;
                group.expand_pos = if is_hovered { 1.0 } else { 0.0 };
                group.expand_vel = 0.0;
                group.highlight_pos = group.layout.selected as f64;
                group.highlight_vel = 0.0;
                group.sampled = None;
            }
        }
    }

    fn tab_group_members_under(
        &self,
        point: Point<f64, Logical>,
    ) -> Option<(Vec<WindowMapping>, usize)> {
        let output = self
            .outputs
            .iter()
            .find(|output| output.configuration.bounds().contains(point))
            .map(|output| output.output.downgrade())?;
        let tabs = self.tabs.get(&output)?;
        for group in &tabs.groups {
            let selected_mapping = group.layout.members.get(group.layout.selected)?;
            let window = self.window(selected_mapping.id())?;
            if !window.matches_mapping(selected_mapping)
                || window.is_minimized()
                || !window.accepts_normal_operation()
                || window.scrolling_origin().is_none()
            {
                continue;
            }
            let Some(window_rect) = window.appearance_rect() else {
                continue;
            };
            let was_open = self
                .hovered_tab_strip
                .as_ref()
                .is_some_and(|(id, _)| id == window.id());
            if group.hit_test(window_rect, was_open, point).is_some() {
                return Some((group.layout.members.clone(), group.layout.selected));
            }
        }
        None
    }

    fn tabs_changed(&mut self) {
        self.output_update = true;
        self.refresh_window_suspensions();
        self.refresh_pointer(InputTime::now());
    }

    fn tab_group(&self, window: &Window) -> Option<(&Group, usize)> {
        if self.tabs.is_empty()
            || window.is_minimized()
            || !window.accepts_normal_operation()
            || window.scrolling_origin().is_none()
        {
            return None;
        }
        let output = self.tabs.get(&window.output_identity()?)?;
        let &(index, member) = output.by_window.get(window.id())?;
        let group = &output.groups[index];
        window
            .matches_mapping(&group.layout.members[member])
            .then_some((group, member))
    }

    pub(super) fn tab_focus_replacement(&self, window: &Window) -> Option<WindowId> {
        let focused = self.window(self.focused_window()?)?;
        if self.window_branch_root(focused).id() != window.id() {
            return None;
        }
        let (group, index) = self.tab_group(window)?;
        let output = &window.output;
        group.layout.members[index + 1..]
            .iter()
            .chain(group.layout.members[..index].iter().rev())
            .find_map(|mapping| {
                let window = self.window(mapping.id())?;
                (window.matches_mapping(mapping)
                    && &window.output == output
                    && !window.is_minimized()
                    && window.accepts_normal_operation()
                    && window.scrolling_origin().is_some())
                .then(|| window.id().clone())
            })
    }

    pub(super) fn select_tab(&mut self, focus: &WindowId) {
        let Some(window) = self.window(focus) else {
            return;
        };
        let root = self.window_branch_root(window);
        let Some((group, index)) = self.tab_group(root) else {
            return;
        };
        let old_selected = group.layout.selected;
        if old_selected != index {
            let output = root.output_identity().unwrap();
            let root_id = root.id().clone();
            let animate = self.animate_placements();
            let speed = self.animations.speed();
            let now = Instant::now();
            let was_hovered = self.hovered_tab_strip.as_ref().is_some_and(|(id, _)| {
                self.tabs[&output].groups[self.tabs[&output].by_window[&root_id].0]
                    .layout
                    .members
                    .iter()
                    .any(|m| m.id() == id)
            });
            let hovered_row = self.hovered_tab_strip.as_ref().and_then(|(_, row)| *row);
            let tabs = self.tabs.get_mut(&output).unwrap();
            let group_idx = tabs.by_window[&root_id].0;
            let group = &mut tabs.groups[group_idx];
            group.layout.selected = index;
            if !animate {
                group.highlight_pos = index as f64;
                group.highlight_vel = 0.0;
                group.expand_pos = if was_hovered { 1.0 } else { 0.0 };
                group.expand_vel = 0.0;
                group.peek_until = None;
            } else {
                if !was_hovered {
                    group.peek_until = Some(now + PEEK_DURATION);
                }
                group.sampled.get_or_insert(now);
            }
            if was_hovered {
                self.hovered_tab_strip = Some((root_id.clone(), hovered_row));
            }
            if animate
                && let Some(target_win) = self.windows.get_mut(&root_id.surface)
                && let Some(loc) = target_win.location
            {
                let shift = if index > old_selected { 12 } else { -12 };
                target_win.animate_from(
                    (loc.x, loc.y.saturating_add(shift)).into(),
                    now,
                    speed * 1.25,
                );
            }
            self.tabs_changed();
        }
    }

    pub(super) fn tab_hidden<'a>(&'a self, mut window: &'a Window) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        while let Some(parent) = window.parent() {
            let Some(ancestor) = self.window(parent) else {
                return false;
            };
            window = ancestor;
        }
        self.tab_group(window)
            .is_some_and(|(group, member)| member != group.layout.selected)
    }

    pub(super) fn tab_strip(&self, window: &Window) -> Option<(&Group, Rectangle<f64, Logical>)> {
        let (group, member) = self.tab_group(window)?;
        if member != group.layout.selected {
            return None;
        }
        let geometry = window.appearance_rect()?;
        Some((group, geometry))
    }
}

struct CollapsedTick {
    index: usize,
    rect: Rectangle<f64, Logical>,
    weight: f64,
}

struct CollapsedRail {
    ticks: Vec<CollapsedTick>,
}

impl CollapsedRail {
    fn compute(window_rect: Rectangle<f64, Logical>, total: usize, highlight: f64) -> Self {
        let cx = window_rect.loc.x - RAIL_WIDTH * 0.5;
        let needed = 22.0 + total.saturating_sub(1) as f64 * 15.0;
        let scale_y = ((window_rect.size.h - 8.0) / needed).clamp(0.30, 1.0);
        let active_h = (22.0 * scale_y).max(6.0);
        let inactive_h = (10.0 * scale_y).max(4.0);
        let gap = (5.0 * scale_y).max(2.0);

        let mut heights = Vec::with_capacity(total);
        let mut stack_h = 0.0;
        for index in 0..total {
            let weight = (1.0 - (index as f64 - highlight).abs()).clamp(0.0, 1.0);
            let h = inactive_h + (active_h - inactive_h) * weight;
            heights.push((h, weight));
            stack_h += h;
        }
        stack_h += total.saturating_sub(1) as f64 * gap;

        let mut y = window_rect.loc.y + (window_rect.size.h - stack_h) * 0.5;
        let mut ticks = Vec::with_capacity(total);
        for (index, (h, weight)) in heights.into_iter().enumerate() {
            let w = 4.0 + 1.5 * weight;
            ticks.push(CollapsedTick {
                index,
                rect: Rectangle::new((cx - w * 0.5, y).into(), (w, h).into()),
                weight,
            });
            y += h + gap;
        }
        Self { ticks }
    }
}

struct DrawerLayout {
    rail_trigger: Rectangle<f64, Logical>,
    panel: Rectangle<f64, Logical>,
    full_panel: Rectangle<f64, Logical>,
    show_header: bool,
    pad_x: f64,
    pad_y: f64,
    header_h: f64,
    rows_top: f64,
    row_h: f64,
    stride: f64,
    first: usize,
    count: usize,
}

impl DrawerLayout {
    fn compute(
        window_rect: Rectangle<f64, Logical>,
        total: usize,
        selected: usize,
        expand: f64,
    ) -> Self {
        let rail_x = window_rect.loc.x - RAIL_WIDTH;
        let rail_trigger = Rectangle::new(
            (rail_x, window_rect.loc.y).into(),
            (RAIL_WIDTH + 2.0, window_rect.size.h).into(),
        );
        let full_w = (window_rect.size.w * 0.58 + RAIL_WIDTH).clamp(44.0, 212.0);
        let show_header = window_rect.size.h >= 104.0 && full_w >= 96.0;
        let pad_x = if full_w >= 96.0 { 8.0 } else { 4.0 };
        let pad_y = 8.0;
        let header_h = if show_header { 20.0 } else { 0.0 };
        let header_gap = if show_header { 6.0 } else { 0.0 };
        let max_inner = (window_rect.size.h - pad_y * 2.0 - header_h - header_gap).max(14.0);
        let row_h = 26.0_f64.min(max_inner);
        let row_gap = 4.0;
        let avail_rows_h =
            (window_rect.size.h - 8.0 - pad_y * 2.0 - header_h - header_gap).max(row_h);
        let stride = row_h + row_gap;
        let count = (((avail_rows_h + row_gap) / stride).floor() as usize).clamp(1, total);
        let first = selected.saturating_sub(count / 2).min(total - count);
        let rows_h = count as f64 * stride - row_gap;
        let panel_h = (pad_y * 2.0 + header_h + header_gap + rows_h).min(window_rect.size.h);
        let panel_top = window_rect.loc.y + (window_rect.size.h - panel_h) * 0.5;
        let current_w = RAIL_WIDTH + (full_w - RAIL_WIDTH) * expand.clamp(0.0, 1.0);
        let panel = Rectangle::new((rail_x, panel_top).into(), (current_w, panel_h).into());
        let full_panel = Rectangle::new((rail_x, panel_top).into(), (full_w, panel_h).into());
        let rows_top = panel_top + pad_y + header_h + header_gap;

        Self {
            rail_trigger,
            panel,
            full_panel,
            show_header,
            pad_x,
            pad_y,
            header_h,
            rows_top,
            row_h,
            stride,
            first,
            count,
        }
    }

    fn range(&self) -> std::ops::Range<usize> {
        self.first..self.first + self.count
    }

    fn row_rect(&self, index: usize) -> Rectangle<f64, Logical> {
        let y = self.rows_top + (index - self.first) as f64 * self.stride;
        let w = (self.panel.size.w - self.pad_x * 2.0).max(6.0);
        Rectangle::new(
            (self.panel.loc.x + self.pad_x, y).into(),
            (w, self.row_h).into(),
        )
    }

    fn row_hit_rect(&self, index: usize) -> Rectangle<f64, Logical> {
        let y = self.rows_top + (index - self.first) as f64 * self.stride - 2.0;
        Rectangle::new(
            (self.full_panel.loc.x, y).into(),
            (self.full_panel.size.w, self.row_h + 4.0).into(),
        )
    }
}

fn clean_app_label(app_id: Option<&str>) -> String {
    let Some(raw) = app_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Application".to_owned();
    };
    let tail = raw.strip_suffix(".desktop").unwrap_or(raw);
    let stem = tail.rsplit('.').next().unwrap_or(tail);
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Application".to_owned(),
    }
}

impl Group {
    pub(super) fn hit_test(
        &self,
        window_rect: Rectangle<f64, Logical>,
        was_open: bool,
        point: Point<f64, Logical>,
    ) -> Option<Option<usize>> {
        let total = self.layout.members.len();
        let drawer = DrawerLayout::compute(window_rect, total, self.layout.selected, 1.0);
        let in_rail = drawer.rail_trigger.contains(point);
        let in_drawer = was_open && Shape::contains(drawer.full_panel, DRAWER_RADIUS, point);
        if !in_rail && !in_drawer {
            return None;
        }
        if let Some(row) = drawer
            .range()
            .find(|&idx| drawer.row_hit_rect(idx).contains(point))
        {
            return Some(Some(row));
        }
        if in_rail {
            let rail = CollapsedRail::compute(window_rect, total, self.highlight_pos);
            if let Some(tick) = rail.ticks.iter().find(|tick| {
                let hit = Rectangle::new(
                    (drawer.rail_trigger.loc.x, tick.rect.loc.y - 2.5).into(),
                    (drawer.rail_trigger.size.w, tick.rect.size.h + 5.0).into(),
                );
                hit.contains(point)
            }) {
                return Some(Some(tick.index));
            }
        }
        Some(None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_elements<R: AppearanceRenderer>(
        &self,
        state: &State,
        renderer: &mut R,
        elements: &mut Vec<SceneElement<R>>,
        window_id: &WindowId,
        window_rect: Rectangle<f64, Logical>,
        geometry: OverlayGeometry,
        programs: &R::Programs,
        blur_programs: Option<&R::BlurPrograms>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let total = self.layout.members.len();
        if total == 0 {
            return Ok(());
        }
        let (hovered_open, hovered_row) = match &state.hovered_tab_strip {
            Some((id, row)) if id == window_id => (true, *row),
            _ => (false, None),
        };
        let expand = if !state.animate_placements() {
            if hovered_open { 1.0 } else { 0.0 }
        } else {
            self.expand_pos.clamp(0.0, 1.0)
        };
        let highlight = if !state.animate_placements() {
            self.layout.selected as f64
        } else {
            self.highlight_pos
                .clamp(0.0, total.saturating_sub(1) as f64)
        };

        let titles = if expand > 0.02 {
            self.layout
                .members
                .iter()
                .map(|m| state.window(m.id()).and_then(Window::title))
                .collect()
        } else {
            Vec::new()
        };
        let render_key = RenderKey {
            rect_bits: [
                window_rect.loc.x.to_bits(),
                window_rect.loc.y.to_bits(),
                window_rect.size.w.to_bits(),
                window_rect.size.h.to_bits(),
            ],
            scale_bits: [geometry.scale.x.to_bits(), geometry.scale.y.to_bits()],
            origin: geometry.origin,
            selected: self.layout.selected,
            hovered_open,
            hovered_row,
            expand_milli: (expand * 1000.0).round() as i32,
            highlight_milli: (highlight * 1000.0).round() as i32,
            appearance: state.appearance,
            has_blur: blur_programs.is_some() && geometry.output.is_some(),
            titles,
        };

        let mut cache = self.cache.borrow_mut();
        cache.sync_member_count(total);
        if cache.last_key.as_ref() != Some(&render_key) {
            cache.revision.increment();
            cache.last_key = Some(render_key);
        }
        let revision = cache.revision;
        let overlay = Overlay::<R> {
            programs,
            blur: blur_programs,
            output: geometry.output,
            revision,
            target: geometry.target,
        };
        let accent = accent_from(state.appearance);

        // Remember: SceneElement vector is front-to-back! Push foreground elements FIRST,
        // then middle backgrounds, and BlurElement LAST so it captures the window behind it.
        let mut drawer_elements = Vec::new();

        if expand > 0.02 {
            let drawer_alpha = expand as f32;
            let drawer = DrawerLayout::compute(window_rect, total, self.layout.selected, expand);
            let panel_shape = geometry.shape(drawer.panel, DRAWER_RADIUS);

            // 1. Drawer top rim stroke (frontmost on the drawer)
            drawer_elements.push(overlay.stroke(
                &cache.panel_border_id,
                panel_shape,
                1.0,
                color(OUTLINE, drawer_alpha),
            ));

            // 2. Content inside the drawer (fades in smoothly during the second half of expansion)
            let content_alpha = ((expand - 0.28) / 0.72).clamp(0.0, 1.0) as f32;
            if content_alpha > 0.01 {
                if drawer.show_header
                    && let Some(active_win) = self
                        .layout
                        .members
                        .get(self.layout.selected)
                        .and_then(|m| state.window(m.id()))
                {
                    let header_y = drawer.panel.loc.y + drawer.pad_y;
                    let icon_size = 16;
                    let icon_x = drawer.panel.loc.x + drawer.pad_x + 2.0;
                    let icon_y = header_y + (drawer.header_h - f64::from(icon_size)) * 0.5;
                    let icon_rect = Rectangle::new(
                        (icon_x, icon_y).into(),
                        (f64::from(icon_size), f64::from(icon_size)).into(),
                    );
                    let phys_icon = Rectangle::new(
                        (icon_rect.loc - geometry.origin.to_f64()).to_physical(geometry.scale),
                        icon_rect.size.to_physical(geometry.scale),
                    );
                    let app_id = active_win.app_id();
                    let app_title = clean_app_label(app_id.as_deref());

                    if let Some(icon_el) = cache.icon_slot.render(
                        renderer,
                        active_win,
                        phys_icon,
                        icon_size,
                        geometry.scale,
                        content_alpha,
                    )? {
                        drawer_elements.push(icon_el);
                    } else {
                        let mono = cache.monogram.render(
                            app_id.as_deref().unwrap_or(""),
                            &app_title,
                            icon_size,
                            geometry.scale,
                        );
                        drawer_elements.push(mono.element(
                            renderer,
                            phys_icon.loc,
                            content_alpha,
                        )?);
                    }

                    // Count badge on header right
                    let count_text = total.to_string();
                    let pill_w = 22.0;
                    let pill_h = 16.0;
                    let pill_rect = Rectangle::new(
                        (
                            drawer.panel.loc.x + drawer.panel.size.w - drawer.pad_x - pill_w,
                            header_y + (drawer.header_h - pill_h) * 0.5,
                        )
                            .into(),
                        (pill_w, pill_h).into(),
                    );
                    if pill_rect.loc.x > icon_x + 24.0 {
                        if let Some(count_img) = cache.count_label.render(
                            &count_text,
                            pill_w as i32,
                            pill_h as i32,
                            10.5,
                            geometry.scale,
                            [224, 228, 246, 240],
                        ) {
                            let cw = f64::from(count_img.logical_size().w);
                            let cx = pill_rect.loc.x + (pill_w - cw) * 0.5;
                            let phys_loc = (Point::<f64, Logical>::from((cx, pill_rect.loc.y))
                                - geometry.origin.to_f64())
                            .to_physical(geometry.scale);
                            drawer_elements.push(count_img.element(
                                renderer,
                                phys_loc,
                                content_alpha,
                            )?);
                        }
                        drawer_elements.push(overlay.fill(
                            &cache.count_bg_id,
                            geometry.shape(pill_rect, 8),
                            color([0.92, 0.94, 1.0, 0.12], content_alpha),
                        ));
                    }

                    // App title label between icon and count pill
                    let title_left = icon_x + f64::from(icon_size) + 6.0;
                    let title_max_w = (pill_rect.loc.x - 6.0 - title_left).floor() as i32;
                    if title_max_w >= 16
                        && let Some(hdr_img) = cache.header_label.render(
                            &app_title,
                            title_max_w,
                            drawer.header_h as i32,
                            11.5,
                            geometry.scale,
                            [198, 204, 226, 224],
                        )
                    {
                        let phys_loc = (Point::<f64, Logical>::from((title_left, header_y))
                            - geometry.origin.to_f64())
                        .to_physical(geometry.scale);
                        drawer_elements.push(hdr_img.element(renderer, phys_loc, content_alpha)?);
                    }
                }

                // Row titles
                for index in drawer.range() {
                    let row_rect = drawer.row_rect(index);
                    let selected = index == self.layout.selected;
                    let title = state
                        .window(self.layout.members[index].id())
                        .and_then(Window::title)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            state
                                .window(self.layout.members[index].id())
                                .and_then(Window::app_id)
                                .filter(|s| !s.trim().is_empty())
                        })
                        .unwrap_or_else(|| format!("Window {}", index + 1));

                    let text_left = row_rect.loc.x + 10.0;
                    let text_max_w = (row_rect.size.w - 16.0).floor() as i32;
                    let text_color = if selected {
                        [248, 250, 255, 255]
                    } else if hovered_row == Some(index) {
                        [232, 236, 248, 248]
                    } else {
                        [188, 195, 216, 224]
                    };
                    if text_max_w >= 12
                        && let Some(label_img) = cache.row_labels[index].render(
                            &title,
                            text_max_w,
                            row_rect.size.h.round() as i32,
                            12.5,
                            geometry.scale,
                            text_color,
                        )
                    {
                        let phys_loc = (Point::<f64, Logical>::from((text_left, row_rect.loc.y))
                            - geometry.origin.to_f64())
                        .to_physical(geometry.scale);
                        drawer_elements.push(label_img.element(
                            renderer,
                            phys_loc,
                            content_alpha,
                        )?);
                    }
                }
            }

            // 3. Sliding active selection capsule & accent bar
            let clamped_hl = highlight.clamp(
                drawer.first as f64,
                (drawer.first + drawer.count.saturating_sub(1)) as f64,
            );
            let sel_y = drawer.rows_top + (clamped_hl - drawer.first as f64) * drawer.stride;
            let sel_w = (drawer.panel.size.w - drawer.pad_x * 2.0).max(6.0);
            let sel_rect = Rectangle::new(
                (drawer.panel.loc.x + drawer.pad_x, sel_y).into(),
                (sel_w, drawer.row_h).into(),
            );
            let bar_h = (drawer.row_h - 10.0).max(6.0);
            let bar_rect = Rectangle::new(
                (
                    sel_rect.loc.x + 3.0,
                    sel_rect.loc.y + (drawer.row_h - bar_h) * 0.5,
                )
                    .into(),
                (3.0, bar_h).into(),
            );
            drawer_elements.push(overlay.fill(
                &cache.sel_bar_id,
                geometry.shape(bar_rect, 2),
                color(accent, drawer_alpha),
            ));
            let sel_shape = geometry.shape(sel_rect, ROW_RADIUS);
            drawer_elements.push(overlay.stroke(
                &cache.sel_border_id,
                sel_shape,
                1.0,
                color(accent, 0.48 * drawer_alpha),
            ));
            drawer_elements.push(overlay.fill(
                &cache.sel_bg_id,
                sel_shape,
                color(accent, 0.22 * drawer_alpha),
            ));

            // 4. Hovered non-selected row highlight
            if let Some(h_idx) = hovered_row
                && h_idx != self.layout.selected
                && drawer.range().contains(&h_idx)
            {
                let h_rect = drawer.row_rect(h_idx);
                drawer_elements.push(overlay.fill(
                    &cache.hover_bg_id,
                    geometry.shape(h_rect, ROW_RADIUS),
                    color(CARD_HOVER, 0.65 * drawer_alpha),
                ));
            }

            // 5. Frosted glass panel background + underlying BlurElement
            let bg = if overlay.has_blur() {
                PANEL_GLASS
            } else {
                PANEL
            };
            drawer_elements.push(overlay.fill(
                &cache.panel_bg_id,
                panel_shape,
                color(bg, drawer_alpha),
            ));
            if let Some(blur) = overlay.blur(&cache.blur, panel_shape, drawer_alpha) {
                drawer_elements.push(blur);
            }
        }

        // 6. Collapsed 6px luminous pill rail (visible whenever drawer is not fully expanded)
        if expand < 0.98 {
            let rail_alpha = ((1.0 - expand) / 0.98).clamp(0.0, 1.0) as f32;
            let rail = CollapsedRail::compute(window_rect, total, highlight);
            for tick in &rail.ticks {
                let w = tick.weight as f32;
                let inactive = [0.74, 0.78, 0.92, 0.42];
                let mixed = [
                    inactive[0] + (accent[0] - inactive[0]) * w,
                    inactive[1] + (accent[1] - inactive[1]) * w,
                    inactive[2] + (accent[2] - inactive[2]) * w,
                    inactive[3] + (1.0 - inactive[3]) * w,
                ];
                let radius = (tick.rect.size.w.min(tick.rect.size.h) * 0.5).ceil() as u32;
                elements.push(overlay.fill(
                    &cache.tick_ids[tick.index],
                    geometry.shape(tick.rect, radius.max(2)),
                    color(mixed, rail_alpha),
                ));
            }
        }

        elements.extend(drawer_elements);
        Ok(())
    }
}
