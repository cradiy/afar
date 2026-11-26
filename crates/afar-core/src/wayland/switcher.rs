use std::{cell::RefCell, sync::Mutex, time::Instant};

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
    output::WeakOutput,
    utils::{
        Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap,
    },
};

use super::{
    SceneElement, WaylandServer, WindowMapping,
    appearance::{AppearanceRenderer, Draw, Shape},
    overlay::{self, Overlay, OverlayGeometry, start_fade},
    transition::{Fade, interpolate_rect},
};

#[derive(Default)]
pub(super) struct Switcher {
    view: Option<View>,
    pressed: Option<WindowMapping>,
}

struct View {
    output: WeakOutput,
    windows: Vec<WindowMapping>,
    selected: usize,
    panel: Id,
    panel_edge: Id,
    shadow: Id,
    dim: Id,
    cards: [Id; 15],
    icons: RefCell<[Option<PreviewIcon>; 15]>,
    highlight: Id,
    open: bool,
    opacity: f32,
    fade: Option<(f32, Fade)>,
    selection_motion: Option<SelectionMotion>,
    revision: CommitCounter,
}

struct PreviewIcon {
    source: u64,
    buffer: MemoryRenderBuffer,
    size: i32,
}

impl View {
    fn display_rect(
        &self,
        panel: Rectangle<i32, Logical>,
        rect: Rectangle<f64, Logical>,
    ) -> Rectangle<f64, Logical> {
        let center = panel.loc.to_f64() + (panel.size.to_f64() / 2.).to_point();
        let progress = f64::from(self.opacity);
        let zoom = 0.94 + 0.06 * progress;
        Rectangle::new(
            center + (rect.loc - center).upscale(zoom) + Point::from((0., 14. * (1. - progress))),
            rect.size.upscale(zoom),
        )
    }
}

struct SelectionMotion {
    from: Rectangle<f64, Logical>,
    to: Rectangle<f64, Logical>,
    fade: Fade,
}

impl SelectionMotion {
    fn geometry(&self) -> Rectangle<f64, Logical> {
        interpolate_rect(self.to, self.from, self.fade.rendered)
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
        if view.fade.is_some() || view.selection_motion.is_some() {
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
        if let Some(selection) = &mut view.selection_motion
            && !selection.fade.sample(now, speed)
        {
            view.selection_motion = None;
        }
        view.fade.is_some() || view.selection_motion.is_some()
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
            view.selection_motion = None;
            view.revision.increment();
        } else {
            self.view = None;
        }
    }
}

struct Grid {
    panel: Rectangle<i32, Logical>,
    card: Size<i32, Logical>,
    gap: i32,
    columns: usize,
    first: usize,
    count: usize,
}

impl Grid {
    fn new(area: Rectangle<i32, Logical>, count: usize, selected: usize) -> Self {
        let gap = 16.min(area.size.w.min(area.size.h) / 8);
        let available = area.size - Size::from((gap * 2, gap * 2));
        let columns = (available.w / 216).clamp(1, 5) as usize;
        let rows = (available.h / 152).clamp(1, 3) as usize;
        let page = columns * rows;
        let first = selected / page * page;
        let count = (count - first).min(page);
        let columns = columns.min(count);
        let rows = count.div_ceil(columns);
        let card = Size::from((
            ((available.w - gap) / columns as i32 - gap).clamp(1, 248),
            ((available.h - gap) / rows as i32 - gap).clamp(1, 166),
        ));
        let size = Size::from((
            (card.w + gap) * columns as i32 + gap,
            (card.h + gap) * rows as i32 + gap,
        ));
        let origin = ((area.size - size) / 2).to_point() + area.loc;
        Self {
            panel: Rectangle::new(origin, size),
            card,
            gap,
            columns,
            first,
            count,
        }
    }

    fn cards(&self) -> impl Iterator<Item = (usize, Rectangle<i32, Logical>)> + '_ {
        (0..self.count).map(|slot| {
            let x = (slot % self.columns) as i32;
            let y = (slot / self.columns) as i32;
            let origin = self.panel.loc
                + Point::from((
                    self.gap + x * (self.card.w + self.gap),
                    self.gap + y * (self.card.h + self.gap),
                ));
            (self.first + slot, Rectangle::new(origin, self.card))
        })
    }

    fn selected_card(&self, selected: usize) -> Rectangle<f64, Logical> {
        self.cards()
            .find_map(|(index, card)| (index == selected).then_some(card.to_f64()))
            .unwrap()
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
        let area = self
            .state
            .outputs
            .get(output)
            .unwrap()
            .configuration
            .bounds()
            .to_i32_round();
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
            if animate && view.windows == windows && view.selected != selected {
                let previous = Grid::new(area, windows.len(), view.selected);
                let next = Grid::new(area, windows.len(), selected);
                view.selection_motion = (previous.first == next.first).then(|| SelectionMotion {
                    from: view.selection_motion.as_ref().map_or_else(
                        || previous.selected_card(view.selected),
                        SelectionMotion::geometry,
                    ),
                    to: next.selected_card(selected),
                    fade: start_fade(now),
                });
            } else if view.windows != windows || !animate {
                view.selection_motion = None;
            }
            if view.windows != windows {
                view.windows.clear();
                view.windows.extend_from_slice(windows);
            }
            if !view.open {
                view.open = true;
                view.fade = animate.then(|| (view.opacity, start_fade(now)));
                if !animate {
                    view.opacity = 1.;
                }
            }
            view.selected = selected;
            view.revision.increment();
        } else {
            self.state.switcher.view = Some(View {
                output: output.clone(),
                windows: windows.to_vec(),
                selected,
                panel: Id::new(),
                panel_edge: Id::new(),
                shadow: Id::new(),
                dim: Id::new(),
                cards: std::array::from_fn(|_| Id::new()),
                icons: RefCell::new(Default::default()),
                highlight: Id::new(),
                open: true,
                opacity: if animate { 0. } else { 1. },
                fade: animate.then(|| (0., start_fade(now))),
                selection_motion: None,
                revision: CommitCounter::default(),
            });
        }
        self.state.output_update = true;
    }

    pub fn hide_window_switcher(&mut self) -> bool {
        self.state.switcher.pressed = None;
        let animate = self.state.animate_placements();
        let Some(view) = &mut self.state.switcher.view else {
            return false;
        };
        if !view.open {
            return false;
        }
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
        self.state.output_update |= self.state.switcher.view.take().is_some();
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
        let grid = Grid::new(
            output.configuration.bounds().to_i32_round(),
            view.windows.len(),
            view.selected,
        );
        if !Shape::contains(
            view.display_rect(grid.panel, grid.panel.to_f64()),
            22,
            point,
        ) {
            return false;
        }
        if button == 0x110 {
            self.state.switcher.pressed = grid
                .cards()
                .find(|(_, card)| {
                    Shape::contains(view.display_rect(grid.panel, card.to_f64()), 15, point)
                })
                .map(|(index, _)| view.windows[index].clone());
        }
        true
    }

    pub fn take_window_switcher_press(&mut self) -> Option<WindowMapping> {
        self.state.switcher.pressed.take()
    }

    pub(super) fn switcher_elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        geometry: OverlayGeometry,
        programs: Option<&R::Programs>,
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
        let grid = Grid::new(area.to_i32_round(), view.windows.len(), view.selected);
        let overlay = Overlay::<R> {
            programs: programs.unwrap(),
            revision: view.revision,
        };
        let scale = geometry.scale;
        let shape = |rect, radius| geometry.shape(view.display_rect(grid.panel, rect), radius);
        let shade = |color| overlay::color(color, view.opacity);
        let mut elements = Vec::new();
        let highlight = view.selection_motion.as_ref().map_or_else(
            || grid.selected_card(view.selected),
            SelectionMotion::geometry,
        );
        let highlight_center = highlight.loc + (highlight.size / 2.).to_point();
        for (slot, (index, card)) in grid.cards().enumerate() {
            let card = card.to_f64();
            let center = card.loc + (card.size / 2.).to_point();
            let delta = highlight_center - center;
            let selected =
                (1. - (delta.x / card.size.w).hypot(delta.y / card.size.h)).clamp(0., 1.);
            let padding = (13. - 5. * selected).min((card.size.w.min(card.size.h) - 1.) / 2.);
            let content = shape(inset(card, padding), 10);
            let bounds = content.rect.to_i32_round::<i32>();
            let mapping = &view.windows[index];
            if let Some(window) = self
                .window(mapping.id())
                .filter(|window| window.matches_mapping(mapping))
                && let Some(geometry) = window.geometry().filter(|geometry| !geometry.is_empty())
                && !bounds.is_empty()
            {
                if let Some(icon) = window.icon()
                    && let Some(image) = icon
                        .images()
                        .iter()
                        .min_by_key(|image| image.size().abs_diff(48))
                    && card.size.w >= 96.
                    && card.size.h >= 64.
                {
                    let mut icons = view.icons.borrow_mut();
                    let buffer =
                        icons[slot].get_or_insert_with(|| PreviewIcon::new(icon.id(), image));
                    if buffer.source != icon.id() {
                        *buffer = PreviewIcon::new(icon.id(), image);
                    }
                    let position = inset(card, 12.);
                    let badge = Rectangle::new(
                        (position.loc.x, position.loc.y + position.size.h - 26.).into(),
                        (26., 26.).into(),
                    );
                    let area = shape(badge, 0).rect;
                    elements.push(SceneElement::Decoration(
                        MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            area.loc,
                            &buffer.buffer,
                            Some(view.opacity),
                            Some(Rectangle::from_size(
                                (f64::from(buffer.size), f64::from(buffer.size)).into(),
                            )),
                            Some(area.size.to_logical(scale).to_i32_round()),
                            Kind::Unspecified,
                        )?,
                    ));
                }
                let size = geometry.size.to_f64().to_physical(scale);
                let fit =
                    (f64::from(bounds.size.w) / size.w).min(f64::from(bounds.size.h) / size.h);
                let size = size.upscale(fit).to_i32_round();
                let corner = bounds.loc + ((bounds.size - size) / 2).to_point();
                let bounds = Rectangle::new(corner, size);
                let offset = Point::<f64, Logical>::from((
                    -f64::from(geometry.loc.x),
                    -f64::from(geometry.loc.y),
                ))
                .to_physical(scale);
                let mut tree = Vec::new();
                self.append_surface_tree_render_elements(
                    window.surface(),
                    renderer,
                    (offset, scale),
                    view.opacity,
                    &mut tree,
                    |states, element, _| {
                        let preview = states.data_map.get_or_insert_threadsafe(PreviewId::default);
                        let (id, revision) =
                            preview.sample(element.current_commit(), view.revision);
                        (id, revision, element)
                    },
                )?;
                elements.extend(tree.into_iter().filter_map(|(id, revision, element)| {
                    let scaled = RescaleRenderElement::from_element(&element, (0, 0).into(), fit);
                    let placed =
                        RelocateRenderElement::from_element(scaled, corner, Relocate::Relative);
                    let cropped = CropRenderElement::from_element(placed, scale, bounds)?;
                    let (area, src) = (cropped.geometry(scale), cropped.src());
                    let mut clip = content;
                    clip.rect = bounds.to_f64();
                    clip.radius = clip.radius.min(
                        (clip.rect.size.w / clip.scale.x).min(clip.rect.size.h / clip.scale.y) / 2.,
                    );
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
            }
        }
        let accent = [0.72, 0.61, 1., 0.95];
        elements.push(overlay.stroke(&view.highlight, shape(highlight, 15), 2., shade(accent)));
        elements.extend(grid.cards().zip(&view.cards).map(|((_, card), id)| {
            overlay.fill(id, shape(card.to_f64(), 15), shade(overlay::CARD))
        }));
        let panel = grid.panel.to_f64();
        elements.push(overlay.stroke(
            &view.panel_edge,
            shape(panel, 22),
            1.,
            shade(overlay::OUTLINE),
        ));
        elements.push(overlay.fill(&view.panel, shape(panel, 22), shade(overlay::PANEL)));
        let mut shadow = inset(panel, -5.);
        shadow.loc.y += 9.;
        elements.push(overlay.fill(
            &view.shadow,
            shape(shadow, 27),
            shade([0.01, 0.012, 0.025, 0.30]),
        ));
        elements.push(overlay.fill(
            &view.dim,
            geometry.shape(area, 0),
            shade([0.035, 0.033, 0.058, 0.31]),
        ));
        Ok(elements)
    }
}

fn inset(rect: Rectangle<f64, Logical>, margin: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(
        rect.loc + Point::from((margin, margin)),
        (rect.size.w - margin * 2., rect.size.h - margin * 2.).into(),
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

struct PreviewId {
    id: Id,
    revisions: Mutex<(CommitCounter, CommitCounter, CommitCounter)>,
}

impl Default for PreviewId {
    fn default() -> Self {
        Self {
            id: Id::new(),
            revisions: Mutex::new(Default::default()),
        }
    }
}

impl PreviewId {
    fn sample(&self, content: CommitCounter, layout: CommitCounter) -> (Id, CommitCounter) {
        let mut revisions = self.revisions.lock().unwrap();
        if (revisions.0, revisions.1) != (content, layout) {
            revisions.0 = content;
            revisions.1 = layout;
            revisions.2.increment();
        }
        (self.id.clone(), revisions.2)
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
