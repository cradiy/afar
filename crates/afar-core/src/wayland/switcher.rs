use std::{cell::RefCell, collections::HashMap, sync::Mutex, time::Instant};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                Element, Id, Kind, RenderElement,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::WaylandSurfaceRenderElement,
                utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
            },
            utils::{CommitCounter, DamageSet, OpaqueRegions},
        },
    },
    input::pointer::AxisFrame,
    output::WeakOutput,
    utils::{
        Buffer, Logical, Physical, Point, Rectangle, Scale, Transform, user_data::UserDataMap,
    },
};

use super::{
    SceneElement, WaylandServer, Window, WindowMapping,
    appearance::{AppearanceRenderer, Draw, Shape},
    background::OverlayBlur,
    overlay::{self, Overlay, OverlayGeometry, start_fade},
    text::{CloseIconCache, LabelCache, MonogramCache},
    transition::Fade,
};

#[derive(Default)]
pub(super) struct Switcher {
    view: Option<View>,
    pressed: Option<WindowMapping>,
    closed: Option<WindowMapping>,
    cancelled: bool,
    scroll_accum: f64,
    scroll_steps: i32,
}

struct CardCache {
    hero_card: Id,
    hero_edge: Id,
    hero_shadow: Id,
    hero_well: Id,
    pill: Id,
    pill_edge: Id,
    dock_card: Id,
    dock_edge: Id,
    hero_icon: Option<PreviewIcon>,
    dock_icon: Option<PreviewIcon>,
    hero_monogram: MonogramCache,
    dock_monogram: MonogramCache,
    title: LabelCache,
}

impl Default for CardCache {
    fn default() -> Self {
        Self {
            hero_card: Id::new(),
            hero_edge: Id::new(),
            hero_shadow: Id::new(),
            hero_well: Id::new(),
            pill: Id::new(),
            pill_edge: Id::new(),
            dock_card: Id::new(),
            dock_edge: Id::new(),
            hero_icon: None,
            dock_icon: None,
            hero_monogram: MonogramCache::default(),
            dock_monogram: MonogramCache::default(),
            title: LabelCache::default(),
        }
    }
}

struct TrackMotion {
    from: f64,
    to: f64,
    fade: Fade,
}

impl TrackMotion {
    fn sample(&self) -> f64 {
        self.to + (self.from - self.to) * self.fade.rendered
    }
}

struct View {
    output: WeakOutput,
    windows: Vec<WindowMapping>,
    selected: usize,
    backdrop_blur: OverlayBlur,
    dim: Id,
    dock_panel: Id,
    dock_edge: Id,
    dock_shadow: Id,
    dock_highlight: Id,
    caches: RefCell<HashMap<WindowMapping, CardCache>>,
    close_icon: RefCell<CloseIconCache>,
    hovered_stage: Option<usize>,
    hovered_dock: Option<usize>,
    hovered_close: Option<usize>,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
    track_motion: Option<TrackMotion>,
    revision: CommitCounter,
}

pub(super) struct PreviewIcon {
    source: u64,
    buffer: MemoryRenderBuffer,
    size: i32,
}

impl View {
    fn focus_position(&self) -> f64 {
        self.track_motion
            .as_ref()
            .map_or(self.selected as f64, TrackMotion::sample)
    }

    fn stage_rect(
        &self,
        area: Rectangle<i32, Logical>,
        rect: Rectangle<f64, Logical>,
    ) -> Rectangle<f64, Logical> {
        let center = area.loc.to_f64() + (area.size.to_f64() / 2.).to_point();
        let progress = f64::from(self.opacity);
        let zoom = 1.07 - 0.07 * progress;
        Rectangle::new(
            center + (rect.loc - center).upscale(zoom),
            rect.size.upscale(zoom),
        )
    }

    fn dock_rect(&self, rect: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
        let progress = f64::from(self.opacity);
        let shift_y = 16.0 * (1.0 - progress);
        Rectangle::new(rect.loc + Point::from((0.0, shift_y)), rect.size)
    }
}

struct StageCard {
    index: usize,
    rel: f64,
    card: Rectangle<f64, Logical>,
    well: Rectangle<f64, Logical>,
    pill: Rectangle<f64, Logical>,
    close: Option<Rectangle<f64, Logical>>,
    scale: f64,
}

struct DockLayout {
    panel: Rectangle<f64, Logical>,
    cards: Vec<(usize, Rectangle<f64, Logical>)>,
    highlight: Rectangle<f64, Logical>,
}

struct SpatialLayout {
    stage: Vec<StageCard>,
    dock: DockLayout,
}

fn wrapped_delta(raw: f64, count: usize) -> f64 {
    if count <= 2 {
        return raw;
    }
    let span = count as f64;
    let mut d = raw % span;
    if d > span * 0.5 {
        d -= span;
    } else if d < -span * 0.5 {
        d += span;
    }
    d
}

impl SpatialLayout {
    fn compute(area: Rectangle<i32, Logical>, count: usize, focus_pos: f64) -> Self {
        let aw = f64::from(area.size.w).max(120.0);
        let ah = f64::from(area.size.h).max(100.0);
        let ox = f64::from(area.loc.x);
        let oy = f64::from(area.loc.y);

        let dock_bottom = (ah * 0.04).clamp(10.0, 26.0);
        let dock_h = (ah * 0.16).clamp(48.0, 88.0);
        let dock_pad = 8.0;
        let dock_gap = 8.0;
        let mini_h = (dock_h - dock_pad * 2.0).max(28.0);
        let max_dock_w = (aw - 36.0).max(96.0);

        let ideal_mini_w = (mini_h * 1.52).round();
        let visible_slots = count.clamp(1, 12);
        let fit_mini_w = ((max_dock_w - dock_pad * 2.0 - dock_gap * (visible_slots as f64 - 1.0))
            / visible_slots as f64)
            .floor()
            .clamp(38.0, ideal_mini_w);
        let mini_w = fit_mini_w;

        let total_strip_w = count as f64 * mini_w + (count.saturating_sub(1) as f64) * dock_gap;
        let inner_dock_w = total_strip_w.min(max_dock_w - dock_pad * 2.0);
        let dock_w = inner_dock_w + dock_pad * 2.0;
        let dock_x = ox + (aw - dock_w) * 0.5;
        let dock_y = oy + ah - dock_bottom - dock_h;
        let dock_panel = Rectangle::new((dock_x, dock_y).into(), (dock_w, dock_h).into());

        let normalized_focus = if count > 0 {
            focus_pos.rem_euclid(count as f64)
        } else {
            0.0
        };
        let strip_scroll = if total_strip_w > inner_dock_w {
            let center_target = normalized_focus * (mini_w + dock_gap) + mini_w * 0.5;
            (center_target - inner_dock_w * 0.5).clamp(0.0, total_strip_w - inner_dock_w)
        } else {
            0.0
        };

        let strip_origin_x = dock_x + dock_pad - strip_scroll;
        let clip_left = dock_x + dock_pad - 1.0;
        let clip_right = dock_x + dock_w - dock_pad + 1.0;
        let mut dock_cards = Vec::with_capacity(count);
        for index in 0..count {
            let x = strip_origin_x + index as f64 * (mini_w + dock_gap);
            if x + mini_w <= clip_left || x >= clip_right {
                continue;
            }
            let proximity =
                (1.0 - wrapped_delta(index as f64 - focus_pos, count).abs()).clamp(0.0, 1.0);
            let lift = 3.5 * proximity;
            let rect = Rectangle::new(
                (x, dock_y + dock_pad - lift).into(),
                (mini_w, mini_h).into(),
            );
            dock_cards.push((index, rect));
        }

        let hl_x = (strip_origin_x + normalized_focus * (mini_w + dock_gap)).clamp(
            dock_x + dock_pad,
            (dock_x + dock_w - dock_pad - mini_w).max(dock_x + dock_pad),
        );
        let highlight = Rectangle::new(
            (hl_x, dock_y + dock_pad - 3.5).into(),
            (mini_w, mini_h).into(),
        );

        let top_margin = (ah * 0.055).clamp(14.0, 38.0);
        let pill_space = (ah * 0.085).clamp(28.0, 44.0);
        let stage_top = oy + top_margin + pill_space;
        let stage_bottom = (dock_y - (ah * 0.04).clamp(10.0, 26.0)).max(stage_top + 64.0);
        let stage_h = stage_bottom - stage_top;

        let hero_w = (aw * 0.36).clamp(160.0, 740.0).min(aw - 28.0);
        let hero_h = (stage_h * 0.92).clamp(96.0, 640.0);
        let stage_center_x = ox + aw * 0.5;
        let stage_center_y = stage_top + stage_h * 0.5;
        let pitch = hero_w * 0.86 + 14.0;

        let mut stage = Vec::new();
        for index in 0..count {
            let rel = wrapped_delta(index as f64 - focus_pos, count);
            if rel.abs() > 2.35 {
                continue;
            }
            let dist = rel.abs();
            let scale =
                (1.0 - 0.21 * dist.min(1.5) - 0.09 * (dist - 1.5).max(0.0)).clamp(0.55, 1.0);
            let w = hero_w * scale;
            let h = hero_h * scale;
            let compressed = rel.signum() * (dist.min(1.0) + (dist - 1.0).max(0.0) * 0.74);
            let cx = stage_center_x + compressed * pitch;
            let cy = stage_center_y + dist.min(2.0) * 6.0;
            let card = Rectangle::new((cx - w * 0.5, cy - h * 0.5).into(), (w, h).into());
            let pad = (10.0 * scale).clamp(5.0, 12.0);
            let well = inset(card, pad);

            let pill_w = (w * 0.68).clamp(120.0, 380.0).min(w);
            let pill_h = (30.0 * scale.sqrt()).clamp(22.0, 32.0);
            let pill = Rectangle::new(
                (
                    cx - pill_w * 0.5,
                    card.loc.y - pill_h - (8.0 * scale).max(4.0),
                )
                    .into(),
                (pill_w, pill_h).into(),
            );
            let close = (dist < 0.45 && pill_w >= 96.0).then(|| {
                let cs = (pill_h - 8.0).clamp(16.0, 22.0);
                Rectangle::new(
                    (
                        pill.loc.x + pill.size.w - cs - 6.0,
                        pill.loc.y + (pill_h - cs) * 0.5,
                    )
                        .into(),
                    (cs, cs).into(),
                )
            });

            stage.push(StageCard {
                index,
                rel,
                card,
                well,
                pill,
                close,
                scale,
            });
        }

        stage.sort_by(|a, b| {
            a.rel
                .abs()
                .partial_cmp(&b.rel.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.index.cmp(&b.index))
        });

        Self {
            stage,
            dock: DockLayout {
                panel: dock_panel,
                cards: dock_cards,
                highlight,
            },
        }
    }
}

impl Switcher {
    pub(super) fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.opacity > 0. && output == Some(&view.output))
    }

    pub(super) fn advance(&mut self, now: Instant, speed: f64) -> bool {
        let Some(view) = &mut self.view else {
            return false;
        };
        if view.fade.is_some() || view.track_motion.is_some() {
            view.revision.increment();
        }
        if let Some((from, fade)) = &mut view.fade {
            let target = if view.open { 1. } else { 0. };
            if fade.sample(now, speed) {
                view.opacity = target + (*from - target) * fade.rendered as f32;
            } else if view.open {
                view.opacity = 1.;
                view.fade = None;
            } else {
                self.view = None;
                return false;
            }
        }
        if let Some(track) = &mut view.track_motion
            && !track.fade.sample(now, speed)
        {
            view.track_motion = None;
        }
        view.fade.is_some() || view.track_motion.is_some()
    }

    pub(super) fn settle(&mut self, output: Option<&WeakOutput>) {
        let Some(view) = self
            .view
            .as_mut()
            .filter(|view| output.is_none_or(|output| view.output == *output))
        else {
            return;
        };
        if view.open {
            view.opacity = 1.;
            view.fade = None;
            view.track_motion = None;
            view.revision.increment();
        } else {
            self.view = None;
        }
    }
}

impl WaylandServer {
    pub fn show_window_switcher(
        &mut self,
        output: &WeakOutput,
        windows: &[WindowMapping],
        selected: usize,
    ) {
        let animate = self.state.animate_placements();
        let now = Instant::now();
        if let Some(view) = self
            .state
            .switcher
            .view
            .as_mut()
            .filter(|view| view.output == *output)
        {
            if view.open && view.windows == windows && view.selected == selected {
                return;
            }
            if animate
                && !windows.is_empty()
                && view.windows == windows
                && view.selected != selected
            {
                let current = view.focus_position();
                let delta = wrapped_delta(selected as f64 - current, windows.len());
                view.track_motion = Some(TrackMotion {
                    from: selected as f64 - delta,
                    to: selected as f64,
                    fade: start_fade(now),
                });
            } else if view.windows != windows || !animate {
                view.track_motion = None;
            }
            if view.windows != windows {
                view.windows.clear();
                view.windows.extend_from_slice(windows);
                view.caches
                    .borrow_mut()
                    .retain(|mapping, _| windows.contains(mapping));
                view.hovered_stage = None;
                view.hovered_dock = None;
                view.hovered_close = None;
            }
            if !view.open {
                view.open = true;
                view.fade = animate.then(|| (view.opacity, start_fade(now)));
                if !animate {
                    view.opacity = 1.;
                }
            }
            if view.selected != selected {
                view.hovered_stage = None;
                view.hovered_dock = None;
                view.hovered_close = None;
            }
            view.selected = selected;
            view.revision.increment();
        } else {
            self.state.switcher.scroll_accum = 0.0;
            self.state.switcher.scroll_steps = 0;
            self.state.switcher.closed = None;
            self.state.switcher.cancelled = false;
            self.state.switcher.view = Some(View {
                output: output.clone(),
                windows: windows.to_vec(),
                selected,
                backdrop_blur: OverlayBlur::default(),
                dim: Id::new(),
                dock_panel: Id::new(),
                dock_edge: Id::new(),
                dock_shadow: Id::new(),
                dock_highlight: Id::new(),
                caches: RefCell::new(HashMap::new()),
                close_icon: RefCell::new(CloseIconCache::default()),
                hovered_stage: None,
                hovered_dock: None,
                hovered_close: None,
                open: true,
                opacity: if animate { 0. } else { 1. },
                fade: animate.then(|| (0., start_fade(now))),
                track_motion: None,
                revision: CommitCounter::default(),
            });
        }
        self.state.output_update = true;
    }

    pub fn hide_window_switcher(&mut self) -> bool {
        self.state.switcher.pressed = None;
        self.state.switcher.closed = None;
        self.state.switcher.cancelled = false;
        self.state.switcher.scroll_accum = 0.0;
        self.state.switcher.scroll_steps = 0;
        let animate = self.state.animate_placements();
        let Some(view) = &mut self.state.switcher.view else {
            return false;
        };
        if !view.open {
            return false;
        }
        view.hovered_stage = None;
        view.hovered_dock = None;
        view.hovered_close = None;
        if animate && view.opacity > 0. {
            view.open = false;
            view.fade = Some((view.opacity, start_fade(Instant::now())));
        } else {
            self.state.switcher.view = None;
        }
        self.state.output_update = true;
        true
    }

    /// Drop the compositor's visual immediately when a separate presenter owns
    /// the switcher.
    pub fn clear_window_switcher(&mut self) {
        self.state.switcher.pressed = None;
        self.state.switcher.closed = None;
        self.state.switcher.cancelled = false;
        self.state.switcher.scroll_accum = 0.0;
        self.state.switcher.scroll_steps = 0;
        self.state.output_update |= self.state.switcher.view.take().is_some();
    }

    pub(super) fn refresh_switcher_hover(&mut self) {
        let pointer = self.cursor_position();
        let Some(view) = self
            .state
            .switcher
            .view
            .as_mut()
            .filter(|view| view.open && view.opacity > 0.)
        else {
            return;
        };
        let Some((point, output)) = pointer.zip(self.state.outputs.get(&view.output)) else {
            if view.hovered_stage.take().is_some()
                || view.hovered_dock.take().is_some()
                || view.hovered_close.take().is_some()
            {
                view.revision.increment();
                self.state.output_update = true;
            }
            return;
        };
        let bounds = output.configuration.bounds().to_i32_round();
        let layout = SpatialLayout::compute(bounds, view.windows.len(), view.focus_position());

        let mut next_close = None;
        let mut next_stage = None;
        let mut next_dock = None;

        if Shape::contains(view.dock_rect(layout.dock.panel), 18, point) {
            next_dock = layout
                .dock
                .cards
                .iter()
                .find(|(_, card)| Shape::contains(view.dock_rect(*card), 8, point))
                .map(|(index, _)| *index)
                .filter(|&index| index != view.selected);
        } else {
            for card in &layout.stage {
                if let Some(close) = card.close
                    && Shape::contains(view.stage_rect(bounds, close), 11, point)
                {
                    next_close = Some(card.index);
                    break;
                }
                if Shape::contains(view.stage_rect(bounds, card.card), 16, point) {
                    if card.index != view.selected {
                        next_stage = Some(card.index);
                    }
                    break;
                }
            }
        }

        if (view.hovered_stage, view.hovered_dock, view.hovered_close)
            != (next_stage, next_dock, next_close)
        {
            view.hovered_stage = next_stage;
            view.hovered_dock = next_dock;
            view.hovered_close = next_close;
            view.revision.increment();
            self.state.output_update = true;
        }
    }

    pub(super) fn switcher_axis(&mut self, frame: &AxisFrame) -> bool {
        if !self.input_active() || self.session_locked() || self.pointer_grabbed() {
            return false;
        }
        let Some(view) = self
            .state
            .switcher
            .view
            .as_ref()
            .filter(|view| view.open && view.opacity > 0.)
        else {
            return false;
        };
        let Some((point, output)) = self
            .cursor_position()
            .zip(self.state.outputs.get(&view.output))
        else {
            return false;
        };
        if !output.configuration.bounds().contains(point) {
            return false;
        }
        let delta = if frame.axis.0.abs() >= frame.axis.1.abs() {
            frame.axis.0
        } else {
            frame.axis.1
        };
        if delta == 0.0 {
            return true;
        }
        self.state.switcher.scroll_accum += delta;
        let threshold = 15.0;
        while self.state.switcher.scroll_accum >= threshold {
            self.state.switcher.scroll_accum -= threshold;
            self.state.switcher.scroll_steps += 1;
        }
        while self.state.switcher.scroll_accum <= -threshold {
            self.state.switcher.scroll_accum += threshold;
            self.state.switcher.scroll_steps -= 1;
        }
        true
    }

    pub fn window_switcher_press(&mut self, button: u32) -> bool {
        if !self.input_active() || self.session_locked() || self.pointer_grabbed() {
            return false;
        }
        let Some(view) = self
            .state
            .switcher
            .view
            .as_ref()
            .filter(|view| view.open && view.opacity > 0.)
        else {
            return false;
        };
        let Some((point, output)) = self
            .cursor_position()
            .zip(self.state.outputs.get(&view.output))
        else {
            return false;
        };
        let bounds = output.configuration.bounds();
        if !bounds.contains(point) {
            return false;
        }
        let area = bounds.to_i32_round();
        let layout = SpatialLayout::compute(area, view.windows.len(), view.focus_position());

        if Shape::contains(view.dock_rect(layout.dock.panel), 18, point) {
            if let Some((index, _)) = layout
                .dock
                .cards
                .iter()
                .find(|(_, card)| Shape::contains(view.dock_rect(*card), 8, point))
            {
                let target = view.windows[*index].clone();
                if button == 0x110 {
                    self.state.switcher.pressed = Some(target);
                } else if button == 0x112 {
                    self.state.switcher.closed = Some(target);
                }
            }
            return true;
        }

        for card in &layout.stage {
            if button == 0x110
                && let Some(close) = card.close
                && Shape::contains(view.stage_rect(area, close), 11, point)
            {
                self.state.switcher.closed = Some(view.windows[card.index].clone());
                return true;
            }
            if Shape::contains(view.stage_rect(area, card.card), 16, point)
                || Shape::contains(view.stage_rect(area, card.pill), 15, point)
            {
                let target = view.windows[card.index].clone();
                if button == 0x110 {
                    self.state.switcher.pressed = Some(target);
                } else if button == 0x112 {
                    self.state.switcher.closed = Some(target);
                }
                return true;
            }
        }

        if button == 0x110 || button == 0x111 {
            self.state.switcher.cancelled = true;
        }
        true
    }

    pub fn take_window_switcher_press(&mut self) -> Option<WindowMapping> {
        self.state.switcher.pressed.take()
    }

    pub fn take_window_switcher_close(&mut self) -> Option<WindowMapping> {
        self.state.switcher.closed.take()
    }

    pub fn take_window_switcher_cancel(&mut self) -> bool {
        std::mem::replace(&mut self.state.switcher.cancelled, false)
    }

    pub fn take_window_switcher_scroll(&mut self) -> i32 {
        std::mem::replace(&mut self.state.switcher.scroll_steps, 0)
    }

    pub(super) fn switcher_elements<R: AppearanceRenderer>(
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
        let Some(view) = self.state.switcher.view.as_ref().filter(|view| {
            view.opacity > 0. && !self.session_locked() && output == Some(&view.output)
        }) else {
            return Ok(Vec::new());
        };
        let area = self
            .state
            .outputs
            .get(&view.output)
            .unwrap()
            .configuration
            .bounds();
        let bounds = area.to_i32_round();
        let layout = SpatialLayout::compute(bounds, view.windows.len(), view.focus_position());
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            blur: blur_programs,
            output: geometry.output,
            revision: view.revision,
        };
        let scale = geometry.scale;
        let shade = |color| overlay::color(color, view.opacity);
        let theme_accent = overlay::accent_from(self.state.appearance);
        let mut elements = Vec::new();
        let mut caches = view.caches.borrow_mut();

        // 1. Bottom Filmstrip Dock (frontmost UI chrome for global navigation)
        if !layout.dock.cards.is_empty() {
            let hl_shape = geometry.shape(view.dock_rect(layout.dock.highlight), 9);
            let mut hl_color = theme_accent;
            hl_color[3] = 0.96;
            elements.push(overlay.stroke(&view.dock_highlight, hl_shape, 2.0, shade(hl_color)));

            for &(index, mini_rect) in &layout.dock.cards {
                let mapping = &view.windows[index];
                let cache = caches.entry(mapping.clone()).or_default();
                let placed_mini = view.dock_rect(mini_rect);
                let mini_well = geometry.shape(inset(placed_mini, 3.5), 6);
                let mini_bounds = mini_well.rect.to_i32_round::<i32>();

                if let Some(window) = self
                    .window(mapping.id())
                    .filter(|window| window.matches_mapping(mapping))
                    && !mini_bounds.is_empty()
                {
                    if placed_mini.size.w >= 44.0 && placed_mini.size.h >= 30.0 {
                        let badge_rect = Rectangle::new(
                            (
                                placed_mini.loc.x + placed_mini.size.w - 18.0,
                                placed_mini.loc.y + placed_mini.size.h - 18.0,
                            )
                                .into(),
                            (15.0, 15.0).into(),
                        );
                        self.push_window_icon(
                            renderer,
                            window,
                            &mut cache.dock_icon,
                            &mut cache.dock_monogram,
                            geometry.shape(badge_rect, 4).rect,
                            15,
                            scale,
                            view.opacity,
                            &mut elements,
                        )?;
                    }
                    self.push_window_preview(
                        renderer,
                        window,
                        mini_well,
                        mini_bounds,
                        scale,
                        view.opacity,
                        &overlay,
                        1,
                        &mut elements,
                    )?;
                }

                let is_hovered = view.hovered_dock == Some(index);
                let card_shape = geometry.shape(placed_mini, 8);
                elements.push(overlay.stroke(
                    &cache.dock_edge,
                    card_shape,
                    1.0,
                    shade(overlay::OUTLINE),
                ));
                let fill = if is_hovered {
                    overlay::CARD_HOVER
                } else {
                    overlay::CARD
                };
                elements.push(overlay.fill(&cache.dock_card, card_shape, shade(fill)));
            }

            let dock_rect = view.dock_rect(layout.dock.panel);
            let dock_shape = geometry.shape(dock_rect, 18);
            elements.push(overlay.stroke(
                &view.dock_edge,
                dock_shape,
                1.0,
                shade(overlay::OUTLINE),
            ));
            let dock_fill = if overlay.has_blur() {
                overlay::PANEL_GLASS
            } else {
                overlay::PANEL
            };
            elements.push(overlay.fill(&view.dock_panel, dock_shape, shade(dock_fill)));
            let mut dock_shadow = inset(dock_rect, -3.0);
            dock_shadow.loc.y += 7.0;
            elements.push(overlay.fill(
                &view.dock_shadow,
                geometry.shape(dock_shadow, 21),
                shade([0.01, 0.012, 0.025, 0.32]),
            ));
        }

        // 2. Main Panoramic Spatial Carousel (ordered front-to-back from center hero outward)
        for stage_card in &layout.stage {
            let mapping = &view.windows[stage_card.index];
            let cache = caches.entry(mapping.clone()).or_default();
            let focus_weight = (1.0 - stage_card.rel.abs()).clamp(0.0, 1.0) as f32;
            let side_alpha = (1.0 - 0.16 * stage_card.rel.abs().min(2.0) as f32).clamp(0.55, 1.0);
            let chrome_opacity = view.opacity * side_alpha;

            let placed_card = view.stage_rect(bounds, stage_card.card);
            let placed_well = view.stage_rect(bounds, stage_card.well);
            let placed_pill = view.stage_rect(bounds, stage_card.pill);

            if let Some(window) = self
                .window(mapping.id())
                .filter(|window| window.matches_mapping(mapping))
            {
                // Floating Title & Icon Pill above Hero / adjacent windows
                if focus_weight > 0.15 && placed_pill.size.w >= 72.0 && placed_pill.size.h >= 18.0 {
                    let pill_alpha = view.opacity * (0.35 + 0.65 * focus_weight);
                    if let Some(close_rect) = stage_card.close {
                        let close_placed = view.stage_rect(bounds, close_rect);
                        let close_phys = geometry.shape(close_placed, 0).rect;
                        let hovered = view.hovered_close == Some(stage_card.index);
                        let logical_cs = close_placed.size.w.round() as i32;
                        let mut close_cache = view.close_icon.borrow_mut();
                        let close_img = close_cache.render(logical_cs, scale, hovered);
                        elements.push(close_img.element(renderer, close_phys.loc, pill_alpha)?);
                    }

                    let icon_pad = 6.0;
                    let icon_dim = (placed_pill.size.h - icon_pad * 2.0).clamp(14.0, 20.0);
                    let icon_rect = Rectangle::new(
                        (
                            placed_pill.loc.x + icon_pad + 2.0,
                            placed_pill.loc.y + (placed_pill.size.h - icon_dim) * 0.5,
                        )
                            .into(),
                        (icon_dim, icon_dim).into(),
                    );
                    self.push_window_icon(
                        renderer,
                        window,
                        &mut cache.hero_icon,
                        &mut cache.hero_monogram,
                        geometry.shape(icon_rect, 4).rect,
                        icon_dim.round() as i32,
                        scale,
                        pill_alpha,
                        &mut elements,
                    )?;

                    let right_reserve = if stage_card.close.is_some() {
                        placed_pill.size.h + 4.0
                    } else {
                        10.0
                    };
                    let text_left = icon_rect.loc.x + icon_dim + 7.0;
                    let text_max_w = (placed_pill.loc.x + placed_pill.size.w
                        - right_reserve
                        - text_left)
                        .floor() as i32;
                    let text_h = (placed_pill.size.h - 4.0).floor() as i32;
                    let raw_title = window
                        .title()
                        .filter(|t| !t.trim().is_empty())
                        .or_else(|| window.app_id().filter(|id| !id.trim().is_empty()));
                    let base_title = raw_title.as_deref().unwrap_or("Window");
                    let display_title = if window.is_minimized() {
                        format!("{base_title}  ·  Minimized")
                    } else {
                        base_title.to_owned()
                    };
                    let font_px = (13.5 * stage_card.scale.sqrt()) as f32;
                    if let Some(label) = cache.title.render(
                        &display_title,
                        text_max_w,
                        text_h,
                        font_px,
                        scale,
                        [242, 244, 252, 248],
                    ) {
                        let text_rect = Rectangle::new(
                            (
                                text_left,
                                placed_pill.loc.y
                                    + (placed_pill.size.h - f64::from(label.logical_size().h))
                                        * 0.5,
                            )
                                .into(),
                            label.logical_size().to_f64(),
                        );
                        let phys = geometry.shape(text_rect, 0).rect;
                        elements.push(label.element(renderer, phys.loc, pill_alpha)?);
                    }

                    let pill_radius = (placed_pill.size.h * 0.5).round() as u32;
                    let pill_shape = geometry.shape(placed_pill, pill_radius);
                    let mut pill_border = if focus_weight > 0.6 {
                        theme_accent
                    } else {
                        overlay::OUTLINE
                    };
                    pill_border[3] = if focus_weight > 0.6 { 0.55 } else { 0.18 };
                    elements.push(overlay.stroke(
                        &cache.pill_edge,
                        pill_shape,
                        1.0,
                        overlay::color(pill_border, pill_alpha),
                    ));
                    elements.push(overlay.fill(
                        &cache.pill,
                        pill_shape,
                        overlay::color(overlay::PANEL_GLASS, pill_alpha),
                    ));
                }

                // Live Window Surface Preview inside the Card Well
                let well_radius = (11.0 * stage_card.scale).round().max(6.0) as u32;
                let well_shape = geometry.shape(placed_well, well_radius);
                let well_bounds = well_shape.rect.to_i32_round::<i32>();
                if !well_bounds.is_empty() {
                    self.push_window_preview(
                        renderer,
                        window,
                        well_shape,
                        well_bounds,
                        scale,
                        view.opacity,
                        &overlay,
                        0,
                        &mut elements,
                    )?;
                    elements.push(overlay.fill(
                        &cache.hero_well,
                        well_shape,
                        overlay::color([0.048, 0.052, 0.074, 0.92], chrome_opacity),
                    ));
                }
            }

            let card_radius = (16.0 * stage_card.scale).round().max(9.0) as u32;
            let card_shape = geometry.shape(placed_card, card_radius);
            let stroke_width = 1.0 + 1.4 * f64::from(focus_weight);
            let stroke_color = if focus_weight > 0.05 {
                let mut c = theme_accent;
                c[3] = 0.25 + 0.72 * focus_weight;
                c
            } else {
                overlay::OUTLINE
            };
            elements.push(overlay.stroke(
                &cache.hero_edge,
                card_shape,
                stroke_width,
                overlay::color(stroke_color, chrome_opacity),
            ));

            let card_fill = if view.hovered_stage == Some(stage_card.index) {
                overlay::CARD_HOVER
            } else if overlay.has_blur() {
                [0.105, 0.112, 0.156, 0.82]
            } else {
                overlay::CARD
            };
            elements.push(overlay.fill(
                &cache.hero_card,
                card_shape,
                overlay::color(card_fill, chrome_opacity),
            ));

            let spread = -5.0 * stage_card.scale;
            let mut shadow = inset(placed_card, spread);
            shadow.loc.y += 11.0 * stage_card.scale;
            elements.push(overlay.fill(
                &cache.hero_shadow,
                geometry.shape(shadow, card_radius + 5),
                overlay::color(
                    [0.008, 0.010, 0.022, 0.24 + 0.14 * focus_weight],
                    chrome_opacity,
                ),
            ));
        }

        // 3. Spatial Recessed Backdrop (Full-screen dim + single-pass GLES Gaussian Blur)
        let full_shape = geometry.shape(area, 0);
        let dim_alpha = if overlay.has_blur() { 0.44 } else { 0.52 };
        elements.push(overlay.fill(
            &view.dim,
            full_shape,
            shade([0.028, 0.030, 0.052, dim_alpha]),
        ));
        if let Some(blur) = overlay.blur(&view.backdrop_blur, full_shape, view.opacity) {
            elements.push(blur);
        }

        Ok(elements)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_window_icon<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        window: &Window,
        icon_slot: &mut Option<PreviewIcon>,
        monogram_slot: &mut MonogramCache,
        phys_rect: Rectangle<f64, Physical>,
        logical_size: i32,
        scale: Scale<f64>,
        opacity: f32,
        elements: &mut Vec<SceneElement<R>>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        if let Some(icon) = window.icon()
            && let Some(image) = icon
                .images()
                .iter()
                .min_by_key(|image| image.size().abs_diff(48))
        {
            let entry = icon_slot.get_or_insert_with(|| PreviewIcon::new(icon.id(), image));
            if entry.source != icon.id() {
                *entry = PreviewIcon::new(icon.id(), image);
            }
            elements.push(SceneElement::Decoration(
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_rect.loc,
                    &entry.buffer,
                    Some(opacity),
                    Some(Rectangle::from_size(
                        (f64::from(entry.size), f64::from(entry.size)).into(),
                    )),
                    Some(phys_rect.size.to_logical(scale).to_i32_round()),
                    Kind::Unspecified,
                )?,
            ));
        } else {
            let app_id = window.app_id();
            let title = window.title();
            let monogram = monogram_slot.render(
                app_id.as_deref().unwrap_or(""),
                title.as_deref().unwrap_or("W"),
                logical_size,
                scale,
            );
            elements.push(monogram.element(renderer, phys_rect.loc, opacity)?);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_window_preview<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        window: &Window,
        content_shape: Shape,
        bounds: Rectangle<i32, Physical>,
        scale: Scale<f64>,
        opacity: f32,
        overlay: &Overlay<'_, R>,
        slot_plane: usize,
        elements: &mut Vec<SceneElement<R>>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let Some(geometry) = window.geometry().filter(|geometry| !geometry.is_empty()) else {
            return Ok(());
        };
        let size = geometry.size.to_f64().to_physical(scale);
        let fit = (f64::from(bounds.size.w) / size.w).min(f64::from(bounds.size.h) / size.h);
        if fit <= 0.0 {
            return Ok(());
        }
        let fitted = size.upscale(fit).to_i32_round();
        if fitted.is_empty() {
            return Ok(());
        }
        let corner = bounds.loc + ((bounds.size - fitted) / 2).to_point();
        let dst_bounds = Rectangle::new(corner, fitted);
        let offset =
            Point::<f64, Logical>::from((-f64::from(geometry.loc.x), -f64::from(geometry.loc.y)))
                .to_physical(scale);
        let mut tree = Vec::new();
        self.append_surface_tree_render_elements(
            window.surface(),
            renderer,
            (offset, scale),
            opacity,
            &mut tree,
            |states, element, _| {
                let preview = states
                    .data_map
                    .get_or_insert_threadsafe(PreviewIds::default);
                let (id, revision) =
                    preview.sample(slot_plane, element.current_commit(), overlay.revision);
                (id, revision, element)
            },
        )?;
        elements.extend(tree.into_iter().filter_map(|(id, revision, element)| {
            let scaled = RescaleRenderElement::from_element(&element, (0, 0).into(), fit);
            let placed = RelocateRenderElement::from_element(scaled, corner, Relocate::Relative);
            let cropped = CropRenderElement::from_element(placed, scale, dst_bounds)?;
            let (area, src) = (cropped.geometry(scale), cropped.src());
            let mut clip = content_shape;
            clip.rect = dst_bounds.to_f64();
            clip.radius = clip
                .radius
                .min((clip.rect.size.w / clip.scale.x).min(clip.rect.size.h / clip.scale.y) / 2.);
            Some(SceneElement::Preview(PreviewElement {
                id,
                image: element,
                area,
                src,
                clip,
                programs: overlay.programs.clone(),
                revision,
            }))
        }));
        Ok(())
    }
}

fn inset(rect: Rectangle<f64, Logical>, margin: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(
        rect.loc + Point::from((margin, margin)),
        (
            (rect.size.w - margin * 2.).max(0.0),
            (rect.size.h - margin * 2.).max(0.0),
        )
            .into(),
    )
}

impl PreviewIcon {
    fn new(source: u64, image: &super::IconImage) -> Self {
        let source_size = image.size() as usize;
        let size = source_size.min(64);
        let mut bytes = Vec::with_capacity(size * size * 4);
        for y in 0..size {
            let row = (y * source_size / size) * source_size;
            for x in 0..size {
                bytes
                    .extend_from_slice(&image.pixels()[row + x * source_size / size].to_ne_bytes());
            }
        }
        Self {
            source,
            size: size as i32,
            buffer: MemoryRenderBuffer::from_slice(
                &bytes,
                Fourcc::Argb8888,
                (size as i32, size as i32),
                1,
                Transform::Normal,
                None,
            ),
        }
    }
}

struct PreviewPlane {
    id: Id,
    revisions: Mutex<(CommitCounter, CommitCounter, CommitCounter)>,
}

impl Default for PreviewPlane {
    fn default() -> Self {
        Self {
            id: Id::new(),
            revisions: Mutex::new(Default::default()),
        }
    }
}

#[derive(Default)]
struct PreviewIds {
    planes: [PreviewPlane; 3],
}

impl PreviewIds {
    fn sample(
        &self,
        plane: usize,
        content: CommitCounter,
        layout: CommitCounter,
    ) -> (Id, CommitCounter) {
        let entry = &self.planes[plane.min(2)];
        let mut revisions = entry.revisions.lock().unwrap();
        if (revisions.0, revisions.1) != (content, layout) {
            revisions.0 = content;
            revisions.1 = layout;
            revisions.2.increment();
        }
        (entry.id.clone(), revisions.2)
    }
}

pub struct PreviewElement<R: AppearanceRenderer> {
    id: Id,
    image: WaylandSurfaceRenderElement<R>,
    area: Rectangle<i32, Physical>,
    src: Rectangle<f64, Buffer>,
    clip: Shape,
    programs: R::Programs,
    revision: CommitCounter,
}

impl<R: AppearanceRenderer> Element for PreviewElement<R> {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.revision
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }
    fn transform(&self) -> Transform {
        self.image.transform()
    }
    fn damage_since(
        &self,
        _: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.current_commit()) {
            DamageSet::default()
        } else {
            [Rectangle::from_size(self.area.size)].into_iter().collect()
        }
    }
    fn opaque_regions(&self, _: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }
    fn alpha(&self) -> f32 {
        self.image.alpha()
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for PreviewElement<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        R::draw_surface(
            frame,
            Some(&self.programs),
            &self.image,
            Some(self.clip),
            Draw {
                src,
                dst,
                damage,
                opaque,
                alpha: 1.,
            },
        )
    }
}
