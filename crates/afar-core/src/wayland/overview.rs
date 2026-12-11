use std::{cell::RefCell, collections::HashMap, time::Instant};

use smithay::{
    backend::renderer::element::Id,
    backend::renderer::utils::CommitCounter,
    output::WeakOutput,
    utils::{Logical, Rectangle, Size},
};

use super::{
    SceneElement, WaylandServer, WindowMapping,
    appearance::{AppearanceRenderer, Shape},
    background::OverlayBlur,
    desktop_icon::AppIconSlot,
    overlay::{self, Overlay, OverlayGeometry, start_fade},
    switcher::{collect_window_sizes, inset},
    text::{LabelCache, MonogramCache},
    transition::Fade,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewAction {
    Activate(WindowMapping),
    Close(WindowMapping),
    Cancel,
}

#[derive(Default)]
pub(super) struct Overview {
    view: Option<OverviewView>,
    action: Option<OverviewAction>,
}

struct OverviewCardCache {
    card: Id,
    edge: Id,
    shadow: Id,
    well: Id,
    close_bg: Id,
    close_edge: Id,
    close_label: LabelCache,
    icon: AppIconSlot,
    monogram: MonogramCache,
    title: LabelCache,
}

impl Default for OverviewCardCache {
    fn default() -> Self {
        Self {
            card: Id::new(),
            edge: Id::new(),
            shadow: Id::new(),
            well: Id::new(),
            close_bg: Id::new(),
            close_edge: Id::new(),
            close_label: LabelCache::default(),
            icon: AppIconSlot::default(),
            monogram: MonogramCache::default(),
            title: LabelCache::default(),
        }
    }
}

struct OverviewView {
    output: WeakOutput,
    windows: Vec<WindowMapping>,
    selected: usize,
    query: String,
    backdrop_blur: OverlayBlur,
    dim: Id,
    search_bg: Id,
    search_edge: Id,
    search_label: RefCell<LabelCache>,
    empty_label: RefCell<LabelCache>,
    caches: RefCell<HashMap<WindowMapping, OverviewCardCache>>,
    hovered_card: Option<usize>,
    hovered_close: Option<usize>,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
    gesture_progress: Option<f32>,
    revision: CommitCounter,
}

impl OverviewView {
    fn effective_opacity(&self) -> f32 {
        self.gesture_progress
            .map_or(self.opacity, |p| p.clamp(0.0, 1.0))
    }

    fn animated_rect(
        &self,
        area: Rectangle<i32, Logical>,
        rect: Rectangle<f64, Logical>,
    ) -> Rectangle<f64, Logical> {
        let center = area.loc.to_f64() + (area.size.to_f64() / 2.).to_point();
        let progress = f64::from(self.effective_opacity());
        let zoom = 1.04 - 0.04 * progress;
        Rectangle::new(
            center + (rect.loc - center).upscale(zoom),
            rect.size.upscale(zoom),
        )
    }
}

#[derive(Debug, Clone)]
struct OverviewCardLayout {
    index: usize,
    card: Rectangle<f64, Logical>,
    well: Rectangle<f64, Logical>,
    close: Rectangle<f64, Logical>,
    caption: Rectangle<f64, Logical>,
}

struct OverviewGrid {
    cols: usize,
    search: Rectangle<f64, Logical>,
    cards: Vec<OverviewCardLayout>,
}

impl OverviewGrid {
    fn compute(area: Rectangle<i32, Logical>, sizes: &[Size<f64, Logical>]) -> Self {
        let aw = f64::from(area.size.w).max(160.0);
        let ah = f64::from(area.size.h).max(140.0);
        let ox = f64::from(area.loc.x);
        let oy = f64::from(area.loc.y);

        let max_search_w = (aw - 32.0).clamp(180.0, 420.0);
        let search_w = (aw * 0.34).clamp(180.0, max_search_w);
        let search_h = 34.0;
        let search = Rectangle::new(
            (ox + (aw - search_w) * 0.5, oy + 16.0).into(),
            (search_w, search_h).into(),
        );

        let count = sizes.len();
        if count == 0 {
            return Self {
                cols: 1,
                search,
                cards: Vec::new(),
            };
        }

        let margin = (aw.min(ah) * 0.04).clamp(16.0, 32.0);
        let gap = (aw.min(ah) * 0.025).clamp(12.0, 22.0);
        let grid_x = ox + margin;
        let grid_y = search.loc.y + search.size.h + 18.0;
        let grid_w = (aw - margin * 2.0).max(80.0);
        let grid_h = (oy + ah - margin - grid_y).max(60.0);

        let caption_h = 26.0;
        let inner_pad = 10.0;

        let mut best_cols = 1;
        let mut best_score = -1.0_f64;
        for cols in 1..=count {
            let rows = count.div_ceil(cols);
            let cell_w = (grid_w - gap * (cols - 1) as f64) / cols as f64;
            let cell_h = (grid_h - gap * (rows - 1) as f64) / rows as f64;
            if cell_w < 64.0 || cell_h < 56.0 {
                continue;
            }
            let avail_w = (cell_w - inner_pad * 2.0).max(24.0);
            let avail_h = (cell_h - inner_pad * 2.0 - caption_h).max(20.0);
            let min_area = sizes
                .iter()
                .map(|sz| {
                    let s = (avail_w / sz.w.max(1.0)).min(avail_h / sz.h.max(1.0));
                    (sz.w * s) * (sz.h * s)
                })
                .fold(f64::INFINITY, f64::min);
            if min_area > best_score {
                best_score = min_area;
                best_cols = cols;
            }
        }

        let rows = count.div_ceil(best_cols);
        let cell_w = ((grid_w - gap * (best_cols - 1) as f64) / best_cols as f64).max(48.0);
        let cell_h = ((grid_h - gap * (rows - 1) as f64) / rows as f64).max(48.0);
        let start_y = grid_y + (grid_h - (cell_h * rows as f64 + gap * (rows - 1) as f64)) * 0.5;

        let mut cards = Vec::with_capacity(count);
        for (index, win_size) in sizes.iter().enumerate() {
            let row = index / best_cols;
            let col = index % best_cols;
            let row_items = if row + 1 == rows {
                count - row * best_cols
            } else {
                best_cols
            };
            let row_w = cell_w * row_items as f64 + gap * row_items.saturating_sub(1) as f64;
            let row_x = grid_x + (grid_w - row_w) * 0.5;
            let cell_x = row_x + col as f64 * (cell_w + gap);
            let cell_y = start_y + row as f64 * (cell_h + gap);

            let max_thumb_w = (cell_w - inner_pad * 2.0).max(24.0);
            let max_thumb_h = (cell_h - inner_pad * 2.0 - caption_h).max(20.0);
            let aspect = (win_size.w / win_size.h.max(1.0)).clamp(0.35, 3.2);
            let mut thumb_w = max_thumb_w;
            let mut thumb_h = thumb_w / aspect;
            if thumb_h > max_thumb_h {
                thumb_h = max_thumb_h;
                thumb_w = thumb_h * aspect;
            }

            let card_w = (thumb_w + inner_pad * 2.0).clamp(64.0, cell_w);
            let card_h = (thumb_h + inner_pad * 2.0 + caption_h).clamp(56.0, cell_h);
            let card_x = cell_x + (cell_w - card_w) * 0.5;
            let card_y = cell_y + (cell_h - card_h) * 0.5;
            let card = Rectangle::new((card_x, card_y).into(), (card_w, card_h).into());

            let well = Rectangle::new(
                (card_x + inner_pad, card_y + inner_pad).into(),
                (
                    (card_w - inner_pad * 2.0).max(16.0),
                    (card_h - inner_pad * 2.0 - caption_h).max(16.0),
                )
                    .into(),
            );
            let close_size = 22.0;
            let close = Rectangle::new(
                (
                    card_x + card_w - close_size - 6.0,
                    card_y + 6.0,
                )
                    .into(),
                (close_size, close_size).into(),
            );
            let caption = Rectangle::new(
                (
                    card_x + inner_pad,
                    card_y + card_h - caption_h - 2.0,
                )
                    .into(),
                ((card_w - inner_pad * 2.0).max(16.0), caption_h).into(),
            );

            cards.push(OverviewCardLayout {
                index,
                card,
                well,
                close,
                caption,
            });
        }

        Self {
            cols: best_cols,
            search,
            cards,
        }
    }
}

impl Overview {
    pub(super) fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.effective_opacity() > 0. && output == Some(&view.output)
        })
    }

    pub(super) fn advance(&mut self, now: Instant, speed: f64) -> bool {
        let Some(view) = &mut self.view else {
            return false;
        };
        if view.gesture_progress.is_some() {
            return false;
        }
        let Some((from, fade)) = &mut view.fade else {
            return false;
        };
        view.revision.increment();
        let target = if view.open { 1. } else { 0. };
        if fade.sample(now, speed) {
            view.opacity = target + (*from - target) * fade.rendered as f32;
            true
        } else if view.open {
            view.opacity = 1.;
            view.fade = None;
            false
        } else {
            self.view = None;
            false
        }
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
            view.gesture_progress = None;
            view.revision.increment();
        } else {
            self.view = None;
        }
    }
}

impl WaylandServer {
    pub fn show_window_overview(
        &mut self,
        output: &WeakOutput,
        windows: &[WindowMapping],
        selected: usize,
        query: &str,
    ) {
        let animate = self.state.animate_placements();
        let now = Instant::now();
        if let Some(view) = self
            .state
            .overview
            .view
            .as_mut()
            .filter(|view| view.output == *output)
        {
            if view.open
                && view.windows == windows
                && view.selected == selected
                && view.query == query
                && view.gesture_progress.is_none()
            {
                return;
            }
            if view.windows != windows {
                view.windows.clear();
                view.windows.extend_from_slice(windows);
                view.caches
                    .borrow_mut()
                    .retain(|mapping, _| windows.contains(mapping));
                view.hovered_card = None;
                view.hovered_close = None;
            }
            if !view.open {
                let start = view.effective_opacity();
                view.open = true;
                view.gesture_progress = None;
                view.fade = animate.then(|| (start, start_fade(now)));
                if !animate {
                    view.opacity = 1.;
                }
            }
            view.selected = selected;
            if view.query != query {
                view.query.clear();
                view.query.push_str(query);
            }
            view.revision.increment();
        } else {
            self.state.overview.action = None;
            self.state.overview.view = Some(OverviewView {
                output: output.clone(),
                windows: windows.to_vec(),
                selected,
                query: query.to_owned(),
                backdrop_blur: OverlayBlur::default(),
                dim: Id::new(),
                search_bg: Id::new(),
                search_edge: Id::new(),
                search_label: RefCell::new(LabelCache::default()),
                empty_label: RefCell::new(LabelCache::default()),
                caches: RefCell::new(HashMap::new()),
                hovered_card: None,
                hovered_close: None,
                open: true,
                opacity: if animate { 0. } else { 1. },
                fade: animate.then(|| (0., start_fade(now))),
                gesture_progress: None,
                revision: CommitCounter::default(),
            });
        }
        self.state.output_update = true;
    }

    pub fn set_overview_gesture_progress(&mut self, progress: Option<f32>) {
        let animate = self.state.animate_placements();
        let Some(view) = &mut self.state.overview.view else {
            return;
        };
        match progress {
            Some(progress) => {
                let clamped = progress.clamp(0.0, 1.0);
                view.open = true;
                view.fade = None;
                view.opacity = clamped;
                view.gesture_progress = Some(clamped);
            }
            None => {
                if let Some(current) = view.gesture_progress.take() {
                    view.opacity = current;
                    if view.open {
                        if animate && current < 1.0 {
                            view.fade = Some((current, start_fade(Instant::now())));
                        } else {
                            view.opacity = 1.;
                            view.fade = None;
                        }
                    }
                }
            }
        }
        view.revision.increment();
        self.state.output_update = true;
    }

    pub fn hide_window_overview(&mut self) -> bool {
        self.state.overview.action = None;
        let animate = self.state.animate_placements();
        let Some(view) = &mut self.state.overview.view else {
            return false;
        };
        let current = view.effective_opacity();
        view.gesture_progress = None;
        view.opacity = current;
        if !view.open && view.fade.is_some() {
            return false;
        }
        view.hovered_card = None;
        view.hovered_close = None;
        if animate && current > 0. {
            view.open = false;
            view.fade = Some((current, start_fade(Instant::now())));
            view.revision.increment();
        } else {
            self.state.overview.view = None;
        }
        self.state.output_update = true;
        true
    }

    pub fn clear_window_overview(&mut self) {
        self.state.overview.action = None;
        self.state.output_update |= self.state.overview.view.take().is_some();
    }

    pub fn window_overview_visible(&self) -> bool {
        self.state
            .overview
            .view
            .as_ref()
            .is_some_and(|view| view.open && view.effective_opacity() > 0.)
    }

    pub fn window_overview_grid_columns(&self) -> usize {
        let Some(view) = self
            .state
            .overview
            .view
            .as_ref()
            .filter(|view| view.open)
        else {
            return 1;
        };
        let Some(output) = self.state.outputs.get(&view.output) else {
            return 1;
        };
        let bounds = output.configuration.bounds();
        let sizes = collect_window_sizes(&self.state.windows, &view.windows, bounds.size);
        OverviewGrid::compute(bounds.to_i32_round(), &sizes).cols
    }

    pub(super) fn refresh_overview_hover(&mut self) {
        let pointer = self.cursor_position();
        let Some(view) = self
            .state
            .overview
            .view
            .as_mut()
            .filter(|view| view.open && view.effective_opacity() > 0.)
        else {
            return;
        };
        let Some((point, output)) = pointer.zip(self.state.outputs.get(&view.output)) else {
            if view.hovered_card.take().is_some() || view.hovered_close.take().is_some() {
                view.revision.increment();
                self.state.output_update = true;
            }
            return;
        };
        let area = output.configuration.bounds().to_i32_round();
        let sizes = collect_window_sizes(&self.state.windows, &view.windows, area.size.to_f64());
        let grid = OverviewGrid::compute(area, &sizes);

        let mut next_card = None;
        let mut next_close = None;
        for card in &grid.cards {
            let placed_card = view.animated_rect(area, card.card);
            if Shape::contains(placed_card, 14, point) {
                next_card = Some(card.index);
                let placed_close = view.animated_rect(area, card.close);
                if Shape::contains(placed_close, 11, point) {
                    next_close = Some(card.index);
                }
                break;
            }
        }

        if (view.hovered_card, view.hovered_close) != (next_card, next_close) {
            view.hovered_card = next_card;
            view.hovered_close = next_close;
            view.revision.increment();
            self.state.output_update = true;
        }
    }

    pub fn window_overview_press(&mut self, button: u32) -> bool {
        if !self.input_active() || self.session_locked() || self.pointer_grabbed() {
            return false;
        }
        let Some(view) = self
            .state
            .overview
            .view
            .as_ref()
            .filter(|view| view.open && view.effective_opacity() > 0.)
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
        let grid = OverviewGrid::compute(area, &sizes);

        for card in &grid.cards {
            let placed_card = view.animated_rect(area, card.card);
            if Shape::contains(placed_card, 14, point) {
                let mapping = view.windows[card.index].clone();
                let placed_close = view.animated_rect(area, card.close);
                if button == 0x112 || (button == 0x110 && Shape::contains(placed_close, 11, point)) {
                    self.state.overview.action = Some(OverviewAction::Close(mapping));
                } else if button == 0x110 {
                    self.state.overview.action = Some(OverviewAction::Activate(mapping));
                }
                return true;
            }
        }

        if Shape::contains(view.animated_rect(area, grid.search), 12, point) {
            return true;
        }

        if button == 0x110 || button == 0x111 {
            self.state.overview.action = Some(OverviewAction::Cancel);
        }
        true
    }

    pub fn take_window_overview_action(&mut self) -> Option<OverviewAction> {
        self.state.overview.action.take()
    }

    pub(super) fn overview_elements<R: AppearanceRenderer>(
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
        let Some(view) = self.state.overview.view.as_ref().filter(|view| {
            view.effective_opacity() > 0. && !self.session_locked() && output == Some(&view.output)
        }) else {
            return Ok(Vec::new());
        };
        let opacity = view.effective_opacity();
        let area = self
            .state
            .outputs
            .get(&view.output)
            .unwrap()
            .configuration
            .bounds();
        let bounds = area.to_i32_round();
        let sizes = collect_window_sizes(&self.state.windows, &view.windows, area.size);
        let grid = OverviewGrid::compute(bounds, &sizes);
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            blur: blur_programs,
            output: geometry.output,
            revision: view.revision,
            target: geometry.target,
        };
        let scale = geometry.scale;
        let shade = |color| overlay::color(color, opacity);
        let theme_accent = overlay::accent_from(self.state.appearance);
        let mut elements = Vec::new();
        let mut caches = view.caches.borrow_mut();

        // 1. Top search/filter pill
        let placed_search = view.animated_rect(bounds, grid.search);
        let search_text = if view.query.is_empty() {
            "Type to filter windows"
        } else {
            view.query.as_str()
        };
        let search_color = if view.query.is_empty() {
            [176, 184, 206, 210]
        } else {
            [246, 248, 255, 252]
        };
        let mut search_cache = view.search_label.borrow_mut();
        let mut search_label = search_cache.render(
            search_text,
            (placed_search.size.w - 28.0).max(32.0) as i32,
            24,
            13.5,
            scale,
            search_color,
        );
        if let Some(label) = search_label.take() {
            let lw = f64::from(label.logical_size().w);
            let lh = f64::from(label.logical_size().h);
            let label_rect = Rectangle::new(
                (
                    placed_search.loc.x + (placed_search.size.w - lw) * 0.5,
                    placed_search.loc.y + (placed_search.size.h - lh) * 0.5,
                )
                    .into(),
                (lw, lh).into(),
            );
            elements.push(
                label.element(renderer, geometry.shape(label_rect, 0).rect.loc, opacity)?,
            );
        }
        let search_shape = geometry.shape(placed_search, 12);
        let search_outline = if view.query.is_empty() {
            overlay::OUTLINE
        } else {
            let mut c = theme_accent;
            c[3] = 0.72;
            c
        };
        elements.push(overlay.stroke(&view.search_edge, search_shape, 1.0, shade(search_outline)));
        let search_fill = if overlay.has_blur() {
            overlay::PANEL_GLASS
        } else {
            overlay::PANEL
        };
        elements.push(overlay.fill(&view.search_bg, search_shape, shade(search_fill)));

        // 2. Window Grid Cards
        if grid.cards.is_empty() {
            let mut empty_cache = view.empty_label.borrow_mut();
            if let Some(label) = empty_cache.render_glow(
                "No matching windows",
                (bounds.size.w - 64).max(64),
                32,
                16.0,
                scale,
                [226, 232, 246, 235],
            ) {
                let lw = f64::from(label.logical_size().w);
                let lh = f64::from(label.logical_size().h);
                let empty_rect = Rectangle::new(
                    (
                        f64::from(bounds.loc.x) + (f64::from(bounds.size.w) - lw) * 0.5,
                        f64::from(bounds.loc.y) + (f64::from(bounds.size.h) - lh) * 0.5,
                    )
                        .into(),
                    (lw, lh).into(),
                );
                elements.push(label.element(
                    renderer,
                    geometry.shape(empty_rect, 0).rect.loc,
                    opacity,
                )?);
            }
        } else {
            for card in &grid.cards {
                let mapping = &view.windows[card.index];
                let cache = caches.entry(mapping.clone()).or_default();
                let selected = view.selected == card.index;
                let hovered = view.hovered_card == Some(card.index);
                let close_hovered = view.hovered_close == Some(card.index);

                let placed_card = view.animated_rect(bounds, card.card);
                let placed_well = view.animated_rect(bounds, card.well);
                let placed_close = view.animated_rect(bounds, card.close);
                let placed_caption = view.animated_rect(bounds, card.caption);

                if let Some(window) = self
                    .window(mapping.id())
                    .filter(|window| window.matches_mapping(mapping))
                {
                    if selected || hovered {
                        let close_shape = geometry.shape(placed_close, 11);
                        if let Some(x_lbl) = cache.close_label.render(
                            "×",
                            18,
                            18,
                            13.0,
                            scale,
                            [250, 250, 255, 250],
                        ) {
                            let lw = f64::from(x_lbl.logical_size().w);
                            let lh = f64::from(x_lbl.logical_size().h);
                            let x_rect = Rectangle::new(
                                (
                                    placed_close.loc.x + (placed_close.size.w - lw) * 0.5,
                                    placed_close.loc.y + (placed_close.size.h - lh) * 0.5,
                                )
                                    .into(),
                                (lw, lh).into(),
                            );
                            elements.push(x_lbl.element(
                                renderer,
                                geometry.shape(x_rect, 0).rect.loc,
                                opacity,
                            )?);
                        }
                        elements.push(overlay.stroke(
                            &cache.close_edge,
                            close_shape,
                            1.0,
                            shade([1.0, 1.0, 1.0, 0.28]),
                        ));
                        let close_fill = if close_hovered {
                            [0.86, 0.25, 0.28, 0.94]
                        } else {
                            [0.09, 0.10, 0.14, 0.86]
                        };
                        elements.push(overlay.fill(&cache.close_bg, close_shape, shade(close_fill)));
                    }

                    let icon_size = 18.0;
                    let icon_rect = Rectangle::new(
                        (
                            placed_caption.loc.x,
                            placed_caption.loc.y + (placed_caption.size.h - icon_size) * 0.5,
                        )
                            .into(),
                        (icon_size, icon_size).into(),
                    );
                    self.push_window_icon(
                        renderer,
                        window,
                        &mut cache.icon,
                        &mut cache.monogram,
                        geometry.shape(icon_rect, 4).rect,
                        18,
                        scale,
                        opacity,
                        &mut elements,
                    )?;

                    let raw_title = window
                        .title()
                        .filter(|t| !t.trim().is_empty())
                        .or_else(|| window.app_id().filter(|id| !id.trim().is_empty()));
                    let base_title = raw_title.as_deref().unwrap_or("Window");
                    let decorated;
                    let title_str = if window.is_minimized() {
                        decorated = format!("{base_title} · Minimized");
                        decorated.as_str()
                    } else {
                        base_title
                    };
                    let text_max_w = (placed_caption.size.w - icon_size - 8.0).max(24.0) as i32;
                    if let Some(title) = cache.title.render(
                        title_str,
                        text_max_w,
                        22,
                        12.5,
                        scale,
                        [242, 246, 255, 246],
                    ) {
                        let lw = f64::from(title.logical_size().w);
                        let lh = f64::from(title.logical_size().h);
                        let title_rect = Rectangle::new(
                            (
                                placed_caption.loc.x + icon_size + 7.0,
                                placed_caption.loc.y + (placed_caption.size.h - lh) * 0.5,
                            )
                                .into(),
                            (lw, lh).into(),
                        );
                        elements.push(title.element(
                            renderer,
                            geometry.shape(title_rect, 0).rect.loc,
                            opacity,
                        )?);
                    }

                    let well_shape = geometry.shape(placed_well, 8);
                    let well_bounds = well_shape.rect.to_i32_round::<i32>();
                    if !well_bounds.is_empty() {
                        let preview_opacity = if window.is_minimized() {
                            opacity * 0.72
                        } else {
                            opacity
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
                            &cache.well,
                            well_shape,
                            shade([0.048, 0.052, 0.074, 0.92]),
                        ));
                    }
                }

                let card_shape = geometry.shape(placed_card, 14);
                let (stroke_w, stroke_color) = if selected {
                    let mut c = theme_accent;
                    c[3] = 0.96;
                    (2.2, c)
                } else if hovered {
                    (1.4, [0.90, 0.93, 1.0, 0.48])
                } else {
                    (1.0, overlay::OUTLINE)
                };
                elements.push(overlay.stroke(&cache.edge, card_shape, stroke_w, shade(stroke_color)));

                let card_fill = if hovered {
                    overlay::CARD_HOVER
                } else if overlay.has_blur() {
                    [0.105, 0.112, 0.156, 0.82]
                } else {
                    overlay::CARD
                };
                elements.push(overlay.fill(&cache.card, card_shape, shade(card_fill)));

                let mut shadow = inset(placed_card, -4.0);
                shadow.loc.y += 8.0;
                elements.push(overlay.fill(
                    &cache.shadow,
                    geometry.shape(shadow, 18),
                    shade([0.008, 0.010, 0.022, if selected { 0.36 } else { 0.24 }]),
                ));
            }
        }

        // 3. Recessed Dim + Blur Backdrop
        let full_shape = geometry.shape(area, 0);
        let dim_alpha = if overlay.has_blur() { 0.46 } else { 0.56 };
        elements.push(overlay.fill(
            &view.dim,
            full_shape,
            shade([0.025, 0.028, 0.048, dim_alpha]),
        ));
        if let Some(blur) = overlay.blur(&view.backdrop_blur, full_shape, opacity) {
            elements.push(blur);
        }

        Ok(elements)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_grid_preserves_aspect_ratios_and_avoids_overlap() {
        let area = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let sizes: Vec<Size<f64, Logical>> = vec![
            (1600.0, 900.0).into(),
            (600.0, 1000.0).into(),
            (1200.0, 800.0).into(),
            (900.0, 900.0).into(),
            (1400.0, 700.0).into(),
        ];

        let grid = OverviewGrid::compute(area, &sizes);
        assert!(grid.cols >= 2);
        assert_eq!(grid.cards.len(), sizes.len());

        let bounds = area.to_f64();
        for (i, a) in grid.cards.iter().enumerate() {
            assert!(
                bounds.contains_rect(a.card),
                "card {i} escaped bounds: {:?}",
                a.card
            );
            assert!(a.card.contains_rect(a.close), "close button outside card {i}");
            assert!(a.well.size.w >= 24.0 && a.well.size.h >= 20.0);
            for (j, b) in grid.cards.iter().enumerate() {
                if i != j {
                    assert!(
                        a.card.intersection(b.card).is_none(),
                        "cards {i} and {j} overlapped"
                    );
                }
            }
        }

        let wide_well = &grid.cards[0].well;
        let tall_well = &grid.cards[1].well;
        assert!(wide_well.size.w / wide_well.size.h > 1.3);
        assert!(tall_well.size.w / tall_well.size.h < 0.8);
    }
}
