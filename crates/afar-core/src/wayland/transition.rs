use std::{
    any::Any,
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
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
    background::{BlurElement, FrameImage, texture_limit},
};

// Closing pictures are optional visual state. Retire oldest pictures under
// churn rather than retaining unbounded client imports after their windows die.
pub(super) mod snapshot;

const MAX_CLOSING: usize = 16;
const MAX_CLOSING_LAYERS: usize = 8;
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

#[derive(Debug, Default)]
pub(super) struct Opening {
    pub fade: Fade,
    restore: Option<RestoreStart>,
}

#[derive(Debug)]
struct RestoreStart {
    geometry: Rectangle<f64, Logical>,
    opacity: f32,
    parabolic: bool,
    track_dock: bool,
}

impl Opening {
    pub(super) fn from_geometry(geometry: Rectangle<f64, Logical>, opacity: f32) -> Self {
        Self {
            fade: Fade::default(),
            restore: Some(RestoreStart {
                geometry,
                opacity,
                parabolic: false,
                track_dock: false,
            }),
        }
    }

    pub(super) fn from_dock(geometry: Rectangle<f64, Logical>) -> Self {
        Self {
            fade: Fade::default(),
            restore: Some(RestoreStart {
                geometry,
                opacity: 0.,
                parabolic: true,
                track_dock: false,
            }),
        }
    }

    pub(super) fn tracks_dock(&self) -> bool {
        self.restore.as_ref().is_some_and(|r| r.track_dock)
    }

    pub(super) fn update_dock_origin(&mut self, geometry: Rectangle<f64, Logical>) {
        if let Some(restore) = &mut self.restore
            && restore.track_dock
        {
            restore.geometry = geometry;
        }
    }

    pub(super) fn geometry(&self, target: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
        if let Some(restore) = &self.restore {
            if restore.parabolic {
                return dock_interpolate_rect(restore.geometry, target, 1. - self.fade.rendered);
            }
            return interpolate_rect(target, restore.geometry, self.fade.rendered);
        }
        let inset = target.size.to_point().upscale(0.02 * self.fade.rendered);
        Rectangle::new(
            target.loc + inset,
            target.size.upscale(1. - 0.04 * self.fade.rendered),
        )
    }

    pub(super) fn accepts_input(&self) -> bool {
        self.restore.is_none() || self.opacity() > 0.
    }

    fn opacity(&self) -> f32 {
        if let Some(restore) = &self.restore
            && restore.parabolic
        {
            return dock_opacity(1. - self.fade.rendered);
        }
        let start = self.restore.as_ref().map_or(0., |restore| restore.opacity);
        1. - (1. - start) * self.fade.rendered as f32
    }
}

pub(super) fn dock_opacity(u: f64) -> f32 {
    let t = (u / 0.30).clamp(0., 1.) as f32;
    t * t * (3. - 2. * t)
}

pub(super) fn dock_interpolate_rect<K>(
    dock: Rectangle<f64, K>,
    window: Rectangle<f64, K>,
    u: f64,
) -> Rectangle<f64, K> {
    let u = u.clamp(0., 1.);
    if u <= 0. {
        return dock;
    }
    if u >= 1. {
        return window;
    }
    let u_x = u.powf(1.25);
    let u_y = u.powf(0.85);
    let u_size = u.powf(1.10);
    let dock_cx = dock.loc.x + dock.size.w * 0.5;
    let dock_cy = dock.loc.y + dock.size.h * 0.5;
    let win_cx = window.loc.x + window.size.w * 0.5;
    let win_cy = window.loc.y + window.size.h * 0.5;
    let cx = dock_cx + (win_cx - dock_cx) * u_x;
    let cy = dock_cy + (win_cy - dock_cy) * u_y;
    let w = dock.size.w + (window.size.w - dock.size.w) * u_size;
    let h = dock.size.h + (window.size.h - dock.size.h) * u_size;
    Rectangle::new((cx - w * 0.5, cy - h * 0.5).into(), (w, h).into())
}

pub(super) fn interpolate_rect<K>(
    from: Rectangle<f64, K>,
    to: Rectangle<f64, K>,
    amount: f64,
) -> Rectangle<f64, K> {
    Rectangle::new(
        from.loc + (to.loc - from.loc).upscale(amount),
        (from.size.to_point() + (to.size.to_point() - from.size.to_point()).upscale(amount))
            .to_size(),
    )
}

#[derive(Clone, Copy)]
struct PictureGeometry {
    bounds: Rectangle<f64, Logical>,
    window: Rectangle<f64, Logical>,
    opacity: f32,
}

#[derive(Default)]
pub(super) struct Visual {
    pub opening: Option<Opening>,
    frame: RefCell<Option<Box<dyn Any>>>,
    picture: Cell<Option<PictureGeometry>>,
    texels: Cell<u64>,
    fullscreen: Cell<bool>,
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
        self.opening.as_ref().map_or(1., Opening::opacity)
    }

    pub fn remember<R: AppearanceRenderer>(
        &self,
        image: Rc<WindowImage<R>>,
        window: Rectangle<f64, Logical>,
        fullscreen: bool,
    ) {
        self.fullscreen.set(fullscreen && !image.bounds.is_empty());
        self.picture.set((!image.bounds.is_empty()).then(|| {
            let mut bounds = image.bounds.to_f64().to_logical(image.scale);
            bounds.loc += image.origin.to_f64();
            PictureGeometry {
                bounds,
                window,
                opacity: image.opacity,
            }
        }));
        if let Some(previous) = self
            .image::<R>()
            .filter(|previous| previous.context == image.context)
        {
            let mut revision = previous.revision.get();
            // A child's blur-only commit can change the picture without a new
            // buffer or damage on the window's root surface.
            if !image.same_content(&previous) {
                revision.increment();
            }
            image.revision.set(revision);
            if image.opacity < 1. {
                *image.target.borrow_mut() = previous.target.borrow_mut().take();
                if image.has_blur() {
                    *image.background.borrow_mut() = previous.background.borrow_mut().take();
                    *image.effects.borrow_mut() =
                        std::mem::take(&mut *previous.effects.borrow_mut());
                }
            }
        }
        let capacity = texture_limit((image.bounds.size.w, image.bounds.size.h).into());
        self.texels.set(
            image
                .elements
                .iter()
                .map(|entry| entry.surface.texels())
                .sum::<u64>()
                + (2 + u64::from(image.has_blur())) * capacity.w as u64 * capacity.h as u64
                + image
                    .elements
                    .iter()
                    .filter_map(|entry| entry.blur.as_ref())
                    .map(BlurElement::scratch_texels)
                    .sum::<u64>(),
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
    pub output: Option<smithay::output::WeakOutput>,
    visual: Visual,
    pub fade: Fade,
    minimizing: Option<Minimizing>,
}

pub(super) struct ClosingLayer {
    pub layer: smithay::wayland::shell::wlr_layer::Layer,
    pub surface: ObjectId,
    pub output: Option<smithay::output::WeakOutput>,
    visual: Visual,
    pub fade: Fade,
    shift: Point<f64, Logical>,
}

struct Minimizing {
    surface: ObjectId,
    destination: Rectangle<f64, Logical>,
}

pub(super) struct WindowSurface<R: AppearanceRenderer> {
    pub surface: RoundedSurface<R>,
    pub blur: Option<BlurElement<R>>,
}

#[derive(Default)]
struct CachedBlur {
    data: UserDataMap,
    used: bool,
}

pub struct WindowImage<R: AppearanceRenderer> {
    elements: Vec<WindowSurface<R>>,
    pub(super) context: ErasedContextId,
    pub(super) origin: Point<i32, Logical>,
    pub(super) scale: Scale<f64>,
    closing_ids: OnceCell<Vec<Id>>,
    pub(super) opacity: f32,
    bounds: Rectangle<i32, Physical>,
    target: RefCell<Option<R::Snapshot>>,
    group: RefCell<Option<R::TextureId>>,
    background: RefCell<Option<FrameImage<R>>>,
    effects: RefCell<HashMap<Id, CachedBlur>>,
    effects_enabled: Cell<bool>,
    revision: Cell<CommitCounter>,
}

impl<R: AppearanceRenderer> WindowImage<R> {
    pub(super) fn new(
        elements: Vec<WindowSurface<R>>,
        context: ErasedContextId,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
        opacity: f32,
        viewport: Rectangle<i32, Physical>,
    ) -> Rc<Self> {
        let bounds = elements
            .iter()
            .map(|entry| entry.surface.geometry(scale))
            .chain(
                elements
                    .iter()
                    .filter_map(|entry| entry.blur.as_ref())
                    .map(|blur| blur.geometry(scale)),
            )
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
            background: RefCell::new(None),
            effects: RefCell::new(HashMap::new()),
            effects_enabled: Cell::new(true),
            revision: Cell::new(CommitCounter::default()),
        })
    }

    fn same_content(&self, previous: &Self) -> bool {
        self.bounds == previous.bounds
            && self.elements.len() == previous.elements.len()
            && self.elements.iter().zip(&previous.elements).all(|(a, b)| {
                let (left, right) = (&a.surface, &b.surface);
                left.id() == right.id()
                    && left.current_commit() == right.current_commit()
                    && left.geometry(self.scale) == right.geometry(previous.scale)
                    && left.src() == right.src()
                    && left.transform() == right.transform()
                    && left.alpha() == right.alpha()
                    && match (&a.blur, &b.blur) {
                        (None, None) => true,
                        (Some(a), Some(b)) => {
                            a.id() == b.id() && a.current_commit() == b.current_commit()
                        }
                        _ => false,
                    }
            })
    }

    fn has_blur(&self) -> bool {
        self.effects_enabled.get() && self.elements.iter().any(|entry| entry.blur.is_some())
    }

    fn set_effects_enabled(&self, enabled: bool) {
        if self.effects_enabled.replace(enabled) != enabled {
            self.background.borrow_mut().take();
            self.group.borrow_mut().take();
        }
    }

    fn capture_background(&self, frame: &mut R::Frame<'_, '_>) -> Result<(), R::Error> {
        let programs = &self
            .elements
            .iter()
            .filter_map(|entry| entry.blur.as_ref())
            .next()
            .expect("a framebuffer-effect window contains a blur")
            .programs;
        let background = R::capture_background(
            frame,
            self.background.borrow_mut().take(),
            self.bounds,
            programs,
        )?;
        *self.background.borrow_mut() = Some(background);
        self.group.borrow_mut().take();
        Ok(())
    }

    fn paint(&self, frame: &mut R::Frame<'_, '_>) -> Result<(), R::Error> {
        let full = Rectangle::from_size(self.bounds.size);
        frame.clear(
            smithay::backend::renderer::Color32F::new(0., 0., 0., 0.),
            &[full],
        )?;
        if self.has_blur() {
            // Compose effects against the lower scene before applying group
            // opacity. Children then sample their already-painted ancestors.
            let background = self.background.borrow();
            let background = background
                .as_ref()
                .expect("group background capture precedes painting");
            frame.render_texture_from_to(
                &background.texture,
                Rectangle::from_size(background.size.to_f64()),
                full,
                &[full],
                &[],
                background.transform,
                1.,
            )?;
        }
        let mut effects = self.effects.borrow_mut();
        for cache in effects.values_mut() {
            cache.used = false;
        }
        let result = (|| {
            for entry in self.elements.iter().rev() {
                if self.effects_enabled.get()
                    && let Some(blur) = &entry.blur
                {
                    let blur = blur.translated(self.bounds.loc);
                    let cache = effects.entry(blur.id().clone()).or_default();
                    cache.used = true;
                    let geometry = blur.geometry(self.scale);
                    blur.capture_framebuffer(frame, blur.src(), geometry, &cache.data)?;
                    blur.draw(
                        frame,
                        blur.src(),
                        geometry,
                        &[Rectangle::from_size(geometry.size)],
                        &[],
                        Some(&cache.data),
                    )?;
                }
                let surface = &entry.surface;
                let geometry = surface.geometry(self.scale);
                let Some(visible) = geometry.intersection(self.bounds) else {
                    continue;
                };
                let destination = Rectangle::new(geometry.loc - self.bounds.loc, geometry.size);
                let damage = [Rectangle::new(visible.loc - geometry.loc, visible.size)];
                surface.draw_translated(
                    frame,
                    surface.src(),
                    destination,
                    &damage,
                    self.bounds.loc,
                )?;
            }
            Ok(())
        })();
        effects.retain(|_, cache| cache.used);
        result
    }

    pub(super) fn prepare_group(&self, renderer: &mut R) -> Result<(), R::Error> {
        if !self.bounds.is_empty() && self.group.borrow().is_none() {
            let (target, texture) =
                renderer.window_snapshot(self.target.borrow_mut().take(), self)?;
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
    pub(super) fn is_fullscreen(&self) -> bool {
        self.minimizing.is_none() && self.visual.fullscreen.get()
    }

    pub(super) fn minimizing_surface(&self) -> Option<&ObjectId> {
        self.minimizing.as_ref().map(|m| &m.surface)
    }

    pub(super) fn update_destination(&mut self, destination: Rectangle<f64, Logical>) {
        if let Some(minimizing) = &mut self.minimizing
            && minimizing.destination != destination
        {
            minimizing.destination = destination;
            self.fade.revision.increment();
        }
    }

    fn restore_start(&self) -> Option<RestoreStart> {
        let picture = self.visual.picture.get()?;
        let destination = self.minimizing.as_ref()?.destination;
        let sampled = dock_interpolate_rect(destination, picture.bounds, self.fade.rendered);
        // Recover the live window geometry from the clipped output snapshot.
        let scale = Scale::from((
            sampled.size.w / picture.bounds.size.w,
            sampled.size.h / picture.bounds.size.h,
        ));
        Some(RestoreStart {
            geometry: Rectangle::new(
                sampled.loc + (picture.window.loc - picture.bounds.loc).upscale(scale),
                picture.window.size.upscale(scale),
            ),
            opacity: picture.opacity * dock_opacity(self.fade.rendered),
            parabolic: false,
            track_dock: false,
        })
    }

    pub(super) fn elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
        effects: bool,
    ) -> Vec<WindowElement<R>> {
        let Some(image) = self.visual.image::<R>().filter(|image| {
            image.context == renderer.context_id().erased()
                && image.origin == origin
                && image.scale == scale
        }) else {
            return Vec::new();
        };
        image.set_effects_enabled(effects && self.minimizing.is_none());
        let geometry = self.minimizing.as_ref().map(|minimizing| {
            let destination = minimizing.destination;
            let target = Rectangle::new(
                (destination.loc - origin.to_f64()).to_physical(scale),
                destination.size.to_physical(scale),
            );
            dock_interpolate_rect(target, image.bounds.to_f64(), self.fade.rendered).to_i32_round()
        });
        let alpha = if self.minimizing.is_some() {
            dock_opacity(self.fade.rendered)
        } else {
            self.fade.rendered as f32
        };
        let sample = ClosingSample {
            alpha,
            revision: self.fade.revision,
            geometry,
        };
        image
            .closing_ids
            .get_or_init(|| (0..image.elements.len()).map(|_| Id::new()).collect());
        // Only the group contributes pixels during the minimize animation.
        let start = if geometry.is_some() {
            image.elements.len().saturating_sub(1)
        } else {
            0
        };
        (start..image.elements.len())
            .map(|index| WindowElement {
                image: image.clone(),
                index,
                closing: Some(sample),
            })
            .collect()
    }
}

impl ClosingLayer {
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
        image.set_effects_enabled(false);
        let offset = self
            .shift
            .upscale(1. - self.fade.rendered)
            .to_physical(scale)
            .to_i32_round();
        let sample = ClosingSample {
            alpha: self.fade.rendered as f32,
            revision: self.fade.revision,
            geometry: Some(Rectangle::new(image.bounds.loc + offset, image.bounds.size)),
        };
        image
            .closing_ids
            .get_or_init(|| (0..image.elements.len()).map(|_| Id::new()).collect());
        let start = image.elements.len().saturating_sub(1);
        (start..image.elements.len())
            .map(|index| WindowElement {
                image: image.clone(),
                index,
                closing: Some(sample),
            })
            .collect()
    }
}

pub struct WindowElement<R: AppearanceRenderer> {
    image: Rc<WindowImage<R>>,
    index: usize,
    closing: Option<ClosingSample>,
}

#[derive(Clone, Copy)]
struct ClosingSample {
    alpha: f32,
    revision: CommitCounter,
    geometry: Option<Rectangle<i32, Physical>>,
}

impl<R: AppearanceRenderer> WindowElement<R> {
    pub(super) fn blur(&self) -> Option<BlurElement<R>> {
        if self.grouped() || !self.image.effects_enabled.get() {
            return None;
        }
        self.image.elements[self.index]
            .blur
            .as_ref()
            .map(|blur| blur.translated((0, 0).into()))
    }
    fn surface(&self) -> &RoundedSurface<R> {
        &self.image.elements[self.index].surface
    }
    fn grouped(&self) -> bool {
        (self.closing.is_some() || self.image.opacity < 1.) && !self.image.bounds.is_empty()
    }
    fn group_root(&self) -> bool {
        self.index + 1 == self.image.elements.len() && self.grouped()
    }
    fn opacity(&self) -> f32 {
        self.image.opacity * self.closing.map_or(1., |closing| closing.alpha)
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
        self.closing.map_or_else(
            || {
                if self.group_root() {
                    self.image.revision.get()
                } else {
                    self.surface().current_commit()
                }
            },
            |closing| closing.revision,
        )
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
            self.closing
                .and_then(|closing| closing.geometry)
                .unwrap_or(self.image.bounds)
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
            self.surface().alpha() * self.closing.map_or(1., |closing| closing.alpha)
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
        if self.opacity() < 1. || (self.group_root() && self.image.has_blur()) {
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
            .flat_map(|entry| {
                let surface = &entry.surface;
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
    fn is_framebuffer_effect(&self) -> bool {
        self.group_root() && self.image.has_blur()
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for WindowElement<R>
where
    R::TextureId: 'static,
{
    fn capture_framebuffer(
        &self,
        frame: &mut R::Frame<'_, '_>,
        _: Rectangle<f64, Buffer>,
        _: Rectangle<i32, Physical>,
        _: &UserDataMap,
    ) -> Result<(), R::Error> {
        self.image.capture_background(frame)
    }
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
        self.cancel_minimize_visual(surface);
        self.start_exit_visual(surface, None);
    }

    pub(super) fn minimize_window_visual(&mut self, surface: &ObjectId) {
        if self.animate_placements()
            && let Some(destination) = self.minimize_destination(surface)
        {
            self.start_exit_visual(
                surface,
                Some(Minimizing {
                    surface: surface.clone(),
                    destination,
                }),
            );
        }
    }

    pub(super) fn restore_window_visual(&mut self, surface: &ObjectId) {
        let previous = self.take_minimize_visual(surface);
        let window = &self.windows[surface];
        if !self.animate_placements()
            || window.location.is_none()
            || window.mode() == super::WindowMode::Fullscreen
            || !window.accepts_tab_collection()
        {
            return;
        }
        let restore = previous
            .as_ref()
            .and_then(Closing::restore_start)
            .or_else(|| {
                self.minimize_destination(surface)
                    .map(|geometry| RestoreStart {
                        geometry,
                        opacity: 0.,
                        parabolic: true,
                        track_dock: true,
                    })
            });
        if let Some(restore) = restore {
            self.windows.get_mut(surface).unwrap().visual.opening = Some(Opening {
                fade: Fade::default(),
                restore: Some(restore),
            });
        }
    }

    pub(super) fn cancel_minimize_visual(&mut self, surface: &ObjectId) {
        drop(self.take_minimize_visual(surface));
    }

    fn take_minimize_visual(&mut self, surface: &ObjectId) -> Option<Closing> {
        let index = self.closing.iter().position(|closing| {
            closing
                .minimizing
                .as_ref()
                .is_some_and(|minimizing| &minimizing.surface == surface)
        })?;
        Some(self.closing.remove(index))
    }

    fn start_exit_visual(&mut self, surface: &ObjectId, minimizing: Option<Minimizing>) {
        let animate = self.animate_placements();
        let below = self
            .scene_windows(None)
            .skip_while(|window| &window.id.surface != surface)
            .nth(1)
            .map(|window| window.id.clone());
        if minimizing.is_none() {
            for closing in &mut self.closing {
                if closing
                    .below
                    .as_ref()
                    .is_some_and(|id| &id.surface == surface)
                {
                    closing.below = below.clone();
                }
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
            output: window
                .output
                .as_ref()
                .map(smithay::output::Output::downgrade),
            visual,
            fade: Fade::default(),
            minimizing,
        });
        self.output_update = true;
    }

    pub(super) fn push_closing_layer(
        &mut self,
        layer: smithay::wayland::shell::wlr_layer::Layer,
        surface: ObjectId,
        output: Option<smithay::output::WeakOutput>,
        visual: Visual,
        shift: Point<f64, Logical>,
    ) {
        if visual.frame.borrow().is_none() || visual.texels.get() > MAX_TEXELS {
            return;
        }
        self.layers.closing.retain(|entry| entry.surface != surface);
        while self.layers.closing.len() >= MAX_CLOSING_LAYERS
            || self
                .layers
                .closing
                .iter()
                .map(|entry| entry.visual.texels.get())
                .sum::<u64>()
                + visual.texels.get()
                > MAX_TEXELS
        {
            self.layers.closing.remove(0);
        }
        self.layers.closing.push(ClosingLayer {
            layer,
            surface,
            output,
            visual,
            fade: Fade::default(),
            shift,
        });
        self.output_update = true;
    }

    pub(super) fn finish_visuals(&mut self) {
        self.bell.clear();
        self.closing.clear();
        self.layers.closing.clear();
        self.update_animated_windows(|window| window.visual.opening = None);
        for window in self.windows.values_mut() {
            window.visual = Visual::default();
        }
        for layer in &mut self.layers.surfaces {
            layer.opening = None;
            layer.visual = Visual::default();
        }
    }
}
