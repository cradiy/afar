use smithay::{
    backend::renderer::{
        element::{
            Element, Id, Kind, RenderElement,
            solid::SolidColorRenderElement,
            surface::WaylandSurfaceRenderElement,
            utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    output::WeakOutput,
    utils::{
        Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap,
    },
};

use super::{SceneElement, WaylandServer, WindowMapping, appearance::AppearanceRenderer};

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
    cards: [(Id, Id); 15],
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
        let gap = 12.min(area.size.w.min(area.size.h) / 8);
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
}

impl WaylandServer {
    pub fn show_window_switcher(
        &mut self,
        output: &WeakOutput,
        windows: &[WindowMapping],
        selected: usize,
    ) {
        if let Some(view) = self
            .state
            .switcher
            .view
            .as_mut()
            .filter(|view| view.output == *output)
        {
            if view.windows == windows && view.selected == selected {
                return;
            }
            if view.windows != windows {
                view.windows.clear();
                view.windows.extend_from_slice(windows);
            }
            view.selected = selected;
        } else {
            self.state.switcher.view = Some(View {
                output: output.clone(),
                windows: windows.to_vec(),
                selected,
                panel: Id::new(),
                cards: std::array::from_fn(|_| (Id::new(), Id::new())),
            });
        }
        self.state.output_update = true;
    }

    pub fn hide_window_switcher(&mut self) -> bool {
        self.state.switcher.pressed = None;
        let changed = self.state.switcher.view.take().is_some();
        self.state.output_update |= changed;
        changed
    }

    pub fn window_switcher_press(&mut self, button: u32) -> bool {
        if !self.input_active() || self.session_locked() || self.pointer_grabbed() {
            return false;
        }
        let Some(view) = &self.state.switcher.view else {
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
        if !grid.panel.to_f64().contains(point) {
            return false;
        }
        if button == 0x110 {
            self.state.switcher.pressed = grid
                .cards()
                .find(|(_, card)| card.to_f64().contains(point))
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
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R::TextureId: Clone + 'static,
    {
        let Some(view) = self
            .state
            .switcher
            .view
            .as_ref()
            .filter(|view| !self.session_locked() && output == Some(&view.output))
        else {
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
        let physical = |mut rect: Rectangle<i32, Logical>| {
            rect.loc -= origin;
            rect.to_f64().to_physical(scale).to_i32_round::<i32>()
        };
        let mut elements = Vec::new();
        for (slot, (index, card)) in grid.cards().enumerate() {
            let selected = index == view.selected;
            let card = physical(card);
            let padding = (4.0 * scale.x).round() as i32;
            let inset = padding.min((card.size.w.min(card.size.h) - 1) / 2);
            let content = Rectangle::new(
                card.loc + Point::from((inset, inset)),
                card.size - Size::from((2 * inset, 2 * inset)),
            );
            let mapping = &view.windows[index];
            if let Some(window) = self
                .window(mapping.id())
                .filter(|window| window.matches_mapping(mapping))
                && let Some(geometry) = window.geometry().filter(|geometry| !geometry.is_empty())
            {
                let size = geometry.size.to_f64().to_physical(scale);
                let fit =
                    (f64::from(content.size.w) / size.w).min(f64::from(content.size.h) / size.h);
                let size = size.upscale(fit).to_i32_round();
                let corner = content.loc + ((content.size - size) / 2).to_point();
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
                    offset,
                    scale,
                    &mut tree,
                    |states, element, _| {
                        let id = states
                            .data_map
                            .get_or_insert_threadsafe(|| PreviewId(Id::new()));
                        (id.0.clone(), element)
                    },
                )?;
                elements.extend(tree.into_iter().filter_map(|(id, element)| {
                    let scaled = RescaleRenderElement::from_element(element, (0, 0).into(), fit);
                    let placed =
                        RelocateRenderElement::from_element(scaled, corner, Relocate::Relative);
                    CropRenderElement::from_element(placed, scale, bounds)
                        .map(|image| SceneElement::Preview(PreviewElement { id, image }))
                }));
            }
            let (ordinary, selected_id) = &view.cards[slot];
            let (id, color) = if selected {
                (selected_id, [0.60, 0.49, 0.88, 1.0])
            } else {
                (ordinary, [0.17, 0.18, 0.22, 1.0])
            };
            elements.push(solid(id, card, color));
        }
        elements.push(solid(
            &view.panel,
            physical(grid.panel),
            [0.08, 0.09, 0.11, 1.0],
        ));
        Ok(elements)
    }
}

fn solid<R: AppearanceRenderer>(
    id: &Id,
    area: Rectangle<i32, Physical>,
    color: [f32; 4],
) -> SceneElement<R> {
    SolidColorRenderElement::new(
        id.clone(),
        area,
        CommitCounter::default(),
        color,
        Kind::Unspecified,
    )
    .into()
}

struct PreviewId(Id);

pub struct PreviewElement<R: AppearanceRenderer> {
    id: Id,
    image: CropRenderElement<
        RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<R>>>,
    >,
}

impl<R: AppearanceRenderer> Element for PreviewElement<R> {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.image.current_commit()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.image.geometry(scale)
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.image.src()
    }
    fn transform(&self) -> Transform {
        self.image.transform()
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.image.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.image.opaque_regions(scale)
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
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.image.draw(frame, src, dst, damage, opaque, cache)
    }
}
