use std::{cell::RefCell, collections::HashMap, time::Instant};

use smithay::{
    backend::{
        input::{ButtonState, InputTime},
        renderer::{element::Id, utils::CommitCounter},
    },
    input::pointer::{
        AxisFrame, ButtonEvent, CursorIcon, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    output::WeakOutput,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size},
};

use super::{
    CursorImage, InputActivity, SceneElement, State, WaylandServer, WindowId, WindowMapping,
    WlSurface,
    appearance::{AppearanceRenderer, Shape},
    background::OverlayBlur,
    desktop_icon::AppIconSlot,
    overlay::{self, Overlay, OverlayGeometry, start_fade},
    text::{LabelCache, MonogramCache},
    transition::{Fade, interpolate_rect},
};

#[derive(Clone, PartialEq, Eq)]
pub struct SnapCell {
    pub tile: Rectangle<i32, Logical>,
    pub destination: Option<Rectangle<i32, Logical>>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SnapPickerView {
    pub output: WeakOutput,
    pub panel: Rectangle<i32, Logical>,
    pub groups: Vec<Rectangle<i32, Logical>>,
    pub cells: Vec<SnapCell>,
    pub selected: Option<usize>,
    pub keyboard: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct EdgeSnapView {
    pub output: WeakOutput,
    pub bar: Option<Rectangle<i32, Logical>>,
    pub destination: Option<Rectangle<i32, Logical>>,
    pub origin: Option<Rectangle<i32, Logical>>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SnapAssistView {
    pub output: WeakOutput,
    pub slot: Rectangle<i32, Logical>,
    pub candidates: Vec<WindowMapping>,
    pub selected: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DividerAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SnapDivider {
    pub hit: Rectangle<i32, Logical>,
    pub axis: DividerAxis,
    pub windows: Vec<WindowId>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SnapDividerView {
    pub output: WeakOutput,
    pub dividers: Vec<SnapDivider>,
}

#[derive(Clone, Debug)]
pub struct SnapDividerDrag {
    pub output: WeakOutput,
    pub index: usize,
    pub axis: DividerAxis,
    pub start: Point<f64, Logical>,
    pub location: Point<f64, Logical>,
    pub finished: bool,
}

struct AssistCardCache {
    card: Id,
    edge: Id,
    well: Id,
    icon: AppIconSlot,
    monogram: MonogramCache,
    title: LabelCache,
}

impl Default for AssistCardCache {
    fn default() -> Self {
        Self {
            card: Id::new(),
            edge: Id::new(),
            well: Id::new(),
            icon: AppIconSlot::default(),
            monogram: MonogramCache::default(),
            title: LabelCache::default(),
        }
    }
}

struct AssistOverlayState {
    view: Option<SnapAssistView>,
    panel: Id,
    panel_edge: Id,
    panel_shadow: Id,
    panel_blur: OverlayBlur,
    highlight: Id,
    caches: RefCell<HashMap<WindowMapping, AssistCardCache>>,
    hovered: Option<usize>,
    pressed: Option<WindowMapping>,
    dismissed: bool,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
}

impl Default for AssistOverlayState {
    fn default() -> Self {
        Self {
            view: None,
            panel: Id::new(),
            panel_edge: Id::new(),
            panel_shadow: Id::new(),
            panel_blur: OverlayBlur::default(),
            highlight: Id::new(),
            caches: RefCell::new(HashMap::new()),
            hovered: None,
            pressed: None,
            dismissed: false,
            open: false,
            opacity: 0.,
            fade: None,
        }
    }
}

impl AssistOverlayState {
    fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.opacity > 0.
            && self
                .view
                .as_ref()
                .is_some_and(|v| output == Some(&v.output))
    }

    fn clear(&mut self) -> bool {
        let had = self.view.take().is_some() || self.opacity > 0.;
        self.hovered = None;
        self.pressed = None;
        self.dismissed = false;
        self.open = false;
        self.opacity = 0.;
        self.fade = None;
        self.caches.borrow_mut().clear();
        had
    }

    fn settle(&mut self, output: Option<&WeakOutput>) -> bool {
        if self
            .view
            .as_ref()
            .is_none_or(|v| output.is_some_and(|head| &v.output != head))
        {
            return false;
        }
        self.fade = None;
        if self.open {
            self.opacity = 1.;
        } else {
            self.clear();
        }
        true
    }

    fn advance(&mut self, now: Instant, speed: f64) -> (bool, bool) {
        let Some((from, fade)) = &mut self.fade else {
            return (false, false);
        };
        let target = if self.open { 1. } else { 0. };
        if fade.sample(now, speed) {
            self.opacity = target + (*from - target) * fade.rendered as f32;
            (true, true)
        } else {
            if self.open {
                self.opacity = 1.;
                self.fade = None;
            } else {
                self.clear();
            }
            (true, false)
        }
    }
}

struct AssistGrid {
    panel: Rectangle<f64, Logical>,
    cards: Vec<(usize, Rectangle<f64, Logical>)>,
}

impl AssistGrid {
    fn compute(slot: Rectangle<i32, Logical>, count: usize) -> Self {
        let panel = inset_rect(slot.to_f64(), 6.0);
        if count == 0 || panel.size.w < 48.0 || panel.size.h < 48.0 {
            return Self {
                panel,
                cards: Vec::new(),
            };
        }
        let pad = 14.0_f64.min(panel.size.w.min(panel.size.h) * 0.1);
        let gap = 12.0_f64.min(pad);
        let avail_w = (panel.size.w - pad * 2.0).max(24.0);
        let avail_h = (panel.size.h - pad * 2.0).max(24.0);
        let max_cols = ((avail_w / 148.0).floor() as usize).clamp(1, 3);
        let cols = count.min(max_cols).max(1);
        let max_rows = ((avail_h / 108.0).floor() as usize).clamp(1, 3);
        let visible = count.min(cols * max_rows);
        let rows = visible.div_ceil(cols).max(1);
        let card_w = ((avail_w - gap * (cols as f64 - 1.0)) / cols as f64).clamp(40.0, 236.0);
        let card_h = ((avail_h - gap * (rows as f64 - 1.0)) / rows as f64).clamp(36.0, 164.0);
        let total_w = card_w * cols as f64 + gap * (cols as f64 - 1.0);
        let total_h = card_h * rows as f64 + gap * (rows as f64 - 1.0);
        let start_x = panel.loc.x + (panel.size.w - total_w) * 0.5;
        let start_y = panel.loc.y + (panel.size.h - total_h) * 0.5;

        let mut cards = Vec::with_capacity(visible);
        for idx in 0..visible {
            let col = (idx % cols) as f64;
            let row = (idx / cols) as f64;
            let rect = Rectangle::new(
                (
                    start_x + col * (card_w + gap),
                    start_y + row * (card_h + gap),
                )
                    .into(),
                (card_w, card_h).into(),
            );
            cards.push((idx, rect));
        }
        Self { panel, cards }
    }
}

struct DividerOverlayState {
    views: Vec<SnapDividerView>,
    hovered: Option<(WeakOutput, usize)>,
    dragging: Option<SnapDividerDrag>,
    finished: Option<SnapDividerDrag>,
    track: Id,
    pill: Id,
}

impl Default for DividerOverlayState {
    fn default() -> Self {
        Self {
            views: Vec::new(),
            hovered: None,
            dragging: None,
            finished: None,
            track: Id::new(),
            pill: Id::new(),
        }
    }
}

impl DividerOverlayState {
    fn active_divider(&self, output: Option<&WeakOutput>) -> Option<&SnapDivider> {
        let (target_out, index) = self
            .dragging
            .as_ref()
            .map(|d| (&d.output, d.index))
            .or_else(|| self.hovered.as_ref().map(|(o, i)| (o, *i)))?;
        if output.is_some_and(|head| head != target_out) {
            return None;
        }
        self.views
            .iter()
            .find(|v| &v.output == target_out)?
            .dividers
            .get(index)
    }

    fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.active_divider(output).is_some()
    }
}

struct EdgeOverlayState {
    view: Option<EdgeSnapView>,
    bar: Id,
    bar_edge: Id,
    bar_blur: OverlayBlur,
    bar_open: bool,
    bar_opacity: f32,
    bar_fade: Option<(f32, Fade)>,
    preview: Id,
    preview_edge: Id,
    preview_blur: OverlayBlur,
    destination: Option<Rectangle<f64, Logical>>,
    motion: Option<EdgeMotion>,
}

struct EdgeMotion {
    from: (Rectangle<f64, Logical>, f32),
    to: (Rectangle<f64, Logical>, f32),
    fade: Fade,
}

impl EdgeMotion {
    fn sample(&self) -> (Rectangle<f64, Logical>, f32) {
        let t = self.fade.rendered;
        (
            interpolate_rect(self.to.0, self.from.0, t),
            self.to.1 + (self.from.1 - self.to.1) * t as f32,
        )
    }
}

impl Default for EdgeOverlayState {
    fn default() -> Self {
        Self {
            view: None,
            bar: Id::new(),
            bar_edge: Id::new(),
            bar_blur: OverlayBlur::default(),
            bar_open: false,
            bar_opacity: 0.,
            bar_fade: None,
            preview: Id::new(),
            preview_edge: Id::new(),
            preview_blur: OverlayBlur::default(),
            destination: None,
            motion: None,
        }
    }
}

impl EdgeOverlayState {
    fn preview(&self) -> Option<(Rectangle<f64, Logical>, f32)> {
        self.motion
            .as_ref()
            .map(EdgeMotion::sample)
            .or_else(|| self.destination.map(|rect| (rect, 1.)))
    }

    fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.view
            .as_ref()
            .is_some_and(|v| output == Some(&v.output))
            && (self.bar_opacity > 0. || self.preview().is_some_and(|(_, a)| a > 0.))
    }

    fn clear(&mut self) -> bool {
        let had = self.view.take().is_some()
            || self.bar_opacity > 0.
            || self.destination.is_some()
            || self.motion.is_some();
        self.bar_open = false;
        self.bar_opacity = 0.;
        self.bar_fade = None;
        self.destination = None;
        self.motion = None;
        had
    }

    fn settle(&mut self, output: Option<&WeakOutput>) -> bool {
        if self
            .view
            .as_ref()
            .is_none_or(|v| output.is_some_and(|head| &v.output != head))
        {
            return false;
        }
        self.bar_fade = None;
        self.motion = None;
        self.bar_opacity = if self.bar_open { 1. } else { 0. };
        if !self.bar_open && self.destination.is_none() {
            self.view = None;
        }
        true
    }

    fn advance(&mut self, now: Instant, speed: f64) -> (bool, bool) {
        let mut dirty = false;
        if let Some((from, fade)) = &mut self.bar_fade {
            dirty = true;
            let target = if self.bar_open { 1. } else { 0. };
            if fade.sample(now, speed) {
                self.bar_opacity = target + (*from - target) * fade.rendered as f32;
            } else {
                self.bar_opacity = target;
                self.bar_fade = None;
            }
        }
        if let Some(motion) = &mut self.motion {
            dirty = true;
            if !motion.fade.sample(now, speed) {
                self.motion = None;
            }
        }
        if !self.bar_open
            && self.bar_fade.is_none()
            && self.destination.is_none()
            && self.motion.is_none()
        {
            self.view = None;
        }
        let running = self.bar_fade.is_some() || self.motion.is_some();
        (dirty, running)
    }
}

pub(super) struct SnapOverlay {
    view: Option<SnapPickerView>,
    panel: Id,
    panel_blur: OverlayBlur,
    edge: Id,
    shadow: Id,
    preview: Id,
    preview_blur: OverlayBlur,
    preview_edge: Id,
    groups: Vec<Id>,
    cells: Vec<[Id; 2]>,
    revision: CommitCounter,
    pressed: Option<(Point<f64, Logical>, u32)>,
    hovered_point: Option<Point<f64, Logical>>,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
    destination: Option<Rectangle<f64, Logical>>,
    preview_motion: Option<PreviewMotion>,
    edge_snap: EdgeOverlayState,
    assist: AssistOverlayState,
    dividers: DividerOverlayState,
}

struct PreviewMotion {
    from: (Rectangle<f64, Logical>, f32),
    to: (Rectangle<f64, Logical>, f32),
    from_weights: Vec<f32>,
    fade: Fade,
}

impl PreviewMotion {
    fn sample(&self) -> (Rectangle<f64, Logical>, f32) {
        let t = self.fade.rendered;
        (
            interpolate_rect(self.to.0, self.from.0, t),
            self.to.1 + (self.from.1 - self.to.1) * t as f32,
        )
    }
}

impl SnapOverlay {
    fn picker_visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.opacity > 0.
            && self
                .view
                .as_ref()
                .is_some_and(|view| output == Some(&view.output))
    }

    pub(super) fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.picker_visible_on(output)
            || self.edge_snap.visible_on(output)
            || self.assist.visible_on(output)
            || self.dividers.visible_on(output)
    }

    pub(super) fn clear(&mut self) -> bool {
        let edge_cleared = self.edge_snap.clear();
        let assist_cleared = self.assist.clear();
        let div_cleared = !self.dividers.views.is_empty();
        self.dividers.views.clear();
        self.dividers.hovered = None;
        self.dividers.dragging = None;
        self.dividers.finished = None;
        self.clear_picker() || edge_cleared || assist_cleared || div_cleared
    }

    fn clear_picker(&mut self) -> bool {
        self.pressed = None;
        self.hovered_point = None;
        self.open = false;
        self.opacity = 0.;
        self.fade = None;
        self.destination = None;
        self.preview_motion = None;
        self.view.take().is_some()
    }

    pub(super) fn settle(&mut self, output: Option<&WeakOutput>) {
        if self.edge_snap.settle(output) {
            self.revision.increment();
        }
        if self.assist.settle(output) {
            self.revision.increment();
        }
        if self
            .view
            .as_ref()
            .is_none_or(|view| output.is_some_and(|head| &view.output != head))
        {
            return;
        }
        self.preview_motion = None;
        self.fade = None;
        if self.open {
            self.opacity = 1.;
            self.revision.increment();
        } else {
            self.clear_picker();
        }
    }

    fn preview(&self) -> Option<(Rectangle<f64, Logical>, f32)> {
        self.preview_motion
            .as_ref()
            .map(PreviewMotion::sample)
            .or_else(|| self.destination.map(|rect| (rect, 1.)))
    }

    fn cell_emphasis(&self, index: usize) -> f32 {
        let target = if self.view.as_ref().is_some_and(|view| {
            view.selected == Some(index)
                && view
                    .cells
                    .get(index)
                    .is_some_and(|cell| cell.destination.is_some())
        }) {
            1.
        } else {
            0.
        };
        self.preview_motion.as_ref().map_or(target, |motion| {
            let from = motion.from_weights.get(index).copied().unwrap_or(0.);
            target + (from - target) * motion.fade.rendered as f32
        })
    }

    pub(super) fn advance(&mut self, now: Instant, speed: f64) -> bool {
        let (edge_dirty, edge_running) = self.edge_snap.advance(now, speed);
        let (assist_dirty, assist_running) = self.assist.advance(now, speed);
        let picker_dirty = self.fade.is_some() || self.preview_motion.is_some();
        if edge_dirty || assist_dirty || picker_dirty {
            self.revision.increment();
        }
        if let Some((from, fade)) = &mut self.fade {
            let target = if self.open { 1. } else { 0. };
            if fade.sample(now, speed) {
                self.opacity = target + (*from - target) * fade.rendered as f32;
            } else if self.open {
                self.opacity = 1.;
                self.fade = None;
            } else {
                self.clear_picker();
                return edge_running || assist_running;
            }
        }
        if let Some(motion) = &mut self.preview_motion
            && !motion.fade.sample(now, speed)
        {
            self.preview_motion = None;
        }
        self.fade.is_some() || self.preview_motion.is_some() || edge_running || assist_running
    }
}

impl Default for SnapOverlay {
    fn default() -> Self {
        Self {
            view: None,
            panel: Id::new(),
            panel_blur: OverlayBlur::default(),
            edge: Id::new(),
            shadow: Id::new(),
            preview: Id::new(),
            preview_blur: OverlayBlur::default(),
            preview_edge: Id::new(),
            groups: Vec::new(),
            cells: Vec::new(),
            revision: CommitCounter::default(),
            pressed: None,
            hovered_point: None,
            open: false,
            opacity: 0.,
            fade: None,
            destination: None,
            preview_motion: None,
            edge_snap: EdgeOverlayState::default(),
            assist: AssistOverlayState::default(),
            dividers: DividerOverlayState::default(),
        }
    }
}

struct DividerGrab {
    start: GrabStartData<State>,
}

impl PointerGrab<State> for DividerGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        if let Some(drag) = &mut data.snap_overlay.dividers.dragging {
            drag.location = event.location;
            data.snap_overlay.revision.increment();
            data.output_update = true;
        }
        handle.motion(data, None, event);
    }
    fn relative_motion(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        _: &RelativeMotionEvent,
    ) {
    }
    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        if event.button == self.start.button && event.state == ButtonState::Released {
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }
    fn axis(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: AxisFrame) {}
    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
    }
    fn start_data(&self) -> &GrabStartData<State> {
        &self.start
    }
    fn unset(&mut self, data: &mut State) {
        if let Some(mut drag) = data.snap_overlay.dividers.dragging.take() {
            drag.finished = true;
            data.snap_overlay.dividers.finished = Some(drag);
        }
        data.snap_overlay.dividers.hovered = None;
        data.snap_overlay.revision.increment();
        data.output_update = true;
        data.set_cursor_image(CursorImage::Named(CursorIcon::Default));
    }
    fn gesture_swipe_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeBeginEvent,
    ) {
    }
    fn gesture_swipe_update(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeUpdateEvent,
    ) {
    }
    fn gesture_swipe_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeEndEvent,
    ) {
    }
    fn gesture_pinch_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchBeginEvent,
    ) {
    }
    fn gesture_pinch_update(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchUpdateEvent,
    ) {
    }
    fn gesture_pinch_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchEndEvent,
    ) {
    }
    fn gesture_hold_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureHoldBeginEvent,
    ) {
    }
    fn gesture_hold_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureHoldEndEvent,
    ) {
    }
}

impl State {
    fn snap_divider_at(
        &self,
        point: Point<f64, Logical>,
    ) -> Option<(WeakOutput, usize, DividerAxis)> {
        if self.snap_overlay.dividers.views.is_empty()
            || self.session_lock.active()
            || self.input_activity != InputActivity::Enabled
            || self.switcher.visible_on(None)
            || self.snap_overlay.open
            || self.snap_overlay.assist.open
        {
            return None;
        }
        let mods = self.keyboard.modifier_state();
        if mods.alt || mods.ctrl || mods.logo {
            return None;
        }
        let view = self.snap_overlay.dividers.views.iter().find(|view| {
            self.outputs
                .get(&view.output)
                .is_some_and(|out| out.configuration.bounds().contains(point))
        })?;
        let (index, div) = view
            .dividers
            .iter()
            .enumerate()
            .find(|(_, div)| div.hit.to_f64().contains(point))?;
        self.divider_exposed_at(point, &div.windows)
            .then(|| (view.output.clone(), index, div.axis))
    }

    pub(super) fn snap_divider_blocks_pointer(&self, point: Point<f64, Logical>) -> bool {
        self.snap_divider_at(point).is_some()
    }
}

impl WaylandServer {
    pub fn has_snap_dividers(&self) -> bool {
        !self.state.snap_overlay.dividers.views.is_empty()
    }
    pub fn set_snap_assist(&mut self, view: Option<SnapAssistView>) -> bool {
        let animate = self.state.animate_placements();
        let assist = &mut self.state.snap_overlay.assist;
        if (assist.open && assist.view == view) || (!assist.open && view.is_none()) {
            return false;
        }
        let now = Instant::now();
        assist.pressed = None;
        assist.dismissed = false;
        assist.hovered = None;
        if let Some(next) = view {
            let same_head = assist
                .view
                .as_ref()
                .is_some_and(|prev| prev.output == next.output);
            if !same_head {
                assist.clear();
            } else {
                assist
                    .caches
                    .borrow_mut()
                    .retain(|mapping, _| next.candidates.contains(mapping));
            }
            if !assist.open {
                assist.open = true;
                if animate {
                    assist.fade = Some((assist.opacity, start_fade(now)));
                } else {
                    assist.opacity = 1.;
                }
            }
            assist.view = Some(next);
        } else if animate && assist.opacity > 0. {
            assist.open = false;
            assist.fade = Some((assist.opacity, start_fade(now)));
        } else {
            assist.clear();
        }
        self.state.snap_overlay.revision.increment();
        self.state.output_update = true;
        true
    }

    pub fn snap_assist_press(&mut self, button: u32) -> bool {
        let assist = &mut self.state.snap_overlay.assist;
        let Some(view) = assist
            .view
            .as_ref()
            .filter(|_| assist.open && assist.opacity > 0.)
        else {
            return false;
        };
        let Some(location) = self
            .state
            .pointer_present
            .then(|| self.state.pointer.current_location())
        else {
            return false;
        };
        let grid = AssistGrid::compute(view.slot, view.candidates.len());
        if Shape::contains(grid.panel, 16, location) {
            if button == 0x110
                && let Some((index, _)) = grid
                    .cards
                    .iter()
                    .find(|(_, card)| Shape::contains(*card, 11, location))
            {
                self.state.snap_overlay.assist.pressed = Some(view.candidates[*index].clone());
            }
            return true;
        }
        if button == 0x110 || button == 0x111 {
            self.state.snap_overlay.assist.dismissed = true;
        }
        false
    }

    pub fn take_snap_assist_press(&mut self) -> Option<WindowMapping> {
        self.state.snap_overlay.assist.pressed.take()
    }

    pub fn take_snap_assist_dismissed(&mut self) -> bool {
        std::mem::replace(&mut self.state.snap_overlay.assist.dismissed, false)
    }

    pub fn set_snap_dividers(&mut self, views: Vec<SnapDividerView>) -> bool {
        let div = &mut self.state.snap_overlay.dividers;
        if div.views == views {
            return false;
        }
        div.views = views;
        if div.dragging.is_none()
            && let Some((ref out, hovered)) = div.hovered
            && div
                .views
                .iter()
                .find(|v| &v.output == out)
                .is_none_or(|v| hovered >= v.dividers.len())
        {
            div.hovered = None;
        }
        self.state.snap_overlay.revision.increment();
        self.state.output_update = true;
        true
    }

    pub(super) fn refresh_snap_divider_hover(&mut self, location: Point<f64, Logical>) {
        if self.pointer_grabbed() {
            return;
        }
        let found = self.state.snap_divider_at(location);
        let next = found.as_ref().map(|(out, idx, _)| (out.clone(), *idx));
        if self.state.snap_overlay.dividers.hovered != next {
            self.state.snap_overlay.dividers.hovered = next;
            let icon = match found.map(|(_, _, axis)| axis) {
                Some(DividerAxis::Vertical) => CursorIcon::EwResize,
                Some(DividerAxis::Horizontal) => CursorIcon::NsResize,
                None => CursorIcon::Default,
            };
            self.state.set_cursor_image(CursorImage::Named(icon));
            self.state.snap_overlay.revision.increment();
            self.state.output_update = true;
        }
    }

    pub fn begin_snap_divider_press(&mut self, button: u32, time: InputTime) -> bool {
        if button != 0x110
            || self.pointer_grabbed()
            || self.touch_grabbed()
            || self.window_interacting()
        {
            return false;
        }
        let Some(location) = self.cursor_position() else {
            return false;
        };
        let Some((output, index, axis)) = self.state.snap_divider_at(location) else {
            return false;
        };
        let serial = SERIAL_COUNTER.next_serial();
        self.state.snap_overlay.dividers.hovered = Some((output.clone(), index));
        self.state.snap_overlay.dividers.finished = None;
        self.state.snap_overlay.dividers.dragging = Some(SnapDividerDrag {
            output,
            index,
            axis,
            start: location,
            location,
            finished: false,
        });
        let icon = match axis {
            DividerAxis::Vertical => CursorIcon::EwResize,
            DividerAxis::Horizontal => CursorIcon::NsResize,
        };
        let pointer = self.state.pointer.clone();
        pointer.set_grab(
            &mut self.state,
            DividerGrab {
                start: GrabStartData {
                    focus: None,
                    button,
                    location,
                },
            },
            serial,
            Focus::Clear,
        );
        pointer.frame(&mut self.state);
        self.state.set_cursor_image(CursorImage::Named(icon));
        self.pointer_button(button, ButtonState::Pressed, time);
        self.state.snap_overlay.revision.increment();
        self.state.output_update = true;
        true
    }

    pub fn take_snap_divider_drag(&mut self) -> Option<SnapDividerDrag> {
        self.state
            .snap_overlay
            .dividers
            .finished
            .take()
            .or_else(|| self.state.snap_overlay.dividers.dragging.clone())
    }

    pub fn set_edge_snap(&mut self, view: Option<EdgeSnapView>) -> bool {
        let animate = self.state.animate_placements();
        let edge = &mut self.state.snap_overlay.edge_snap;
        let same_target = match (&edge.view, &view) {
            (None, None) => !edge.bar_open && edge.destination.is_none(),
            (Some(a), Some(b)) => {
                a.output == b.output && a.bar == b.bar && a.destination == b.destination
            }
            _ => false,
        };
        if same_target {
            return false;
        }
        let now = Instant::now();
        if let Some(next) = view {
            let same_head = edge
                .view
                .as_ref()
                .is_some_and(|prev| prev.output == next.output);
            if !same_head {
                edge.clear();
            }
            let bar_wanted = next.bar.is_some();
            if edge.bar_open != bar_wanted {
                edge.bar_open = bar_wanted;
                if animate {
                    edge.bar_fade = Some((edge.bar_opacity, start_fade(now)));
                } else {
                    edge.bar_opacity = if bar_wanted { 1. } else { 0. };
                    edge.bar_fade = None;
                }
            }
            let target_dest = next.destination.map(|r| r.to_f64());
            if edge.destination != target_dest {
                let current = edge.preview();
                edge.motion = if animate {
                    let start = current.or_else(|| {
                        let start_rect = next.origin.map(|r| r.to_f64()).or(target_dest)?;
                        Some((start_rect, 0.))
                    });
                    start.map(|from| EdgeMotion {
                        from,
                        to: target_dest.map_or((from.0, 0.), |rect| (rect, 1.)),
                        fade: start_fade(now),
                    })
                } else {
                    None
                };
                edge.destination = target_dest;
            }
            edge.view = Some(next);
        } else {
            if edge.bar_open {
                edge.bar_open = false;
                if animate && edge.bar_opacity > 0. {
                    edge.bar_fade = Some((edge.bar_opacity, start_fade(now)));
                } else {
                    edge.bar_opacity = 0.;
                    edge.bar_fade = None;
                }
            }
            if edge.destination.is_some() {
                if animate && let Some(current) = edge.preview() {
                    edge.motion = Some(EdgeMotion {
                        from: current,
                        to: (current.0, 0.),
                        fade: start_fade(now),
                    });
                } else {
                    edge.motion = None;
                }
                edge.destination = None;
            }
            if !animate {
                edge.clear();
            }
        }
        self.state.snap_overlay.revision.increment();
        self.state.output_update = true;
        true
    }

    pub fn set_snap_picker(&mut self, view: Option<SnapPickerView>) -> bool {
        let animate = self.state.animate_placements();
        let state = &mut self.state.snap_overlay;
        if (state.open && state.view == view) || (!state.open && view.is_none()) {
            return false;
        }
        let now = Instant::now();
        state.pressed = None;
        state.hovered_point = None;
        if let Some(view) = view {
            let same_head = state
                .view
                .as_ref()
                .is_some_and(|shown| shown.output == view.output);
            if !same_head {
                state.clear_picker();
            }
            if !state.open {
                state.open = true;
                if animate {
                    state.fade = Some((state.opacity, start_fade(now)));
                } else {
                    state.opacity = 1.;
                }
            }
            state
                .cells
                .resize_with(view.cells.len(), || [Id::new(), Id::new()]);
            state.groups.resize_with(view.groups.len(), Id::new);
            let destination = view
                .selected
                .and_then(|index| view.cells[index].destination)
                .map(|area| area.to_f64());
            if state.destination != destination {
                let current = state.preview();
                state.preview_motion = if animate {
                    current
                        .or_else(|| destination.map(|area| (area, 0.)))
                        .map(|from| PreviewMotion {
                            from,
                            to: destination.map_or((from.0, 0.), |area| (area, 1.)),
                            from_weights: (0..view.cells.len())
                                .map(|index| state.cell_emphasis(index))
                                .collect(),
                            fade: start_fade(now),
                        })
                } else {
                    None
                };
                state.destination = destination;
            }
            state.view = Some(view);
        } else if animate && state.opacity > 0. {
            state.open = false;
            state.fade = Some((state.opacity, start_fade(now)));
        } else {
            state.clear_picker();
        }
        state.revision.increment();
        self.state.output_update = true;
        true
    }

    pub(super) fn refresh_snap_picker_hover(&mut self, location: Point<f64, Logical>) {
        let state = &mut self.state.snap_overlay;
        if state.open && state.view.as_ref().is_some_and(|v| v.keyboard) {
            state.hovered_point = Some(location);
        }
        if state.assist.open
            && state.assist.opacity > 0.
            && let Some(view) = &state.assist.view
        {
            let grid = AssistGrid::compute(view.slot, view.candidates.len());
            let next = grid
                .cards
                .iter()
                .find(|(_, card)| Shape::contains(*card, 11, location))
                .map(|(idx, _)| *idx)
                .filter(|&idx| idx != view.selected);
            if state.assist.hovered != next {
                state.assist.hovered = next;
                state.revision.increment();
                self.state.output_update = true;
            }
        }
    }

    pub fn take_snap_picker_hover(&mut self) -> Option<Point<f64, Logical>> {
        self.state.snap_overlay.hovered_point.take()
    }

    pub fn snap_picker_press(&mut self, button: u32) -> bool {
        let Some(view) = self
            .state
            .snap_overlay
            .view
            .as_ref()
            .filter(|view| view.keyboard && self.state.snap_overlay.open)
        else {
            return false;
        };
        let Some(location) = self.cursor_position() else {
            return false;
        };
        let inside = Shape::contains(view.panel.to_f64(), 19, location);
        self.state.snap_overlay.pressed = Some((location, button));
        if inside {
            return true;
        }
        button == 0x110 || button == 0x111
    }

    pub fn take_snap_picker_press(&mut self) -> Option<(Point<f64, Logical>, u32)> {
        self.state.snap_overlay.pressed.take()
    }

    pub(super) fn snap_picker_elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        geometry: OverlayGeometry,
        programs: Option<&R::Programs>,
        blur_programs: Option<&R::BlurPrograms>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let state = &self.state.snap_overlay;
        if !state.visible_on(output) || self.session_locked() {
            return Ok(Vec::new());
        }
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            blur: blur_programs,
            output: geometry.output,
            revision: state.revision,
            target: geometry.target,
        };
        let theme_accent = overlay::accent_from(self.state.appearance);
        let mut elements = Vec::new();

        // 1. Snap Layouts Picker
        if state.picker_visible_on(output) {
            let view = state.view.as_ref().unwrap();
            let shade = |color| overlay::color(color, state.opacity);
            for (index, (cell, [fill, outline])) in view.cells.iter().zip(&state.cells).enumerate()
            {
                let shape = geometry.shape(cell.tile.to_f64(), 5);
                let active = state.cell_emphasis(index);
                let base = if cell.destination.is_some() {
                    [0.26, 0.27, 0.35, 1.]
                } else {
                    [0.17, 0.17, 0.23, 0.8]
                };
                let accent = [
                    theme_accent[0] * 0.72,
                    theme_accent[1] * 0.68,
                    theme_accent[2] * 0.85,
                    1.,
                ];
                let color = std::array::from_fn(|channel| {
                    base[channel] + (accent[channel] - base[channel]) * active
                });
                if active > 0. {
                    elements.push(overlay.stroke(
                        outline,
                        shape,
                        1.5,
                        overlay::color(theme_accent, state.opacity * active),
                    ));
                }
                elements.push(overlay.fill(fill, shape, shade(color)));
            }
            elements.extend(view.groups.iter().zip(&state.groups).map(|(group, id)| {
                overlay.fill(id, geometry.shape(group.to_f64(), 10), shade(overlay::CARD))
            }));
            let mut shadow = view.panel.to_f64();
            shadow.loc.y += 7.;
            let panel = geometry.shape(view.panel.to_f64(), 19);
            elements.push(overlay.stroke(&state.edge, panel, 1., shade(overlay::OUTLINE)));
            let panel_fill = if overlay.has_blur() {
                overlay::PANEL_GLASS
            } else {
                overlay::PANEL
            };
            elements.push(overlay.fill(&state.panel, panel, shade(panel_fill)));
            if let Some(blur) = overlay.blur(&state.panel_blur, panel, state.opacity) {
                elements.push(blur);
            }
            elements.push(overlay.fill(
                &state.shadow,
                geometry.shape(shadow, 19),
                shade([0.01, 0.012, 0.025, 0.3]),
            ));
            if let Some((mut area, strength)) = state.preview()
                && strength > 0.
            {
                area.loc += Point::from((3., 3.));
                area.size -= (6., 6.).into();
                let shape = geometry.shape(area, 13);
                let alpha = state.opacity * strength;
                push_snap_preview_box(
                    &overlay,
                    &state.preview,
                    &state.preview_edge,
                    &state.preview_blur,
                    shape,
                    theme_accent,
                    alpha,
                    &mut elements,
                );
            }
        }

        // 2. Aero Snap Bar & Morphing Ghost Preview
        if state.edge_snap.visible_on(output) {
            let edge = &state.edge_snap;
            if edge.bar_opacity > 0.
                && let Some(bar_rect) = edge.view.as_ref().and_then(|v| v.bar)
            {
                let bar_f = bar_rect.to_f64();
                let radius = (bar_f.size.h * 0.5).round().max(3.0) as u32;
                let shape = geometry.shape(bar_f, radius);
                let mut border = theme_accent;
                border[3] = 0.45;
                elements.push(overlay.stroke(
                    &edge.bar_edge,
                    shape,
                    1.0,
                    overlay::color(border, edge.bar_opacity),
                ));
                let fill = if overlay.has_blur() {
                    [0.14, 0.15, 0.21, 0.78]
                } else {
                    overlay::CARD_HOVER
                };
                elements.push(overlay.fill(
                    &edge.bar,
                    shape,
                    overlay::color(fill, edge.bar_opacity),
                ));
                if let Some(blur) = overlay.blur(&edge.bar_blur, shape, edge.bar_opacity) {
                    elements.push(blur);
                }
            }
            if !state.picker_visible_on(output)
                && let Some((mut area, strength)) = edge.preview()
                && strength > 0.
            {
                area.loc += Point::from((4., 4.));
                area.size = ((area.size.w - 8.).max(1.0), (area.size.h - 8.).max(1.0)).into();
                let radius = self.state.appearance.corner_radius.max(10);
                let shape = geometry.shape(area, radius);
                push_snap_preview_box(
                    &overlay,
                    &edge.preview,
                    &edge.preview_edge,
                    &edge.preview_blur,
                    shape,
                    theme_accent,
                    strength,
                    &mut elements,
                );
            }
        }

        // 3. Snap Assist Inline Thumbnail Selector
        if state.assist.visible_on(output) {
            let assist = &state.assist;
            let view = assist.view.as_ref().unwrap();
            let grid = AssistGrid::compute(view.slot, view.candidates.len());
            let opacity = assist.opacity;
            let shade = |c| overlay::color(c, opacity);
            let mut caches = assist.caches.borrow_mut();

            if let Some((_, sel_card)) = grid.cards.iter().find(|(i, _)| *i == view.selected) {
                let mut hl = theme_accent;
                hl[3] = 0.95;
                elements.push(overlay.stroke(
                    &assist.highlight,
                    geometry.shape(*sel_card, 11),
                    2.0,
                    shade(hl),
                ));
            }

            for &(idx, card) in &grid.cards {
                let mapping = &view.candidates[idx];
                let cache = caches.entry(mapping.clone()).or_default();
                let header_h = 26.0_f64.min(card.size.h * 0.35);
                let pad = 6.0;
                if let Some(window) = self
                    .window(mapping.id())
                    .filter(|w| w.matches_mapping(mapping))
                {
                    if card.size.w >= 56.0 && header_h >= 18.0 {
                        let icon_dim = (header_h - 8.0).clamp(12.0, 18.0);
                        let icon_rect = Rectangle::new(
                            (
                                card.loc.x + pad + 2.0,
                                card.loc.y + (header_h - icon_dim) * 0.5,
                            )
                                .into(),
                            (icon_dim, icon_dim).into(),
                        );
                        self.push_window_icon(
                            renderer,
                            window,
                            &mut cache.icon,
                            &mut cache.monogram,
                            geometry.shape(icon_rect, 4).rect,
                            icon_dim.round() as i32,
                            geometry.scale,
                            opacity,
                            &mut elements,
                        )?;
                        let text_left = icon_rect.loc.x + icon_dim + 6.0;
                        let text_max_w =
                            (card.loc.x + card.size.w - pad - text_left).floor() as i32;
                        let raw_title = window
                            .title()
                            .filter(|t| !t.trim().is_empty())
                            .or_else(|| window.app_id().filter(|id| !id.trim().is_empty()));
                        let title_str = raw_title.as_deref().unwrap_or("Window");
                        if let Some(label) = cache.title.render(
                            title_str,
                            text_max_w,
                            header_h.floor() as i32,
                            12.0,
                            geometry.scale,
                            [236, 238, 248, 240],
                        ) {
                            let tr = Rectangle::new(
                                (
                                    text_left,
                                    card.loc.y
                                        + (header_h - f64::from(label.logical_size().h)) * 0.5,
                                )
                                    .into(),
                                label.logical_size().to_f64(),
                            );
                            let phys = geometry.shape(tr, 0).rect;
                            elements.push(label.element(renderer, phys.loc, opacity)?);
                        }
                    }

                    let well_rect = Rectangle::new(
                        (card.loc.x + pad, card.loc.y + header_h).into(),
                        (
                            (card.size.w - pad * 2.0).max(1.0),
                            (card.size.h - header_h - pad).max(1.0),
                        )
                            .into(),
                    );
                    let well_shape = geometry.shape(well_rect, 7);
                    let well_bounds = well_shape.rect.to_i32_round::<i32>();
                    if !well_bounds.is_empty() {
                        self.push_window_preview(
                            renderer,
                            window,
                            well_shape,
                            well_bounds,
                            geometry.scale,
                            opacity,
                            &overlay,
                            2,
                            &mut elements,
                        )?;
                        elements.push(overlay.fill(
                            &cache.well,
                            well_shape,
                            shade([0.052, 0.056, 0.080, 0.90]),
                        ));
                    }
                }
                let card_shape = geometry.shape(card, 11);
                elements.push(overlay.stroke(
                    &cache.edge,
                    card_shape,
                    1.0,
                    shade(overlay::OUTLINE),
                ));
                let fill = if assist.hovered == Some(idx) {
                    overlay::CARD_HOVER
                } else {
                    overlay::CARD
                };
                elements.push(overlay.fill(&cache.card, card_shape, shade(fill)));
            }

            let panel_shape = geometry.shape(grid.panel, 16);
            elements.push(overlay.stroke(
                &assist.panel_edge,
                panel_shape,
                1.0,
                shade(overlay::OUTLINE),
            ));
            let panel_fill = if overlay.has_blur() {
                overlay::PANEL_GLASS
            } else {
                [0.072, 0.076, 0.106, 0.92]
            };
            elements.push(overlay.fill(&assist.panel, panel_shape, shade(panel_fill)));
            if let Some(blur) = overlay.blur(&assist.panel_blur, panel_shape, opacity) {
                elements.push(blur);
            }
            let mut shadow = inset_rect(grid.panel, -3.0);
            shadow.loc.y += 6.0;
            elements.push(overlay.fill(
                &assist.panel_shadow,
                geometry.shape(shadow, 19),
                shade([0.01, 0.012, 0.025, 0.28]),
            ));
        }

        // 4. Coupled Split Divider Handle Pill
        if let Some(divider) = state.dividers.active_divider(output) {
            let hit = divider.hit.to_f64();
            let center = hit.loc + (hit.size / 2.0).to_point();
            let dragging = state.dividers.dragging.is_some();
            let (pill_size, track_size): (Size<f64, Logical>, Size<f64, Logical>) =
                match divider.axis {
                    DividerAxis::Vertical => (
                        (4.0, (hit.size.h * 0.16).clamp(32.0, 56.0)).into(),
                        (8.0, (hit.size.h * 0.16).clamp(32.0, 56.0) + 8.0).into(),
                    ),
                    DividerAxis::Horizontal => (
                        ((hit.size.w * 0.16).clamp(32.0, 56.0), 4.0).into(),
                        ((hit.size.w * 0.16).clamp(32.0, 56.0) + 8.0, 8.0).into(),
                    ),
                };
            let pill_rect = Rectangle::new(
                (center.x - pill_size.w * 0.5, center.y - pill_size.h * 0.5).into(),
                pill_size,
            );
            let track_rect = Rectangle::new(
                (center.x - track_size.w * 0.5, center.y - track_size.h * 0.5).into(),
                track_size,
            );
            let pill_color = if dragging {
                theme_accent
            } else {
                [0.92, 0.93, 0.98, 0.92]
            };
            elements.push(overlay.fill(
                &state.dividers.pill,
                geometry.shape(pill_rect, 3),
                overlay::color(pill_color, 1.0),
            ));
            elements.push(overlay.fill(
                &state.dividers.track,
                geometry.shape(track_rect, 5),
                overlay::color([0.05, 0.055, 0.08, 0.78], 1.0),
            ));
        }

        Ok(elements)
    }
}

fn inset_rect(rect: Rectangle<f64, Logical>, margin: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(
        rect.loc + Point::from((margin, margin)),
        (
            (rect.size.w - margin * 2.).max(0.0),
            (rect.size.h - margin * 2.).max(0.0),
        )
            .into(),
    )
}

#[allow(clippy::too_many_arguments)]
fn push_snap_preview_box<R: AppearanceRenderer>(
    overlay: &Overlay<'_, R>,
    fill_id: &Id,
    edge_id: &Id,
    blur_slot: &OverlayBlur,
    shape: Shape,
    theme_accent: [f32; 4],
    alpha: f32,
    elements: &mut Vec<SceneElement<R>>,
) {
    let mut stroke = theme_accent;
    stroke[3] = 0.90;
    let fill = [
        theme_accent[0] * 0.66,
        theme_accent[1] * 0.58,
        theme_accent[2] * 0.84,
        0.24,
    ];
    elements.push(overlay.stroke(edge_id, shape, 2.0, overlay::color(stroke, alpha)));
    elements.push(overlay.fill(fill_id, shape, overlay::color(fill, alpha)));
    if let Some(blur) = overlay.blur(blur_slot, shape, alpha) {
        elements.push(blur);
    }
}
