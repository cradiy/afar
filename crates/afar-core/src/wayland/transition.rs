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
        element::{Element, Id, Kind, RenderElement, memory::MemoryRenderBufferRenderElement},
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
pub(in crate::wayland) mod dock;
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
    pub(super) fn with_state(remaining: f64, velocity: f64) -> Self {
        let clamped = remaining.clamp(0., 1.);
        Self {
            remaining: clamped,
            velocity,
            sampled: None,
            rendered: clamped,
            revision: Default::default(),
        }
    }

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
    kind: OpeningKind,
}

#[derive(Debug, Default)]
enum OpeningKind {
    #[default]
    PopIn,
    SpaceEnter,
    FromGeometry {
        geometry: Rectangle<f64, Logical>,
        opacity: f32,
    },
    Dock {
        dock: Rectangle<f64, Logical>,
        edge: dock::DockEdge,
        style: super::DockAnimation,
        track_dock: bool,
    },
}

impl Opening {
    pub(super) fn space_enter() -> Self {
        Self {
            fade: Fade::default(),
            kind: OpeningKind::SpaceEnter,
        }
    }

    pub(super) fn from_geometry(geometry: Rectangle<f64, Logical>, opacity: f32) -> Self {
        Self {
            fade: Fade::default(),
            kind: OpeningKind::FromGeometry { geometry, opacity },
        }
    }

    pub(super) fn from_dock(
        dock: Rectangle<f64, Logical>,
        edge: dock::DockEdge,
        style: super::DockAnimation,
    ) -> Self {
        Self {
            fade: Fade::default(),
            kind: OpeningKind::Dock {
                dock,
                edge,
                style,
                track_dock: true,
            },
        }
    }

    pub(super) fn dock_restore(
        dock: Rectangle<f64, Logical>,
        edge: dock::DockEdge,
        style: super::DockAnimation,
        progress: f64,
    ) -> Self {
        Self {
            fade: Fade::with_state(progress, 0.),
            kind: OpeningKind::Dock {
                dock,
                edge,
                style,
                track_dock: true,
            },
        }
    }

    pub(super) fn is_dock(&self) -> bool {
        matches!(self.kind, OpeningKind::Dock { .. })
    }

    pub(super) fn dock_target(
        &self,
    ) -> Option<(Rectangle<f64, Logical>, dock::DockEdge, super::DockAnimation)> {
        match self.kind {
            OpeningKind::Dock {
                dock, edge, style, ..
            } => Some((dock, edge, style)),
            _ => None,
        }
    }

    pub(super) fn set_dock_style(&mut self, next: super::DockAnimation) {
        if let OpeningKind::Dock { style, .. } = &mut self.kind
            && *style != next
        {
            *style = next;
            self.fade.revision.increment();
        }
    }

    pub(super) fn tracks_dock(&self) -> bool {
        matches!(
            self.kind,
            OpeningKind::Dock {
                track_dock: true,
                ..
            }
        )
    }

    pub(super) fn update_dock_origin(
        &mut self,
        next: Rectangle<f64, Logical>,
        next_edge: dock::DockEdge,
    ) {
        if let OpeningKind::Dock {
            dock,
            edge,
            track_dock: true,
            ..
        } = &mut self.kind
            && (*dock != next || *edge != next_edge)
        {
            *dock = next;
            *edge = next_edge;
            self.fade.revision.increment();
        }
    }

    pub(super) fn geometry(&self, target: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
        match self.kind {
            OpeningKind::Dock {
                dock, edge, style, ..
            } => dock::Spec::new(style, edge, target, dock, self.fade.rendered, 0.).bounds(),
            OpeningKind::FromGeometry { geometry, .. } => {
                interpolate_rect(target, geometry, self.fade.rendered)
            }
            OpeningKind::SpaceEnter => target,
            OpeningKind::PopIn => {
                let inset = target.size.to_point().upscale(0.02 * self.fade.rendered);
                Rectangle::new(
                    target.loc + inset,
                    target.size.upscale(1. - 0.04 * self.fade.rendered),
                )
            }
        }
    }

    pub(super) fn accepts_input(&self) -> bool {
        matches!(self.kind, OpeningKind::PopIn | OpeningKind::SpaceEnter) || self.opacity() > 0.
    }

    pub(super) fn opacity(&self) -> f32 {
        match self.kind {
            OpeningKind::Dock { .. } => dock_opacity(1. - self.fade.rendered),
            OpeningKind::FromGeometry { opacity, .. } => {
                1. - (1. - opacity) * self.fade.rendered as f32
            }
            OpeningKind::SpaceEnter => 1. - 0.75 * self.fade.rendered as f32,
            OpeningKind::PopIn => 1. - self.fade.rendered as f32,
        }
    }
}

pub(super) fn dock_opacity(u: f64) -> f32 {
    let t = (u / 0.28).clamp(0., 1.) as f32;
    t * t * (3. - 2. * t)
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

/// Critically-damped focus weight spring transitioning smoothly between 0.0 and 1.0.
#[derive(Debug)]
pub(super) struct FocusTransition {
    value: f64,
    target: f64,
    velocity: f64,
    sampled: Instant,
}

impl FocusTransition {
    pub(super) fn new(from: f64, target: f64, now: Instant) -> Self {
        Self {
            value: from.clamp(0., 1.),
            target: target.clamp(0., 1.),
            velocity: 0.,
            sampled: now,
        }
    }

    pub(super) fn retarget(&mut self, target: f64, now: Instant, speed: f64) {
        self.integrate(now, speed);
        self.target = target.clamp(0., 1.);
    }

    pub(super) fn integrate(&mut self, now: Instant, speed: f64) {
        if now <= self.sampled {
            return;
        }
        let dt = now.duration_since(self.sampled).as_secs_f64();
        self.sampled = now;
        let omega = 36. * speed;
        let delta = self.value - self.target;
        let c = self.velocity + omega * delta;
        let decay = (-omega * dt).exp();
        self.value = self.target + (delta + c * dt) * decay;
        self.velocity = (self.velocity - omega * c * dt) * decay;
    }

    pub(super) fn sample(&mut self, now: Instant, speed: f64) -> bool {
        self.integrate(now, speed);
        self.value = self.value.clamp(0., 1.);
        (self.value - self.target).abs() >= 0.002 || self.velocity.abs() >= 0.02
    }

    pub(super) fn value(&self) -> f32 {
        self.value.clamp(0., 1.) as f32
    }
}

/// Cache key validating reuse of a calm window's `Rc<WindowImage<R>>` across
/// frames when neither surface commits, metadata, placement, nor chrome state
/// changed.
#[derive(Clone, PartialEq)]
pub(super) struct WindowImageKey {
    pub context: ErasedContextId,
    pub surface_generation: u64,
    pub metadata_generation: u64,
    pub output_origin: Point<i32, Logical>,
    pub scale: Scale<f64>,
    pub viewport: Rectangle<i32, Physical>,
    pub render_origin: Point<f64, Logical>,
    pub resize: Scale<f64>,
    pub shape: Option<super::appearance::Shape>,
    pub opacity: f32,
    pub fullscreen: bool,
    pub has_programs: bool,
    pub titlebar_height: i32,
    pub titlebar_loc: Point<f64, Physical>,
    pub titlebar_width_logical: i32,
    pub titlebar_corner_radius: u32,
    pub titlebar_focus_step: u8,
    pub titlebar_maximized: bool,
    pub titlebar_hovered: Option<super::titlebar::TitlebarButtonKind>,
    pub titlebar_pressed: Option<super::titlebar::TitlebarButtonKind>,
    pub titlebar_style_revision: u64,
}

#[derive(Default)]
struct StoredVisual {
    frame: Option<Box<dyn Any>>,
    key: Option<WindowImageKey>,
}

#[derive(Default)]
pub(super) struct Visual {
    pub opening: Option<Opening>,
    pub focus: Option<FocusTransition>,
    stored: RefCell<StoredVisual>,
    revision: Cell<CommitCounter>,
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

    pub(super) fn has_frame(&self) -> bool {
        self.stored.borrow().frame.is_some()
    }

    pub(super) fn cached_image<R: AppearanceRenderer>(
        &self,
        key: &WindowImageKey,
    ) -> Option<Rc<WindowImage<R>>> {
        let stored = self.stored.borrow();
        if stored.key.as_ref() != Some(key) {
            return None;
        }
        stored
            .frame
            .as_ref()?
            .downcast_ref::<Rc<WindowImage<R>>>()
            .cloned()
    }

    pub fn invalidate_frame(&self) {
        let mut stored = self.stored.borrow_mut();
        stored.key = None;
        if stored.frame.take().is_some() {
            let mut revision = self.revision.get();
            revision.increment();
            self.revision.set(revision);
            self.texels.set(0);
        }
    }

    pub fn remember<R: AppearanceRenderer>(
        &self,
        image: Rc<WindowImage<R>>,
        rect: Rectangle<f64, Logical>,
        fullscreen: bool,
    ) {
        self.remember_with_key(image, rect, fullscreen, None);
    }

    pub fn remember_with_key<R: AppearanceRenderer>(
        &self,
        image: Rc<WindowImage<R>>,
        _: Rectangle<f64, Logical>,
        fullscreen: bool,
        key: Option<WindowImageKey>,
    ) {
        self.fullscreen.set(fullscreen && !image.bounds.is_empty());
        let mut revision = self.revision.get();
        if let Some(previous) = self
            .image::<R>()
            .filter(|previous| previous.context == image.context)
        {
            // A child's blur-only commit can change the picture without a new
            // buffer or damage on the window's root surface.
            if !image.same_content(&previous) {
                revision.increment();
            }
            if image.opacity < 1. {
                *image.target.borrow_mut() = previous.target.borrow_mut().take();
                if image.has_blur() {
                    *image.background.borrow_mut() = previous.background.borrow_mut().take();
                    *image.effects.borrow_mut() =
                        std::mem::take(&mut *previous.effects.borrow_mut());
                }
            }
        } else {
            revision.increment();
        }
        self.revision.set(revision);
        image.revision.set(revision);
        let capacity = texture_limit((image.bounds.size.w, image.bounds.size.h).into());
        self.texels.set(
            image
                .elements
                .iter()
                .map(|entry| entry.layer.texels())
                .sum::<u64>()
                + (2 + u64::from(image.has_blur())) * capacity.w as u64 * capacity.h as u64
                + image
                    .elements
                    .iter()
                    .filter_map(|entry| entry.blur.as_ref())
                    .map(BlurElement::scratch_texels)
                    .sum::<u64>(),
        );
        let mut stored = self.stored.borrow_mut();
        stored.key = key;
        if let Some(slot) = stored
            .frame
            .as_mut()
            .and_then(|boxed| boxed.downcast_mut::<Rc<WindowImage<R>>>())
        {
            *slot = image;
        } else {
            stored.frame = Some(Box::new(image));
        }
    }

    fn image<R: AppearanceRenderer>(&self) -> Option<Rc<WindowImage<R>>> {
        self.stored
            .borrow()
            .frame
            .as_ref()?
            .downcast_ref::<Rc<WindowImage<R>>>()
            .cloned()
    }
}

pub(super) struct Closing {
    pub below: Option<WindowId>,
    pub output: Option<smithay::output::WeakOutput>,
    pub block_out: super::BlockOutFrom,
    visual: Visual,
    pub fade: Fade,
    mode: ClosingMode,
}

enum ClosingMode {
    PopOut,
    Minimizing(Minimizing),
    SpaceSlide {
        space: super::SpaceId,
        shift: Point<f64, Logical>,
    },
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
    edge: dock::DockEdge,
    style: super::DockAnimation,
}

pub(super) enum WindowLayer<R: AppearanceRenderer> {
    Surface(RoundedSurface<R>),
    Decoration(MemoryRenderBufferRenderElement<R>),
}

impl<R: AppearanceRenderer> WindowLayer<R> {
    pub fn id(&self) -> &Id {
        match self {
            Self::Surface(surface) => surface.id(),
            Self::Decoration(decoration) => decoration.id(),
        }
    }
    pub fn current_commit(&self) -> CommitCounter {
        match self {
            Self::Surface(surface) => surface.current_commit(),
            Self::Decoration(decoration) => decoration.current_commit(),
        }
    }
    pub fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        match self {
            Self::Surface(surface) => surface.geometry(scale),
            Self::Decoration(decoration) => decoration.geometry(scale),
        }
    }
    pub fn src(&self) -> Rectangle<f64, Buffer> {
        match self {
            Self::Surface(surface) => surface.src(),
            Self::Decoration(decoration) => decoration.src(),
        }
    }
    pub fn transform(&self) -> Transform {
        match self {
            Self::Surface(surface) => surface.transform(),
            Self::Decoration(decoration) => decoration.transform(),
        }
    }
    pub fn alpha(&self) -> f32 {
        match self {
            Self::Surface(surface) => surface.alpha(),
            Self::Decoration(decoration) => decoration.alpha(),
        }
    }
    pub fn kind(&self) -> Kind {
        match self {
            Self::Surface(surface) => surface.kind(),
            Self::Decoration(decoration) => decoration.kind(),
        }
    }
    pub fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        match self {
            Self::Surface(surface) => surface.damage_since(scale, commit),
            Self::Decoration(decoration) => decoration.damage_since(scale, commit),
        }
    }
    pub fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        match self {
            Self::Surface(surface) => surface.opaque_regions(scale),
            Self::Decoration(_) => OpaqueRegions::default(),
        }
    }
    pub fn texels(&self) -> u64 {
        match self {
            Self::Surface(surface) => surface.texels(),
            Self::Decoration(decoration) => {
                let src = decoration.src();
                (src.size.w.max(1.0) as u64) * (src.size.h.max(1.0) as u64)
            }
        }
    }
    pub fn draw_translated(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        offset: Point<i32, Physical>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: 'static,
    {
        match self {
            Self::Surface(surface) => surface.draw_translated(frame, src, dst, damage, offset),
            Self::Decoration(decoration) => {
                RenderElement::<R>::draw(decoration, frame, src, dst, damage, &[], None)
            }
        }
    }
    pub fn draw_with_opacity(
        &self,
        frame: &mut R::Frame<'_, '_>,
        draw: super::appearance::Draw<'_>,
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: 'static,
    {
        match self {
            Self::Surface(surface) => surface.draw_with_opacity(frame, draw, cache),
            Self::Decoration(decoration) => {
                RenderElement::<R>::draw(decoration, frame, draw.src, draw.dst, draw.damage, draw.opaque, cache)
            }
        }
    }
}

pub(super) struct WindowSurface<R: AppearanceRenderer> {
    pub layer: WindowLayer<R>,
    pub blur: Option<BlurElement<R>>,
}

#[derive(Default)]
struct CachedBlur {
    data: UserDataMap,
    used: bool,
}

pub struct WindowImage<R: AppearanceRenderer> {
    elements: Vec<WindowSurface<R>>,
    programs: Option<R::Programs>,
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
        programs: Option<R::Programs>,
        context: ErasedContextId,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
        opacity: f32,
        viewport: Rectangle<i32, Physical>,
    ) -> Rc<Self> {
        let bounds = elements
            .iter()
            .map(|entry| entry.layer.geometry(scale))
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
            programs,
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
                let (left, right) = (&a.layer, &b.layer);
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
                let surface = &entry.layer;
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
            dock: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn live_dock(
        self: &Rc<Self>,
        dock: Rectangle<f64, Physical>,
        edge: dock::DockEdge,
        style: super::DockAnimation,
        progress: f64,
        alpha: f32,
        corner_radius: f64,
        revision: CommitCounter,
    ) -> impl Iterator<Item = WindowElement<R>> + '_ {
        self.set_effects_enabled(false);
        let sample = (!self.bounds.is_empty()).then(|| DockSample {
            spec: dock::Spec::new(
                style,
                edge,
                self.bounds.to_f64(),
                dock,
                progress,
                corner_radius,
            ),
            alpha,
            revision,
        });
        (0..self.elements.len()).map(move |index| WindowElement {
            image: self.clone(),
            index,
            closing: None,
            dock: sample,
        })
    }
}

impl Closing {
    pub(super) fn is_fullscreen(&self) -> bool {
        matches!(self.mode, ClosingMode::PopOut) && self.visual.fullscreen.get()
    }

    pub(super) fn minimizing_surface(&self) -> Option<&ObjectId> {
        match &self.mode {
            ClosingMode::Minimizing(minimizing) => Some(&minimizing.surface),
            _ => None,
        }
    }

    pub(super) fn space_slide_source(&self) -> Option<super::SpaceId> {
        match self.mode {
            ClosingMode::SpaceSlide { space, .. } => Some(space),
            _ => None,
        }
    }

    pub(super) fn set_dock_style(&mut self, style: super::DockAnimation) {
        if let ClosingMode::Minimizing(minimizing) = &mut self.mode
            && minimizing.style != style
        {
            minimizing.style = style;
            self.fade.revision.increment();
        }
    }

    pub(super) fn update_destination(
        &mut self,
        destination: Rectangle<f64, Logical>,
        edge: Option<dock::DockEdge>,
    ) {
        if let ClosingMode::Minimizing(minimizing) = &mut self.mode
            && (minimizing.destination != destination
                || edge.is_some_and(|next| next != minimizing.edge))
        {
            minimizing.destination = destination;
            if let Some(next_edge) = edge {
                minimizing.edge = next_edge;
            }
            self.fade.revision.increment();
        }
    }

    pub(super) fn elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
        effects: bool,
        corner_radius: u32,
    ) -> Vec<WindowElement<R>> {
        let Some(image) = self.visual.image::<R>().filter(|image| {
            image.context == renderer.context_id().erased()
                && image.origin == origin
                && image.scale == scale
        }) else {
            return Vec::new();
        };
        image.set_effects_enabled(effects && matches!(self.mode, ClosingMode::PopOut));
        let radius_phys = f64::from(corner_radius) * scale.x.min(scale.y);
        let dock_sample = match &self.mode {
            ClosingMode::Minimizing(minimizing) => {
                let destination = minimizing.destination;
                let dock = Rectangle::new(
                    (destination.loc - origin.to_f64()).to_physical(scale),
                    destination.size.to_physical(scale),
                );
                Some(DockSample {
                    spec: dock::Spec::new(
                        minimizing.style,
                        minimizing.edge,
                        image.bounds.to_f64(),
                        dock,
                        1. - self.fade.rendered,
                        radius_phys,
                    ),
                    alpha: dock_opacity(self.fade.rendered),
                    revision: self.fade.revision,
                })
            }
            _ => None,
        };
        let alpha = dock_sample.map_or(self.fade.rendered as f32, |d| d.alpha);
        let geometry = match &self.mode {
            ClosingMode::Minimizing(_) => dock_sample.map(|d| d.spec.bounds_i32()),
            ClosingMode::PopOut => {
                let progress = (1. - self.fade.rendered).clamp(0., 1.);
                (progress > 0. && !image.bounds.is_empty()).then(|| {
                    let bw = f64::from(image.bounds.size.w);
                    let bh = f64::from(image.bounds.size.h);
                    let w = (bw * (1. - 0.04 * progress)).round().max(1.) as i32;
                    let h = (bh * (1. - 0.04 * progress)).round().max(1.) as i32;
                    let dx = (bw * 0.02 * progress).round() as i32;
                    let dy = (bh * 0.02 * progress).round() as i32;
                    Rectangle::new(image.bounds.loc + Point::from((dx, dy)), (w, h).into())
                })
            }
            ClosingMode::SpaceSlide { shift, .. } => {
                let offset = shift
                    .upscale(1. - self.fade.rendered)
                    .to_physical(scale)
                    .to_i32_round();
                Some(Rectangle::new(image.bounds.loc + offset, image.bounds.size))
            }
        };
        let sample = ClosingSample {
            alpha,
            revision: self.fade.revision,
            geometry,
        };
        image
            .closing_ids
            .get_or_init(|| (0..image.elements.len()).map(|_| Id::new()).collect());
        // Only the composited group root contributes pixels while geometry is transformed.
        let start = if dock_sample.is_some() || geometry.is_some() {
            image.elements.len().saturating_sub(1)
        } else {
            0
        };
        (start..image.elements.len())
            .map(|index| WindowElement {
                image: image.clone(),
                index,
                closing: Some(sample),
                dock: dock_sample,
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
                dock: None,
            })
            .collect()
    }
}

pub struct WindowElement<R: AppearanceRenderer> {
    image: Rc<WindowImage<R>>,
    index: usize,
    closing: Option<ClosingSample>,
    dock: Option<DockSample>,
}

#[derive(Clone, Copy)]
struct ClosingSample {
    alpha: f32,
    revision: CommitCounter,
    geometry: Option<Rectangle<i32, Physical>>,
}

#[derive(Clone, Copy)]
struct DockSample {
    spec: dock::Spec<Physical>,
    alpha: f32,
    revision: CommitCounter,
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
    fn surface(&self) -> &WindowLayer<R> {
        &self.image.elements[self.index].layer
    }
    fn grouped(&self) -> bool {
        (self.closing.is_some() || self.dock.is_some() || self.image.opacity < 1.)
            && !self.image.bounds.is_empty()
    }
    fn group_root(&self) -> bool {
        self.index + 1 == self.image.elements.len() && self.grouped()
    }
    fn opacity(&self) -> f32 {
        let transition_alpha = self
            .closing
            .map(|c| c.alpha)
            .or_else(|| self.dock.map(|d| d.alpha))
            .unwrap_or(1.);
        self.image.opacity * transition_alpha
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
        if let Some(closing) = self.closing {
            return closing.revision;
        }
        if let Some(dock) = self.dock {
            return dock.revision;
        }
        if self.group_root() {
            self.image.revision.get()
        } else {
            self.surface().current_commit()
        }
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
                .or_else(|| self.dock.map(|dock| dock.spec.bounds_i32()))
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
            let transition_alpha = self
                .closing
                .map(|c| c.alpha)
                .or_else(|| self.dock.map(|d| d.alpha))
                .unwrap_or(1.);
            self.surface().alpha() * transition_alpha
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
        if self.closing.is_none() && self.dock.is_none() && !self.grouped() {
            return self.surface().damage_since(scale, commit);
        }
        if commit == Some(self.current_commit()) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        }
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.dock.is_some()
            || self.opacity() < 1.
            || (self.group_root() && self.image.has_blur())
        {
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
                let surface = &entry.layer;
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
                if let Some(dock) = self.dock {
                    return R::draw_dock_transition(
                        frame,
                        self.image.programs.as_ref(),
                        self.image.group.borrow().as_ref().unwrap(),
                        (self.image.bounds.size.w, self.image.bounds.size.h).into(),
                        dock.spec,
                        super::appearance::Draw {
                            src,
                            dst,
                            damage,
                            opaque: &[],
                            alpha: self.opacity(),
                        },
                    );
                }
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

    fn underlying_storage(
        &self,
        renderer: &mut R,
    ) -> Option<smithay::backend::renderer::element::UnderlyingStorage<'_>> {
        if !self.grouped()
            && self.closing.is_none()
            && self.dock.is_none()
            && self.opacity() == 1.0
            && let WindowLayer::Surface(surface) = self.surface()
        {
            return surface.underlying_storage(renderer);
        }
        None
    }
}

impl State {
    pub(super) fn close_window_visual(&mut self, surface: &ObjectId) {
        self.cancel_minimize_visual(surface);
        self.start_exit_visual(surface, ClosingMode::PopOut);
    }

    pub(super) fn minimize_window_visual(&mut self, surface: &ObjectId) {
        if self.animate_placements()
            && let Some(destination) = self.minimize_destination(surface)
        {
            let edge = self
                .windows
                .get(surface)
                .map_or(dock::DockEdge::Bottom, |w| self.dock_edge(w, destination));
            let style = self.animations.dock();
            self.start_exit_visual(
                surface,
                ClosingMode::Minimizing(Minimizing {
                    surface: surface.clone(),
                    destination,
                    edge,
                    style,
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
        let style = self.animations.dock();
        let opening = if let Some(closing) = previous
            && let ClosingMode::Minimizing(minimizing) = closing.mode
        {
            let progress = (1. - closing.fade.rendered).clamp(0., 1.);
            Some(Opening::dock_restore(
                minimizing.destination,
                minimizing.edge,
                style,
                progress,
            ))
        } else {
            self.minimize_destination(surface).map(|dock| {
                let edge = self.dock_edge(window, dock);
                Opening::dock_restore(dock, edge, style, 1.)
            })
        };
        if let Some(opening) = opening {
            self.windows.get_mut(surface).unwrap().visual.opening = Some(opening);
        }
    }

    pub(super) fn cancel_minimize_visual(&mut self, surface: &ObjectId) {
        drop(self.take_minimize_visual(surface));
    }

    fn take_minimize_visual(&mut self, surface: &ObjectId) -> Option<Closing> {
        let index = self.closing.iter().position(|closing| {
            closing
                .minimizing_surface()
                .is_some_and(|minimizing| minimizing == surface)
        })?;
        Some(self.closing.remove(index))
    }

    pub(super) fn start_space_slide_visual(
        &mut self,
        surface: &ObjectId,
        space: super::SpaceId,
        shift: Point<f64, Logical>,
    ) {
        self.push_window_exit_visual(surface, None, ClosingMode::SpaceSlide { space, shift });
    }

    fn start_exit_visual(&mut self, surface: &ObjectId, mode: ClosingMode) {
        let below = self
            .scene_windows(None)
            .skip_while(|window| &window.id.surface != surface)
            .nth(1)
            .map(|window| window.id.clone());
        if matches!(mode, ClosingMode::PopOut) {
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
        self.push_window_exit_visual(surface, below, mode);
    }

    fn push_window_exit_visual(
        &mut self,
        surface: &ObjectId,
        below: Option<WindowId>,
        mode: ClosingMode,
    ) {
        let animate = self.animate_placements();
        let Some(block_out) = self
            .windows
            .get(surface)
            .map(|window| self.window_block_out(window))
        else {
            return;
        };
        let Some(window) = self.windows.get_mut(surface) else {
            return;
        };
        let is_agent = self.spaces.is_agent(window.space);
        let visual = std::mem::take(&mut window.visual);
        if !animate
            || is_agent
            || window.is_minimized()
            || !visual.has_frame()
            || visual.texels.get() > MAX_TEXELS
        {
            return;
        }
        let output = window
            .output
            .as_ref()
            .map(smithay::output::Output::downgrade);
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
            output,
            block_out,
            visual,
            fade: Fade::default(),
            mode,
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
        if !visual.has_frame() || visual.texels.get() > MAX_TEXELS {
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
