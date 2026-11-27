use smithay::{
    backend::renderer::{element::Id, utils::CommitCounter},
    output::WeakOutput,
    utils::{Logical, Point, Rectangle},
};
use std::time::Instant;

use super::{
    SceneElement, WaylandServer,
    appearance::{AppearanceRenderer, Shape},
    background::OverlayBlur,
    overlay::{self, Overlay, OverlayGeometry, start_fade},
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
        self.picker_visible_on(output) || self.edge_snap.visible_on(output)
    }

    pub(super) fn clear(&mut self) -> bool {
        let edge_cleared = self.edge_snap.clear();
        self.clear_picker() || edge_cleared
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
        let picker_dirty = self.fade.is_some() || self.preview_motion.is_some();
        if edge_dirty || picker_dirty {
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
                return edge_running;
            }
        }
        if let Some(motion) = &mut self.preview_motion
            && !motion.fade.sample(now, speed)
        {
            self.preview_motion = None;
        }
        self.fade.is_some() || self.preview_motion.is_some() || edge_running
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
        }
    }
}

impl WaylandServer {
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
        // Consume outside left/right click to dismiss cleanly without leaking into windows.
        button == 0x110 || button == 0x111
    }

    pub fn take_snap_picker_press(&mut self) -> Option<(Point<f64, Logical>, u32)> {
        self.state.snap_overlay.pressed.take()
    }

    pub(super) fn snap_picker_elements<R: AppearanceRenderer>(
        &self,
        output: Option<&WeakOutput>,
        geometry: OverlayGeometry,
        programs: Option<&R::Programs>,
        blur_programs: Option<&R::BlurPrograms>,
    ) -> Vec<SceneElement<R>> {
        let state = &self.state.snap_overlay;
        if !state.visible_on(output) || self.session_locked() {
            return Vec::new();
        }
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            blur: blur_programs,
            output: geometry.output,
            revision: state.revision,
        };
        let theme_accent = overlay::accent_from(self.state.appearance);
        let mut elements = Vec::new();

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

        elements
    }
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
