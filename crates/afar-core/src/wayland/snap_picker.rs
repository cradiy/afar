use smithay::{
    backend::renderer::{element::Id, utils::CommitCounter},
    output::WeakOutput,
    utils::{Logical, Point, Rectangle},
};
use std::time::Instant;

use super::{
    SceneElement, WaylandServer,
    appearance::AppearanceRenderer,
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

pub(super) struct SnapOverlay {
    view: Option<SnapPickerView>,
    panel: Id,
    panel_blur: super::background::OverlayBlur,
    edge: Id,
    shadow: Id,
    preview: Id,
    preview_blur: super::background::OverlayBlur,
    preview_edge: Id,
    groups: Vec<Id>,
    cells: Vec<[Id; 2]>,
    revision: CommitCounter,
    pressed: Option<(Point<f64, Logical>, u32)>,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
    destination: Option<Rectangle<f64, Logical>>,
    preview_motion: Option<PreviewMotion>,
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
    pub(super) fn visible_on(&self, output: Option<&WeakOutput>) -> bool {
        self.opacity > 0.
            && self
                .view
                .as_ref()
                .is_some_and(|view| output == Some(&view.output))
    }

    pub(super) fn clear(&mut self) -> bool {
        self.pressed = None;
        self.open = false;
        self.opacity = 0.;
        self.fade = None;
        self.destination = None;
        self.preview_motion = None;
        self.view.take().is_some()
    }

    pub(super) fn settle(&mut self, output: Option<&WeakOutput>) {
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
            self.clear();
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
        if self.fade.is_some() || self.preview_motion.is_some() {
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
                self.clear();
                return false;
            }
        }
        if let Some(motion) = &mut self.preview_motion
            && !motion.fade.sample(now, speed)
        {
            self.preview_motion = None;
        }
        self.fade.is_some() || self.preview_motion.is_some()
    }
}

impl Default for SnapOverlay {
    fn default() -> Self {
        Self {
            view: None,
            panel: Id::new(),
            panel_blur: Default::default(),
            edge: Id::new(),
            shadow: Id::new(),
            preview: Id::new(),
            preview_blur: Default::default(),
            preview_edge: Id::new(),
            groups: Vec::new(),
            cells: Vec::new(),
            revision: CommitCounter::default(),
            pressed: None,
            open: false,
            opacity: 0.,
            fade: None,
            destination: None,
            preview_motion: None,
        }
    }
}

impl WaylandServer {
    pub fn set_snap_picker(&mut self, view: Option<SnapPickerView>) -> bool {
        let animate = self.state.animate_placements();
        let state = &mut self.state.snap_overlay;
        if (state.open && state.view == view) || (!state.open && view.is_none()) {
            return false;
        }
        let now = Instant::now();
        state.pressed = None;
        if let Some(view) = view {
            let same_head = state
                .view
                .as_ref()
                .is_some_and(|shown| shown.output == view.output);
            if !same_head {
                state.clear();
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
            state.clear();
        }
        state.revision.increment();
        self.state.output_update = true;
        true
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
        let inside = view.panel.to_f64().contains(location);
        self.state.snap_overlay.pressed = Some((location, button));
        inside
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
        let view = state.view.as_ref().unwrap();
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            blur: blur_programs,
            output: geometry.output,
            revision: state.revision,
        };
        let theme_accent = overlay::accent_from(self.state.appearance);
        let shade = |color| overlay::color(color, state.opacity);
        let mut elements = Vec::with_capacity(view.cells.len() + view.groups.len() + 8);
        for (index, (cell, [fill, outline])) in view.cells.iter().zip(&state.cells).enumerate() {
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
            let mut preview_stroke = theme_accent;
            preview_stroke[3] = 0.88;
            let preview_fill = [
                theme_accent[0] * 0.66,
                theme_accent[1] * 0.58,
                theme_accent[2] * 0.84,
                0.24,
            ];
            elements.push(overlay.stroke(
                &state.preview_edge,
                shape,
                2.,
                overlay::color(preview_stroke, alpha),
            ));
            elements.push(overlay.fill(&state.preview, shape, overlay::color(preview_fill, alpha)));
            if let Some(blur) = overlay.blur(&state.preview_blur, shape, alpha) {
                elements.push(blur);
            }
        }
        elements
    }
}
