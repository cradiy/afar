use std::{cell::RefCell, collections::HashMap, sync::Mutex, time::Instant};

use smithay::{
    backend::renderer::{
        element::{
            Element, Id, RenderElement,
            surface::WaylandSurfaceRenderElement,
            utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    input::pointer::AxisFrame,
    output::WeakOutput,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, user_data::UserDataMap},
};

use super::{
    SceneElement, WaylandServer, Window, WindowMapping,
    appearance::{AppearanceRenderer, Draw, Shape},
    background::OverlayBlur,
    desktop_icon::AppIconSlot,
    overlay::{self, Overlay, OverlayGeometry, start_fade},
    text::{LabelCache, MonogramCache},
    transition::Fade,
};

#[derive(Default)]
pub(super) struct Switcher {
    view: Option<View>,
    pressed: Option<WindowMapping>,
    cancelled: bool,
    scroll_accum: f64,
    scroll_steps: i32,
}

struct CardCache {
    hero_card: Id,
    hero_edge: Id,
    hero_shadow: Id,
    hero_well: Id,
    badge_bg: Id,
    badge_edge: Id,
    badge_shadow: Id,
    dock_card: Id,
    dock_edge: Id,
    hero_icon: AppIconSlot,
    dock_icon: AppIconSlot,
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
            badge_bg: Id::new(),
            badge_edge: Id::new(),
            badge_shadow: Id::new(),
            dock_card: Id::new(),
            dock_edge: Id::new(),
            hero_icon: AppIconSlot::default(),
            dock_icon: AppIconSlot::default(),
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
    wrap: bool,
    backdrop_blur: OverlayBlur,
    dim: Id,
    dock_panel: Id,
    dock_edge: Id,
    dock_shadow: Id,
    dock_highlight: Id,
    caches: RefCell<HashMap<WindowMapping, CardCache>>,
    hovered_stage: Option<usize>,
    hovered_dock: Option<usize>,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
    track_motion: Option<TrackMotion>,
    revision: CommitCounter,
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
    badge: Rectangle<f64, Logical>,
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

fn relative_delta(raw: f64, count: usize, wrap: bool) -> f64 {
    if !wrap || count <= 2 {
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

pub(super) fn collect_window_sizes(
    windows: &HashMap<super::ObjectId, Window>,
    mappings: &[WindowMapping],
    fallback: Size<f64, Logical>,
) -> Vec<Size<f64, Logical>> {
    mappings
        .iter()
        .map(|mapping| {
            windows
                .get(&mapping.id().surface)
                .filter(|window| window.matches_mapping(mapping))
                .and_then(|window| {
                    window
                        .layout_displayed_size()
                        .or_else(|| window.geometry().map(|g| g.size.to_f64()))
                })
                .filter(|size| size.w > 1.0 && size.h > 1.0)
                .unwrap_or_else(|| (fallback.w * 0.5, fallback.h * 0.5).into())
        })
        .collect()
}

fn strip_position(prefix: &[f64], pos: f64) -> f64 {
    let count = prefix.len().saturating_sub(1);
    if count == 0 {
        return 0.0;
    }
    let total = prefix[count];
    let revolutions = pos.div_euclid(count as f64);
    let rem = pos.rem_euclid(count as f64);
    let idx = (rem.floor() as usize).min(count - 1);
    let frac = rem - idx as f64;
    revolutions * total + prefix[idx] + frac * (prefix[idx + 1] - prefix[idx])
}

impl SpatialLayout {
    fn compute(
        area: Rectangle<i32, Logical>,
        sizes: &[Size<f64, Logical>],
        focus_pos: f64,
        wrap: bool,
    ) -> Self {
        let count = sizes.len();
        let aw = f64::from(area.size.w).max(120.0);
        let ah = f64::from(area.size.h).max(100.0);
        let ox = f64::from(area.loc.x);
        let oy = f64::from(area.loc.y);

        let dock_bottom = (ah * 0.04).clamp(10.0, 26.0);
        let dock_h = (ah * 0.16).clamp(48.0, 88.0);
        let dock_pad = 8.0;
        let dock_gap = 8.0;
        let mini_h = (dock_h - dock_pad * 2.0).max(28.0);
        let mini_inner_h = (mini_h - 7.0).max(16.0);
        let max_dock_w = (aw - 36.0).max(96.0);

        let mut mini_widths: Vec<f64> = sizes
            .iter()
            .map(|sz| {
                let aspect = (sz.w / sz.h.max(1.0)).clamp(0.45, 2.6);
                (mini_inner_h * aspect + 7.0)
                    .round()
                    .clamp(32.0, mini_h * 2.5)
            })
            .collect();

        let gaps_w = (count.saturating_sub(1) as f64) * dock_gap;
        let max_inner_dock_w = (max_dock_w - dock_pad * 2.0).max(48.0);
        let raw_sum_w: f64 = mini_widths.iter().sum();
        if count > 0 && count <= 12 && raw_sum_w + gaps_w > max_inner_dock_w {
            let budget = (max_inner_dock_w - gaps_w).max(count as f64 * 32.0);
            let factor = (budget / raw_sum_w.max(1.0)).clamp(0.5, 1.0);
            for w in &mut mini_widths {
                *w = (*w * factor).floor().max(32.0);
            }
        }

        let mut dock_x_offsets = Vec::with_capacity(count + 1);
        dock_x_offsets.push(0.0);
        for (i, &w) in mini_widths.iter().enumerate() {
            let sep = if i + 1 < count { dock_gap } else { 0.0 };
            dock_x_offsets.push(dock_x_offsets[i] + w + sep);
        }
        let total_strip_w = *dock_x_offsets.last().unwrap_or(&0.0);
        let inner_dock_w = total_strip_w.min(max_inner_dock_w);
        let dock_w = inner_dock_w + dock_pad * 2.0;
        let dock_x = ox + (aw - dock_w) * 0.5;
        let dock_y = oy + ah - dock_bottom - dock_h;
        let dock_panel = Rectangle::new((dock_x, dock_y).into(), (dock_w, dock_h).into());

        let normalized_focus = if count == 0 {
            0.0
        } else if wrap {
            focus_pos.rem_euclid(count as f64)
        } else {
            focus_pos.clamp(0.0, (count - 1) as f64)
        };

        let (focus_local_x, focus_mini_w) = if count == 0 {
            (0.0, 48.0)
        } else {
            let i0 = (normalized_focus.floor() as usize).min(count - 1);
            let frac = normalized_focus - i0 as f64;
            if wrap && i0 + 1 == count && frac > 0.0 {
                // Smoothly interpolate across wrap seam when wrapping from last to first
                let x0 = dock_x_offsets[i0];
                let w0 = mini_widths[i0];
                let x1 = dock_x_offsets[0];
                let w1 = mini_widths[0];
                (x0 + (x1 - x0) * frac, w0 + (w1 - w0) * frac)
            } else {
                let i1 = (i0 + 1).min(count - 1);
                let x0 = dock_x_offsets[i0];
                let x1 = dock_x_offsets[i1];
                let w0 = mini_widths[i0];
                let w1 = mini_widths[i1];
                (x0 + (x1 - x0) * frac, w0 + (w1 - w0) * frac)
            }
        };

        let strip_scroll = if total_strip_w > inner_dock_w {
            let center_target = focus_local_x + focus_mini_w * 0.5;
            (center_target - inner_dock_w * 0.5).clamp(0.0, total_strip_w - inner_dock_w)
        } else {
            0.0
        };

        let strip_origin_x = dock_x + dock_pad - strip_scroll;
        let clip_left = dock_x + dock_pad - 1.0;
        let clip_right = dock_x + dock_w - dock_pad + 1.0;
        let mut dock_cards = Vec::with_capacity(count);
        for (index, &mw) in mini_widths.iter().enumerate() {
            let x = strip_origin_x + dock_x_offsets[index];
            if x + mw <= clip_left || x >= clip_right {
                continue;
            }
            let proximity =
                (1.0 - relative_delta(index as f64 - focus_pos, count, wrap).abs()).clamp(0.0, 1.0);
            let lift = 3.5 * proximity;
            let rect = Rectangle::new((x, dock_y + dock_pad - lift).into(), (mw, mini_h).into());
            dock_cards.push((index, rect));
        }

        let hl_x = (strip_origin_x + focus_local_x).clamp(
            dock_x + dock_pad,
            (dock_x + dock_w - dock_pad - focus_mini_w).max(dock_x + dock_pad),
        );
        let highlight = Rectangle::new(
            (hl_x, dock_y + dock_pad - 3.5).into(),
            (focus_mini_w, mini_h).into(),
        );

        let top_margin = (ah * 0.05).clamp(14.0, 34.0);
        let caption_space = (ah * 0.075).clamp(26.0, 40.0);
        let stage_top = oy + top_margin + caption_space;
        let stage_bottom = (dock_y - (ah * 0.055).clamp(16.0, 34.0)).max(stage_top + 64.0);
        let stage_h = stage_bottom - stage_top;

        let base_pad = 9.0;
        let max_inner_w =
            ((aw * 0.58).clamp(160.0, 1080.0).min(aw - 32.0) - base_pad * 2.0).max(80.0);
        let max_inner_h = ((stage_h * 0.92).clamp(96.0, 680.0) - base_pad * 2.0).max(64.0);
        let output_fit = (max_inner_w / aw).min(max_inner_h / ah);
        let min_major = (aw.min(ah) * 0.36).clamp(110.0, 280.0);

        let mut base_cards: Vec<(f64, f64)> = Vec::with_capacity(count);
        for sz in sizes {
            let mut cw = sz.w.max(1.0) * output_fit;
            let mut ch = sz.h.max(1.0) * output_fit;
            let major = cw.max(ch);
            if major < min_major {
                let boost = min_major / major;
                cw *= boost;
                ch *= boost;
            }
            let cap = (max_inner_w / cw).min(max_inner_h / ch).min(1.0);
            cw = (cw * cap).max(48.0);
            ch = (ch * cap).max(40.0);
            base_cards.push((cw + base_pad * 2.0, ch + base_pad * 2.0));
        }

        let stage_gap = 24.0;
        let mut stage_prefix = Vec::with_capacity(count + 1);
        stage_prefix.push(0.0);
        for i in 0..count {
            let next = (i + 1) % count;
            let (wi, wn) = (base_cards[i].0, base_cards[next].0);
            let step = (wi * 0.5 + wn * 0.395).max(wi * 0.395 + wn * 0.5) + stage_gap;
            stage_prefix.push(stage_prefix[i] + step);
        }
        let camera_x = strip_position(&stage_prefix, focus_pos);

        let stage_center_x = ox + aw * 0.5;
        let stage_center_y = stage_top + stage_h * 0.5;

        let mut stage = Vec::new();
        for (index, &(hero_w, hero_h)) in base_cards.iter().enumerate() {
            let rel = relative_delta(index as f64 - focus_pos, count, wrap);
            if rel.abs() > 2.35 {
                continue;
            }
            let dist = rel.abs();
            let scale =
                (1.0 - 0.21 * dist.min(1.5) - 0.09 * (dist - 1.5).max(0.0)).clamp(0.55, 1.0);
            let pad = (base_pad * scale).clamp(5.0, 11.0);
            let inner_w = (hero_w - base_pad * 2.0) * scale;
            let inner_h = (hero_h - base_pad * 2.0) * scale;
            let w = inner_w + pad * 2.0;
            let h = inner_h + pad * 2.0;
            let strip_dx = strip_position(&stage_prefix, focus_pos + rel) - camera_x;
            let compress = if dist <= 1.0 {
                1.0
            } else {
                (1.0 + (dist - 1.0) * 0.78) / dist
            };
            let cx = stage_center_x + strip_dx * compress;
            let cy = stage_center_y + dist.min(2.0) * 6.0;
            let card = Rectangle::new((cx - w * 0.5, cy - h * 0.5).into(), (w, h).into());
            let well = inset(card, pad);

            // Straddling oversized 3D app icon badge across the bottom border of the card
            let badge_dim = (38.0 * scale).round().clamp(24.0, 40.0);
            let badge = Rectangle::new(
                (
                    cx - badge_dim * 0.5,
                    card.loc.y + card.size.h - badge_dim * 0.56,
                )
                    .into(),
                (badge_dim, badge_dim).into(),
            );

            stage.push(StageCard {
                index,
                rel,
                card,
                well,
                badge,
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
        let mut dirty = false;
        if view.fade.is_some() || view.track_motion.is_some() {
            dirty = true;
        }
        if dirty {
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
        wrap: bool,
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
            if view.open
                && view.windows == windows
                && view.selected == selected
                && view.wrap == wrap
            {
                return;
            }
            view.wrap = wrap;
            if animate
                && !windows.is_empty()
                && view.windows == windows
                && view.selected != selected
            {
                let current = view.focus_position();
                let delta = relative_delta(selected as f64 - current, windows.len(), wrap);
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
            }
            view.selected = selected;
            view.revision.increment();
        } else {
            self.state.switcher.scroll_accum = 0.0;
            self.state.switcher.scroll_steps = 0;
            self.state.switcher.cancelled = false;
            self.state.switcher.view = Some(View {
                output: output.clone(),
                windows: windows.to_vec(),
                selected,
                wrap,
                backdrop_blur: OverlayBlur::default(),
                dim: Id::new(),
                dock_panel: Id::new(),
                dock_edge: Id::new(),
                dock_shadow: Id::new(),
                dock_highlight: Id::new(),
                caches: RefCell::new(HashMap::new()),
                hovered_stage: None,
                hovered_dock: None,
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
            if view.hovered_stage.take().is_some() || view.hovered_dock.take().is_some() {
                view.revision.increment();
                self.state.output_update = true;
            }
            return;
        };
        let area = output.configuration.bounds();
        let bounds = area.to_i32_round();
        let sizes = collect_window_sizes(&self.state.windows, &view.windows, area.size);
        let layout = SpatialLayout::compute(bounds, &sizes, view.focus_position(), view.wrap);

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
                let badge_radius = (card.badge.size.w * 0.30).round() as u32;
                if Shape::contains(view.stage_rect(bounds, card.card), 16, point)
                    || Shape::contains(view.stage_rect(bounds, card.badge), badge_radius, point)
                {
                    if card.index != view.selected {
                        next_stage = Some(card.index);
                    }
                    break;
                }
            }
        }

        if (view.hovered_stage, view.hovered_dock) != (next_stage, next_dock) {
            view.hovered_stage = next_stage;
            view.hovered_dock = next_dock;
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
        let sizes = collect_window_sizes(&self.state.windows, &view.windows, bounds.size);
        let layout = SpatialLayout::compute(area, &sizes, view.focus_position(), view.wrap);

        if Shape::contains(view.dock_rect(layout.dock.panel), 18, point) {
            if button == 0x110
                && let Some((index, _)) = layout
                    .dock
                    .cards
                    .iter()
                    .find(|(_, card)| Shape::contains(view.dock_rect(*card), 8, point))
            {
                self.state.switcher.pressed = Some(view.windows[*index].clone());
            }
            return true;
        }

        for card in &layout.stage {
            let badge_radius = (card.badge.size.w * 0.30).round() as u32;
            if Shape::contains(view.stage_rect(area, card.card), 16, point)
                || Shape::contains(view.stage_rect(area, card.badge), badge_radius, point)
            {
                if button == 0x110 {
                    self.state.switcher.pressed = Some(view.windows[card.index].clone());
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
        let sizes = collect_window_sizes(&self.state.windows, &view.windows, area.size);
        let layout = SpatialLayout::compute(bounds, &sizes, view.focus_position(), view.wrap);
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            blur: blur_programs,
            output: geometry.output,
            revision: view.revision,
            target: geometry.target,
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
                                placed_mini.loc.x + placed_mini.size.w - 19.0,
                                placed_mini.loc.y + placed_mini.size.h - 19.0,
                            )
                                .into(),
                            (16.0, 16.0).into(),
                        );
                        self.push_window_icon(
                            renderer,
                            window,
                            &mut cache.dock_icon,
                            &mut cache.dock_monogram,
                            geometry.shape(badge_rect, 4).rect,
                            16,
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

        // 2. Main Panoramic Spatial Carousel (Option D: Clean Caption + Straddling 3D App Badge)
        for stage_card in &layout.stage {
            let mapping = &view.windows[stage_card.index];
            let cache = caches.entry(mapping.clone()).or_default();
            let focus_weight = (1.0 - stage_card.rel.abs()).clamp(0.0, 1.0) as f32;
            let side_alpha = (1.0 - 0.16 * stage_card.rel.abs().min(2.0) as f32).clamp(0.55, 1.0);
            let chrome_opacity = view.opacity * side_alpha;

            let placed_card = view.stage_rect(bounds, stage_card.card);
            let placed_well = view.stage_rect(bounds, stage_card.well);
            let placed_badge = view.stage_rect(bounds, stage_card.badge);

            if let Some(window) = self
                .window(mapping.id())
                .filter(|window| window.matches_mapping(mapping))
            {
                // Frameless pure-white caption with soft dark halo above the Hero window
                if focus_weight > 0.35 && placed_card.size.w >= 96.0 {
                    let caption_alpha =
                        view.opacity * ((focus_weight - 0.35) / 0.65).clamp(0.0, 1.0);
                    let max_caption_w = (placed_card.size.w * 0.96).floor() as i32;
                    let caption_h = 28;
                    let raw_title = window
                        .title()
                        .filter(|t| !t.trim().is_empty())
                        .or_else(|| window.app_id().filter(|id| !id.trim().is_empty()));
                    let base_title = raw_title.as_deref().unwrap_or("Window");
                    let decorated_title;
                    let title_str = if window.is_minimized() {
                        decorated_title = format!("{base_title}  ·  Minimized");
                        decorated_title.as_str()
                    } else {
                        base_title
                    };
                    let font_px = (14.5 * stage_card.scale.sqrt()).clamp(12.5, 15.5) as f32;
                    if let Some(label) = cache.title.render_glow(
                        title_str,
                        max_caption_w,
                        caption_h,
                        font_px,
                        scale,
                        [248, 250, 255, 252],
                    ) {
                        let lw = f64::from(label.logical_size().w);
                        let lh = f64::from(label.logical_size().h);
                        let caption_rect = Rectangle::new(
                            (
                                placed_card.loc.x + (placed_card.size.w - lw) * 0.5,
                                placed_card.loc.y - lh - 9.0,
                            )
                                .into(),
                            (lw, lh).into(),
                        );
                        let phys = geometry.shape(caption_rect, 0).rect;
                        elements.push(label.element(renderer, phys.loc, caption_alpha)?);
                    }
                }

                // Straddling oversized 3D application icon badge on the bottom edge
                let badge_dim = placed_badge.size.w;
                if badge_dim >= 18.0 {
                    let badge_radius = (badge_dim * 0.30).round().max(6.0) as u32;
                    let badge_shape = geometry.shape(placed_badge, badge_radius);
                    let icon_inset = (badge_dim * 0.11).clamp(2.5, 4.5);
                    let icon_rect = inset(placed_badge, icon_inset);
                    let icon_logical = icon_rect.size.w.round().max(14.0) as i32;

                    self.push_window_icon(
                        renderer,
                        window,
                        &mut cache.hero_icon,
                        &mut cache.hero_monogram,
                        geometry
                            .shape(icon_rect, badge_radius.saturating_sub(2))
                            .rect,
                        icon_logical,
                        scale,
                        chrome_opacity,
                        &mut elements,
                    )?;

                    let mut badge_ring = if focus_weight > 0.5 {
                        theme_accent
                    } else {
                        overlay::OUTLINE
                    };
                    badge_ring[3] = if focus_weight > 0.5 { 0.65 } else { 0.28 };
                    elements.push(overlay.stroke(
                        &cache.badge_edge,
                        badge_shape,
                        if focus_weight > 0.5 { 1.5 } else { 1.0 },
                        overlay::color(badge_ring, chrome_opacity),
                    ));
                    elements.push(overlay.fill(
                        &cache.badge_bg,
                        badge_shape,
                        overlay::color([0.072, 0.078, 0.118, 0.96], chrome_opacity),
                    ));
                    let mut badge_shadow = inset(placed_badge, -2.5);
                    badge_shadow.loc.y += 4.0 * stage_card.scale;
                    elements.push(overlay.fill(
                        &cache.badge_shadow,
                        geometry.shape(badge_shadow, badge_radius + 3),
                        overlay::color([0.006, 0.008, 0.018, 0.42], chrome_opacity),
                    ));
                }

                // Live Window Surface Preview inside the Card Well
                let well_radius = (11.0 * stage_card.scale).round().max(6.0) as u32;
                let well_shape = geometry.shape(placed_well, well_radius);
                let well_bounds = well_shape.rect.to_i32_round::<i32>();
                if !well_bounds.is_empty() {
                    let preview_opacity = if window.is_minimized() {
                        view.opacity * 0.88
                    } else {
                        view.opacity
                    };
                    self.push_window_preview(
                        renderer,
                        window,
                        well_shape,
                        well_bounds,
                        scale,
                        preview_opacity,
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
        icon_slot: &mut AppIconSlot,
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
        if let Some(real_icon) =
            icon_slot.render(renderer, window, phys_rect, logical_size, scale, opacity)?
        {
            elements.push(real_icon);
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
        let unclipped_bounds = Rectangle::new(corner, fitted);
        let clip_bounds = content_shape.rect.to_i32_round();
        let Some(dst_bounds) = unclipped_bounds.intersection(clip_bounds) else {
            return Ok(());
        };
        let clipped_to_container = dst_bounds != unclipped_bounds;
        if self.state.window_blocked_for(window, overlay.target) {
            let mut blocked = content_shape;
            if !clipped_to_container {
                blocked.rect = dst_bounds.to_f64();
            }
            blocked.radius = blocked.radius.min(
                (blocked.rect.size.w / blocked.scale.x).min(blocked.rect.size.h / blocked.scale.y)
                    / 2.,
            );
            elements.push(overlay.fill(
                &window.block_out_id,
                blocked,
                overlay::color([0.0, 0.0, 0.0, 1.0], opacity),
            ));
            return Ok(());
        }
        let offset = Point::<f64, Logical>::from((
            -f64::from(geometry.loc.x),
            -f64::from(geometry.loc.y) + f64::from(window.titlebar_height()),
        ))
        .to_physical(scale);
        if window.titlebar_height() > 0
            && let Some(titlebar) = self.state.window_titlebar_element(
                renderer,
                window,
                super::titlebar::TitlebarRenderParams {
                    location: corner.to_f64(),
                    resize: Scale::from(fit),
                    scale,
                    opacity,
                    corner_radius: self.state.appearance.corner_radius,
                },
            )?
        {
            if clipped_to_container {
                if let Some(cropped) = CropRenderElement::from_element(titlebar, scale, dst_bounds)
                {
                    elements.push(SceneElement::CroppedDecoration(cropped));
                }
            } else {
                elements.push(SceneElement::Decoration(titlebar));
            }
        }
        self.append_fitted_surface_preview(
            renderer,
            window.surface(),
            offset,
            corner,
            fit,
            dst_bounds,
            content_shape,
            clipped_to_container,
            scale,
            opacity,
            overlay,
            slot_plane,
            elements,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_surface_preview<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        surface: &super::WlSurface,
        geometry: Rectangle<i32, Logical>,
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
        if geometry.size.is_empty() || bounds.is_empty() {
            return Ok(());
        }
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
        let unclipped_bounds = Rectangle::new(corner, fitted);
        let Some(dst_bounds) = unclipped_bounds.intersection(content_shape.rect.to_i32_round())
        else {
            return Ok(());
        };
        let clipped_to_container = dst_bounds != unclipped_bounds;
        let offset =
            Point::<f64, Logical>::from((-f64::from(geometry.loc.x), -f64::from(geometry.loc.y)))
                .to_physical(scale);
        self.append_fitted_surface_preview(
            renderer,
            surface,
            offset,
            corner,
            fit,
            dst_bounds,
            content_shape,
            clipped_to_container,
            scale,
            opacity,
            overlay,
            slot_plane,
            elements,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_fitted_surface_preview<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        surface: &super::WlSurface,
        offset: Point<f64, Physical>,
        corner: Point<i32, Physical>,
        fit: f64,
        dst_bounds: Rectangle<i32, Physical>,
        content_shape: Shape,
        clipped_to_container: bool,
        scale: Scale<f64>,
        opacity: f32,
        overlay: &Overlay<'_, R>,
        slot_plane: usize,
        elements: &mut Vec<SceneElement<R>>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let mut tree = Vec::new();
        self.append_surface_tree_render_elements(
            surface,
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
            if !clipped_to_container {
                clip.rect = dst_bounds.to_f64();
            }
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

pub(super) fn inset(rect: Rectangle<f64, Logical>, margin: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(
        rect.loc + Point::from((margin, margin)),
        (
            (rect.size.w - margin * 2.).max(0.0),
            (rect.size.h - margin * 2.).max(0.0),
        )
            .into(),
    )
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
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }
    fn damage_since(
        &self,
        _: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.revision) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_layout_preserves_window_aspect_ratios_and_scales_relative_sizes() {
        let area = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let sizes: Vec<Size<f64, Logical>> = vec![
            (1680.0, 720.0).into(),
            (500.0, 1000.0).into(),
            (480.0, 320.0).into(),
        ];

        let layout_wide = SpatialLayout::compute(area, &sizes, 0.0, true);
        let wide_hero = layout_wide
            .stage
            .iter()
            .find(|c| c.index == 0)
            .expect("wide hero");
        let tall_neighbor = layout_wide
            .stage
            .iter()
            .find(|c| c.index == 1)
            .expect("tall neighbor");
        let wide_aspect = wide_hero.well.size.w / wide_hero.well.size.h;
        assert!(
            (wide_aspect - (1680.0 / 720.0)).abs() < 0.02,
            "expected well aspect 2.333, got {wide_aspect}"
        );

        let layout_tall = SpatialLayout::compute(area, &sizes, 1.0, true);
        let tall_hero = layout_tall
            .stage
            .iter()
            .find(|c| c.index == 1)
            .expect("tall hero");
        let tall_aspect = tall_hero.well.size.w / tall_hero.well.size.h;
        assert!(
            (tall_aspect - 0.5).abs() < 0.02,
            "expected vertical well aspect 0.5, got {tall_aspect}"
        );
        assert!(wide_hero.card.size.w > tall_hero.card.size.w * 1.8);
        assert!(tall_hero.card.size.h > wide_hero.card.size.h * 1.15);

        // Adjacent variable-width cards must not overlap horizontally.
        assert!(
            wide_hero.card.loc.x + wide_hero.card.size.w < tall_neighbor.card.loc.x,
            "wide hero overlapped its right-hand neighbor"
        );

        // Bottom filmstrip cards and highlight also adapt to per-window aspect ratios.
        let mini_wide = layout_wide
            .dock
            .cards
            .iter()
            .find(|(i, _)| *i == 0)
            .unwrap()
            .1;
        let mini_tall = layout_wide
            .dock
            .cards
            .iter()
            .find(|(i, _)| *i == 1)
            .unwrap()
            .1;
        assert!(mini_wide.size.w > mini_tall.size.w * 1.8);
        assert!((layout_wide.dock.highlight.size.w - mini_wide.size.w).abs() < 0.5);
        assert!((layout_tall.dock.highlight.size.w - mini_tall.size.w).abs() < 0.5);
    }
}
