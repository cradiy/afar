use std::{
    any::Any,
    cell::{Cell, OnceCell, RefCell},
    fmt,
    rc::Rc,
    time::Instant,
};

use smithay::{
    backend::renderer::{
        ErasedContextId, Frame,
        element::{Element, Id, Kind, RenderElement},
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{
        Buffer, Logical, Physical, Point, Rectangle, Scale, Transform, user_data::UserDataMap,
    },
};

use super::{
    ObjectId, State, WindowId,
    appearance::{AppearanceRenderer, RoundedSurface},
};

// Closing pictures are optional visual state. Retire oldest pictures under
// churn rather than retaining unbounded client imports after their windows die.
pub(super) mod snapshot;

const MAX_CLOSING: usize = 16;
const MAX_TEXELS: u64 = 32 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Fade {
    remaining: f64,
    velocity: f64,
    sampled: Option<Instant>,
    pub rendered: f64,
    pub revision: CommitCounter,
}

impl Default for Fade {
    fn default() -> Self {
        Self {
            remaining: 1.,
            velocity: 0.,
            sampled: None,
            rendered: 1.,
            revision: Default::default(),
        }
    }
}

impl Fade {
    pub fn integrate(&mut self, now: Instant, speed: f64) {
        if let Some(previous) = self.sampled.replace(now) {
            let dt = now.duration_since(previous).as_secs_f64();
            let omega = 32. * speed;
            let c = self.velocity + omega * self.remaining;
            let decay = (-omega * dt).exp();
            self.remaining = (self.remaining + c * dt) * decay;
            self.velocity = (self.velocity - omega * c * dt) * decay;
        }
    }

    pub fn sample(&mut self, now: Instant, speed: f64) -> bool {
        self.integrate(now, speed);
        self.rendered = self.remaining.clamp(0., 1.);
        self.revision.increment();
        self.remaining.abs() >= 0.001 || self.velocity.abs() >= 0.01
    }
}

#[derive(Default)]
pub(super) struct Visual {
    pub opening: Option<Fade>,
    frame: RefCell<Option<Box<dyn Any>>>,
    texels: Cell<u64>,
}

impl fmt::Debug for Visual {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Visual")
            .field("opening", &self.opening)
            .field("texels", &self.texels.get())
            .finish_non_exhaustive()
    }
}

impl Visual {
    pub fn opacity(&self) -> f32 {
        self.opening
            .as_ref()
            .map_or(1., |fade| (1. - fade.rendered) as f32)
    }
    pub fn scale(&self) -> f64 {
        self.opening
            .as_ref()
            .map_or(1., |fade| 1. - 0.04 * fade.rendered)
    }

    pub fn remember<R: AppearanceRenderer>(&self, image: Rc<WindowImage<R>>) {
        if image.opacity < 1.
            && let Some(previous) = self
                .image::<R>()
                .filter(|previous| previous.context == image.context)
        {
            *image.target.borrow_mut() = previous.target.borrow_mut().take();
        }
        self.texels.set(
            image
                .elements
                .iter()
                .map(RoundedSurface::texels)
                .sum::<u64>()
                + 2 * ((f64::from(image.bounds.size.w) / 0.96).ceil() as u64)
                    * ((f64::from(image.bounds.size.h) / 0.96).ceil() as u64),
        );
        *self.frame.borrow_mut() = Some(Box::new(image));
    }

    fn image<R: AppearanceRenderer>(&self) -> Option<Rc<WindowImage<R>>> {
        self.frame
            .borrow()
            .as_ref()?
            .downcast_ref::<Rc<WindowImage<R>>>()
            .cloned()
    }
}

pub(super) struct Closing {
    pub below: Option<WindowId>,
    visual: Visual,
    pub fade: Fade,
}

pub struct WindowImage<R: AppearanceRenderer> {
    pub(super) elements: Vec<RoundedSurface<R>>,
    pub(super) context: ErasedContextId,
    pub(super) origin: Point<i32, Logical>,
    pub(super) scale: Scale<f64>,
    closing_ids: OnceCell<Vec<Id>>,
    pub(super) opacity: f32,
    bounds: Rectangle<i32, Physical>,
    target: RefCell<Option<R::Snapshot>>,
    group: RefCell<Option<R::TextureId>>,
}

impl<R: AppearanceRenderer> WindowImage<R> {
    pub(super) fn new(
        elements: Vec<RoundedSurface<R>>,
        context: ErasedContextId,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
        opacity: f32,
        viewport: Rectangle<i32, Physical>,
    ) -> Rc<Self> {
        let bounds = elements
            .iter()
            .map(|element| element.geometry(scale))
            .reduce(|a, b| a.merge(b))
            .and_then(|bounds| bounds.intersection(viewport))
            .unwrap_or_default();
        Rc::new(Self {
            elements,
            context,
            origin,
            scale,
            closing_ids: OnceCell::new(),
            opacity,
            bounds,
            target: RefCell::new(None),
            group: RefCell::new(None),
        })
    }

    pub(super) fn prepare_group(&self, renderer: &mut R) -> Result<(), R::Error> {
        if !self.bounds.is_empty() && self.group.borrow().is_none() {
            let (target, texture) = renderer.window_snapshot(
                self.target.borrow_mut().take(),
                &self.elements,
                self.bounds,
                self.scale,
            )?;
            *self.target.borrow_mut() = Some(target);
            *self.group.borrow_mut() = Some(texture);
        }
        Ok(())
    }
    pub(super) fn live(self: &Rc<Self>) -> impl Iterator<Item = WindowElement<R>> + '_ {
        (0..self.elements.len()).map(|index| WindowElement {
            image: self.clone(),
            index,
            closing: None,
        })
    }
}

impl Closing {
    pub(super) fn elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Vec<WindowElement<R>> {
        let Some(image) = self.visual.image::<R>().filter(|image| {
            image.context == renderer.context_id().erased()
                && image.origin == origin
                && image.scale == scale
        }) else {
            return Vec::new();
        };
        image
            .closing_ids
            .get_or_init(|| (0..image.elements.len()).map(|_| Id::new()).collect());
        (0..image.elements.len())
            .map(|index| WindowElement {
                image: image.clone(),
                index,
                closing: Some((self.fade.rendered as f32, self.fade.revision)),
            })
            .collect()
    }
}

pub struct WindowElement<R: AppearanceRenderer> {
    image: Rc<WindowImage<R>>,
    index: usize,
    closing: Option<(f32, CommitCounter)>,
}

impl<R: AppearanceRenderer> WindowElement<R> {
    fn surface(&self) -> &RoundedSurface<R> {
        &self.image.elements[self.index]
    }
    fn grouped(&self) -> bool {
        (self.closing.is_some() || self.image.opacity < 1.) && !self.image.bounds.is_empty()
    }
    fn group_root(&self) -> bool {
        self.index + 1 == self.image.elements.len() && self.grouped()
    }
    fn opacity(&self) -> f32 {
        self.image.opacity * self.closing.map_or(1., |(alpha, _)| alpha)
    }
}

impl<R: AppearanceRenderer> Element for WindowElement<R> {
    fn id(&self) -> &Id {
        self.closing.map_or_else(
            || self.surface().id(),
            |_| &self.image.closing_ids.get().unwrap()[self.index],
        )
    }
    fn current_commit(&self) -> CommitCounter {
        self.closing
            .map_or_else(|| self.surface().current_commit(), |(_, revision)| revision)
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        if self.group_root() {
            Rectangle::from_size(
                (
                    self.image.bounds.size.w as f64,
                    self.image.bounds.size.h as f64,
                )
                    .into(),
            )
        } else {
            self.surface().src()
        }
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        if self.group_root() {
            self.image.bounds
        } else {
            self.surface().geometry(scale)
        }
    }
    fn transform(&self) -> Transform {
        if self.group_root() {
            Transform::Normal
        } else {
            self.surface().transform()
        }
    }
    fn alpha(&self) -> f32 {
        if self.group_root() {
            self.opacity()
        } else {
            self.surface().alpha() * self.closing.map_or(1., |(alpha, _)| alpha)
        }
    }
    fn kind(&self) -> Kind {
        self.surface().kind()
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if self.closing.is_none() && !self.grouped() {
            return self.surface().damage_since(scale, commit);
        }
        if commit == Some(self.current_commit()) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        }
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.opacity() < 1. {
            return OpaqueRegions::default();
        }
        if !self.grouped() {
            return self.surface().opaque_regions(scale);
        }
        if !self.group_root() {
            return OpaqueRegions::default();
        }
        self.image
            .elements
            .iter()
            .flat_map(|surface| {
                let origin = surface.geometry(scale).loc - self.image.bounds.loc;
                surface
                    .opaque_regions(scale)
                    .iter()
                    .filter_map(move |rect| {
                        let mut rect = *rect;
                        rect.loc += origin;
                        rect.intersection(Rectangle::from_size(self.image.bounds.size))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for WindowElement<R>
where
    R::TextureId: 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        if self.grouped() {
            // Every original element still reports visibility and callbacks;
            // their pixels have already been composited into the root picture.
            if self.group_root() {
                R::prepare_window(frame, &self.image)?;
                frame.render_texture_from_to(
                    self.image.group.borrow().as_ref().unwrap(),
                    src,
                    dst,
                    damage,
                    &[],
                    Transform::Normal,
                    self.opacity(),
                )?;
            }
            return Ok(());
        }
        self.surface().draw_with_opacity(
            frame,
            super::appearance::Draw {
                src,
                dst,
                damage,
                opaque,
                alpha: self.opacity(),
            },
            cache,
        )
    }
}

impl State {
    pub(super) fn close_window_visual(&mut self, surface: &ObjectId) {
        let animate = self.animate_placements();
        let below = self
            .stacking
            .iter()
            .position(|id| &id.surface == surface)
            .and_then(|index| {
                index
                    .checked_sub(1)
                    .map(|index| self.stacking[index].clone())
            });
        for closing in &mut self.closing {
            if closing
                .below
                .as_ref()
                .is_some_and(|id| &id.surface == surface)
            {
                closing.below = below.clone();
            }
        }
        let Some(window) = self.windows.get_mut(surface) else {
            return;
        };
        let visual = std::mem::take(&mut window.visual);
        if !animate
            || window.is_minimized()
            || visual.frame.borrow().is_none()
            || visual.texels.get() > MAX_TEXELS
        {
            return;
        }
        while self.closing.len() >= MAX_CLOSING
            || self
                .closing
                .iter()
                .map(|closing| closing.visual.texels.get())
                .sum::<u64>()
                + visual.texels.get()
                > MAX_TEXELS
        {
            self.closing.remove(0);
        }
        self.closing.push(Closing {
            below,
            visual,
            fade: Fade::default(),
        });
        self.output_update = true;
    }

    pub(super) fn finish_visuals(&mut self) {
        self.closing.clear();
        for window in self.windows.values_mut() {
            window.visual = Visual::default();
        }
    }
}
