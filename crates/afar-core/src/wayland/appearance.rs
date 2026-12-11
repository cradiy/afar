use std::cell::RefCell;

use smithay::{
    backend::renderer::{
        ImportAll, ImportMem, Renderer,
        element::{
            Element, Id, Kind, RenderElement, UnderlyingStorage,
            surface::WaylandSurfaceRenderElement,
        },
        utils::{CommitCounter, DamageBag, DamageSet, DamageSnapshot, OpaqueRegions},
    },
    utils::{
        Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Transform,
        user_data::UserDataMap,
    },
    wayland::compositor::SurfaceData,
};

use super::{WaylandServer, Window, WindowMode};

pub(super) mod gles;
mod pixman;

/// Compositor-owned window appearance. Colors are premultiplied RGBA.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Appearance {
    pub corner_radius: u32,
    pub focus_width: u32,
    pub focus_color: [f32; 4],
    pub inactive_focus_color: [f32; 4],
    pub inactive_dim: f32,
}

/// Per-window opacity rule matched against `app_id` and/or `title` glob patterns.
#[derive(Debug, Clone, PartialEq)]
pub struct OpacityRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub opacity: f32,
}

impl OpacityRule {
    pub(super) fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        if let Some(pattern) = self.app_id.as_deref()
            && !app_id.is_some_and(|value| super::glob_match(pattern, value))
        {
            return false;
        }
        if let Some(pattern) = self.title.as_deref()
            && !title.is_some_and(|value| super::glob_match(pattern, value))
        {
            return false;
        }
        true
    }
}

/// Per-window focus-ring color override matched against `app_id` and/or `title`
/// glob patterns. Color is premultiplied RGBA.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusColorRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub color: [f32; 4],
}

impl FocusColorRule {
    pub(super) fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        if let Some(pattern) = self.app_id.as_deref()
            && !app_id.is_some_and(|value| super::glob_match(pattern, value))
        {
            return false;
        }
        if let Some(pattern) = self.title.as_deref()
            && !title.is_some_and(|value| super::glob_match(pattern, value))
        {
            return false;
        }
        true
    }
}

/// Compositor-owned drop shadow styling. Colors are premultiplied RGBA.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowStyle {
    pub enabled: bool,
    pub radius: u32,
    pub unfocused_radius: u32,
    pub spread: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub color: [f32; 4],
    pub unfocused_color: [f32; 4],
    pub floating_only: bool,
}

impl Default for ShadowStyle {
    fn default() -> Self {
        Self {
            enabled: false,
            radius: 24,
            unfocused_radius: 14,
            spread: 0,
            offset_x: 0,
            offset_y: 8,
            color: [0., 0., 0., 102. / 255.],
            unfocused_color: [0., 0., 0., 56. / 255.],
            floating_only: true,
        }
    }
}

impl WaylandServer {
    pub fn set_appearance(&mut self, appearance: Appearance) -> bool {
        if self.state.appearance == appearance {
            return false;
        }
        self.state.appearance = appearance;
        self.state.output_update = true;
        self.state
            .refresh_pointer(smithay::backend::input::InputTime::now());
        true
    }

    pub fn set_shadow(&mut self, shadow: ShadowStyle) -> bool {
        if self.state.shadow == shadow {
            return false;
        }
        self.state.shadow = shadow;
        self.state.output_update = true;
        true
    }

    pub fn set_opacity_rules(&mut self, rules: Vec<OpacityRule>) {
        if self.state.opacity_rules == rules {
            return;
        }
        self.state.opacity_rules = rules;
        self.state.output_update = true;
    }

    pub fn set_focus_color_rules(&mut self, rules: Vec<FocusColorRule>) {
        if self.state.focus_color_rules == rules {
            return;
        }
        self.state.focus_color_rules = rules;
        self.state.output_update = true;
    }
}

impl super::State {
    pub(super) fn window_rule_opacity(&self, id: &super::WindowId) -> f32 {
        if self.opacity_rules.is_empty() {
            return 1.0;
        }
        let Some(window) = self.windows.get(&id.surface) else {
            return 1.0;
        };
        let app_id = window.app_id();
        let title = window.title();
        let mut resolved = 1.0_f32;
        for rule in &self.opacity_rules {
            if rule.matches(app_id.as_deref(), title.as_deref()) {
                resolved = rule.opacity.clamp(0.05, 1.0);
            }
        }
        resolved
    }

    pub(super) fn window_rule_focus_color(&self, id: &super::WindowId) -> Option<[f32; 4]> {
        if self.focus_color_rules.is_empty() {
            return None;
        }
        let window = self.windows.get(&id.surface)?;
        let app_id = window.app_id();
        let title = window.title();
        let mut resolved = None;
        for rule in &self.focus_color_rules {
            if rule.matches(app_id.as_deref(), title.as_deref()) {
                resolved = Some(rule.color);
            }
        }
        resolved
    }
}

impl Window {
    pub(super) fn appearance_rect(&self) -> Option<Rectangle<f64, Logical>> {
        (self.mode() == WindowMode::Normal
            && !self
                .x11()
                .is_some_and(|surface| surface.is_override_redirect()))
        .then(|| Rectangle::new(self.visual_location(), self.displayed_size().unwrap()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    pub rect: Rectangle<f64, Physical>,
    pub scale: Scale<f64>,
    pub radius: f64,
}

impl Shape {
    pub(super) fn new(
        rect: Rectangle<f64, Logical>,
        radius: u32,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Self {
        let radius = f64::from(radius)
            .min(rect.size.w / 2.)
            .min(rect.size.h / 2.);
        Self {
            rect: Rectangle::new(
                (rect.loc - origin.to_f64()).to_physical(scale),
                rect.size.to_physical(scale),
            ),
            scale,
            radius,
        }
    }

    pub(super) fn contains(
        rect: Rectangle<f64, Logical>,
        radius: u32,
        point: Point<f64, Logical>,
    ) -> bool {
        if !rect.contains(point) {
            return false;
        }
        let radius = f64::from(radius)
            .min(rect.size.w / 2.)
            .min(rect.size.h / 2.);
        let x = (point.x - rect.loc.x).clamp(radius, rect.size.w - radius);
        let y = (point.y - rect.loc.y).clamp(radius, rect.size.h - radius);
        let delta = point - rect.loc - Point::<f64, Logical>::from((x, y));
        delta.x * delta.x + delta.y * delta.y <= radius * radius
    }

    pub(super) fn coverage(self, point: Point<f64, Physical>) -> f64 {
        let p = point - self.rect.loc;
        let qx = ((p.x - self.rect.size.w / 2.) / self.scale.x).abs()
            - self.rect.size.w / self.scale.x / 2.
            + self.radius;
        let qy = ((p.y - self.rect.size.h / 2.) / self.scale.y).abs()
            - self.rect.size.h / self.scale.y / 2.
            + self.radius;
        let distance = qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - self.radius;
        (0.5 - distance * self.scale.x.min(self.scale.y)).clamp(0., 1.)
    }

    fn relative(mut self, origin: Point<i32, Physical>) -> Self {
        self.rect.loc -= origin.to_f64();
        self
    }
}

pub struct Draw<'a> {
    pub src: Rectangle<f64, BufferCoord>,
    pub dst: Rectangle<i32, Physical>,
    pub damage: &'a [Rectangle<i32, Physical>],
    pub opaque: &'a [Rectangle<i32, Physical>],
    pub alpha: f32,
}

/// Rendering operations needed by the two renderers used by Afar.
pub trait AppearanceRenderer: Renderer + ImportAll + ImportMem + Sized + 'static {
    type BlurPrograms: Clone + std::fmt::Debug;
    fn blur_programs(&mut self) -> Result<Option<Self::BlurPrograms>, Self::Error>;
    fn capture_blur(
        frame: &mut Self::Frame<'_, '_>,
        blur: &super::background::BlurElement<Self>,
        cache: &UserDataMap,
    ) -> Result<(), Self::Error>;
    fn draw_blur(
        frame: &mut Self::Frame<'_, '_>,
        blur: &super::background::BlurElement<Self>,
        damage: &[Rectangle<i32, Physical>],
        cache: &UserDataMap,
    ) -> Result<(), Self::Error>;
    fn capture_background(
        frame: &mut Self::Frame<'_, '_>,
        previous: Option<super::background::FrameImage<Self>>,
        bounds: Rectangle<i32, Physical>,
        programs: &Self::BlurPrograms,
    ) -> Result<super::background::FrameImage<Self>, Self::Error>;
    type Programs: Clone + std::fmt::Debug;
    type Snapshot: 'static;
    fn window_snapshot(
        &mut self,
        previous: Option<Self::Snapshot>,
        image: &super::transition::WindowImage<Self>,
    ) -> Result<(Self::Snapshot, Self::TextureId), Self::Error>;
    fn prepare_window(
        frame: &mut Self::Frame<'_, '_>,
        image: &super::transition::WindowImage<Self>,
    ) -> Result<(), Self::Error>;
    fn appearance_programs(&mut self) -> Result<Self::Programs, Self::Error>;
    fn draw_surface(
        frame: &mut Self::Frame<'_, '_>,
        programs: Option<&Self::Programs>,
        surface: &WaylandSurfaceRenderElement<Self>,
        shape: Option<Shape>,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error>;
    fn draw_ring(
        frame: &mut Self::Frame<'_, '_>,
        programs: &Self::Programs,
        ring: &Ring,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error>;
    fn draw_shadow(
        frame: &mut Self::Frame<'_, '_>,
        programs: &Self::Programs,
        shadow: &Shadow,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error>;
    fn draw_shape(
        frame: &mut Self::Frame<'_, '_>,
        programs: &Self::Programs,
        shape: Shape,
        color: [f32; 4],
        draw: Draw<'_>,
    ) -> Result<(), Self::Error>;
    fn draw_dock_transition(
        frame: &mut Self::Frame<'_, '_>,
        programs: Option<&Self::Programs>,
        texture: &Self::TextureId,
        source_size: smithay::utils::Size<i32, BufferCoord>,
        spec: super::transition::dock::Spec<Physical>,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error>;
}

struct SurfaceAppearance {
    ring_id: Id,
    shadow_id: Id,
    dim_id: Id,
    original: Option<CommitCounter>,
    shape: Option<Shape>,
    resize: Option<Scale<f64>>,
    initialized: bool,
    opacity: f32,
    ring_style: Option<(Shape, Appearance)>,
    ring_commit: CommitCounter,
    shadow_style: Option<(Shape, ShadowSpec)>,
    shadow_commit: CommitCounter,
    dim_style: Option<(Shape, f32)>,
    dim_commit: CommitCounter,
    damage: DamageBag<i32, Physical>,
}

impl Default for SurfaceAppearance {
    fn default() -> Self {
        Self {
            ring_id: Id::new(),
            shadow_id: Id::new(),
            dim_id: Id::new(),
            original: None,
            shape: None,
            resize: None,
            initialized: false,
            opacity: 1.,
            ring_style: None,
            ring_commit: Default::default(),
            shadow_style: None,
            shadow_commit: Default::default(),
            dim_style: None,
            dim_commit: Default::default(),
            damage: DamageBag::default(),
        }
    }
}

pub(super) fn dim_state(states: &SurfaceData, shape: Shape, alpha: f32) -> (Id, CommitCounter) {
    states
        .data_map
        .insert_if_missing(|| RefCell::new(SurfaceAppearance::default()));
    let mut cache = states
        .data_map
        .get::<RefCell<SurfaceAppearance>>()
        .unwrap()
        .borrow_mut();
    if cache.dim_style != Some((shape, alpha)) {
        cache.dim_style = Some((shape, alpha));
        cache.dim_commit.increment();
    }
    (cache.dim_id.clone(), cache.dim_commit)
}

#[derive(Debug)]
pub struct RoundedSurface<R: AppearanceRenderer> {
    surface: WaylandSurfaceRenderElement<R>,
    programs: Option<R::Programs>,
    shape: Option<Shape>,
    damage: DamageSnapshot<i32, Physical>,
    resize: Scale<f64>,
    location: Point<f64, Physical>,
    opacity: f32,
}

fn resized_geometry<R: AppearanceRenderer>(
    surface: &WaylandSurfaceRenderElement<R>,
    location: Point<f64, Physical>,
    scale: Scale<f64>,
    resize: Scale<f64>,
) -> Rectangle<i32, Physical> {
    let size = surface
        .view()
        .dst
        .to_f64()
        .to_physical((scale.x * resize.x, scale.y * resize.y));
    let origin = location.to_i32_round();
    Rectangle::new(
        origin,
        ((location + size.to_point()).to_i32_round() - origin).to_size(),
    )
}

pub(super) struct SurfaceStyle {
    pub shape: Option<Shape>,
    pub resize: Scale<f64>,
    pub location: Point<f64, Physical>,
    pub opacity: f32,
}

impl<R: AppearanceRenderer> RoundedSurface<R> {
    pub(super) fn new(
        surface: WaylandSurfaceRenderElement<R>,
        programs: Option<R::Programs>,
        states: &SurfaceData,
        scale: Scale<f64>,
        style: SurfaceStyle,
    ) -> Self {
        let SurfaceStyle {
            shape,
            resize,
            location,
            opacity,
        } = style;
        states
            .data_map
            .insert_if_missing(|| RefCell::new(SurfaceAppearance::default()));
        let mut cache = states
            .data_map
            .get::<RefCell<SurfaceAppearance>>()
            .unwrap()
            .borrow_mut();
        let geometry = resized_geometry(&surface, location, scale, resize);
        let relative = shape.map(|shape| shape.relative(geometry.loc));
        let original = surface.current_commit();
        if !cache.initialized
            || cache.shape != relative
            || cache.resize != Some(resize)
            || cache.opacity != opacity
        {
            cache.damage.add([Rectangle::from_size(geometry.size)]);
        } else if cache.original != Some(original) {
            let damage = surface.damage_since(scale, cache.original);
            cache.damage.add(
                damage
                    .iter()
                    .map(|rect| rect.to_f64().upscale(resize).to_i32_up()),
            );
        }
        cache.original = Some(original);
        cache.shape = relative;
        cache.resize = Some(resize);
        cache.initialized = true;
        cache.opacity = opacity;
        Self {
            surface,
            programs,
            shape,
            damage: cache.damage.snapshot(),
            resize,
            location,
            opacity,
        }
    }
}

fn inward_opaque_region(rect: Rectangle<f64, Physical>) -> Option<Rectangle<i32, Physical>> {
    let origin = rect.loc.to_i32_ceil::<i32>();
    let end = (rect.loc + rect.size).to_i32_floor::<i32>();
    // A nonempty fractional rectangle can contain no complete physical pixels.
    // Do not construct Smithay's integer rectangle until both extents are positive.
    if end.x <= origin.x || end.y <= origin.y {
        return None;
    }
    Some(Rectangle::new(origin, (end - origin).to_size()))
}

impl<R: AppearanceRenderer> Element for RoundedSurface<R> {
    fn id(&self) -> &Id {
        self.surface.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.damage.current_commit()
    }
    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.surface.src()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        resized_geometry(&self.surface, self.location, scale, self.resize)
    }
    fn transform(&self) -> Transform {
        self.surface.transform()
    }
    fn alpha(&self) -> f32 {
        self.surface.alpha() * self.opacity
    }
    fn kind(&self) -> Kind {
        self.surface.kind()
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.damage.damage_since(commit).unwrap_or_else(|| {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        })
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.opacity < 1. {
            return OpaqueRegions::default();
        }
        let Some(shape) = self.shape else {
            return self
                .surface
                .opaque_regions(scale)
                .iter()
                .filter_map(|region| inward_opaque_region(region.to_f64().upscale(self.resize)))
                .collect();
        };
        let shape = shape.relative(self.geometry(scale).loc);
        let r = (shape.radius * shape.scale.x).ceil() as i32 + 1;
        let ry = (shape.radius * shape.scale.y).ceil() as i32 + 1;
        let Some(rect) = inward_opaque_region(shape.rect) else {
            return OpaqueRegions::default();
        };
        let safe = [
            Rectangle::new(
                (rect.loc.x + r, rect.loc.y).into(),
                ((rect.size.w - 2 * r).max(0), rect.size.h).into(),
            ),
            Rectangle::new(
                (rect.loc.x, rect.loc.y + ry).into(),
                (rect.size.w, (rect.size.h - 2 * ry).max(0)).into(),
            ),
        ];
        self.surface
            .opaque_regions(scale)
            .iter()
            .filter_map(|region| inward_opaque_region(region.to_f64().upscale(self.resize)))
            .flat_map(|region| {
                safe.iter()
                    .filter_map(move |safe| region.intersection(*safe))
            })
            .filter(|rect| !rect.is_empty())
            .collect()
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for RoundedSurface<R>
where
    R::TextureId: 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.draw_with_opacity(
            frame,
            Draw {
                src,
                dst,
                damage,
                opaque,
                alpha: 1.,
            },
            cache,
        )
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        if self.opacity == 1. && self.shape.is_none() && self.resize == Scale::from(1.) {
            self.surface.underlying_storage(renderer)
        } else {
            None
        }
    }
}

impl<R: AppearanceRenderer> RoundedSurface<R> {
    pub(super) fn texels(&self) -> u64 {
        use smithay::backend::renderer::{Texture, element::surface::WaylandSurfaceTexture};
        match self.surface.texture() {
            WaylandSurfaceTexture::Texture(texture) => {
                let size = texture.size();
                size.w as u64 * size.h as u64
            }
            WaylandSurfaceTexture::SolidColor(_) => 1,
        }
    }
    pub(super) fn draw_translated(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        offset: Point<i32, Physical>,
    ) -> Result<(), R::Error> {
        let shape = self.shape.map(|mut shape| {
            shape.rect.loc -= offset.to_f64();
            shape
        });
        R::draw_surface(
            frame,
            self.programs.as_ref(),
            &self.surface,
            shape,
            Draw {
                src,
                dst,
                damage,
                opaque: &[],
                alpha: 1.,
            },
        )
    }
    pub(super) fn draw_with_opacity(
        &self,
        frame: &mut R::Frame<'_, '_>,
        mut draw: Draw<'_>,
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        draw.alpha *= self.opacity;
        if self.shape.is_none() && draw.alpha == 1. {
            return self
                .surface
                .draw(frame, draw.src, draw.dst, draw.damage, draw.opaque, cache);
        }
        R::draw_surface(
            frame,
            self.programs.as_ref(),
            &self.surface,
            self.shape,
            draw,
        )
    }
}

#[derive(Debug)]
pub struct Ring {
    pub(super) id: Id,
    pub(super) commit: CommitCounter,
    pub shape: Shape,
    pub width: f64,
    pub color: [f32; 4],
}

impl Ring {
    pub(super) fn overlay(
        id: Id,
        commit: CommitCounter,
        shape: Shape,
        width: f64,
        color: [f32; 4],
    ) -> Self {
        Self {
            id,
            commit,
            shape,
            width,
            color,
        }
    }

    pub(super) fn new(states: &SurfaceData, shape: Shape, style: Appearance) -> Self {
        states
            .data_map
            .insert_if_missing(|| RefCell::new(SurfaceAppearance::default()));
        let mut cache = states
            .data_map
            .get::<RefCell<SurfaceAppearance>>()
            .unwrap()
            .borrow_mut();
        if cache.ring_style != Some((shape, style)) {
            cache.ring_style = Some((shape, style));
            cache.ring_commit.increment();
        }
        Self {
            id: cache.ring_id.clone(),
            commit: cache.ring_commit,
            shape,
            width: f64::from(style.focus_width),
            color: style.focus_color,
        }
    }
    pub fn outer(&self) -> Shape {
        let width = self.width;
        let mut shape = self.shape;
        shape.rect.loc -= Point::from((width * shape.scale.x, width * shape.scale.y));
        shape.rect.size.w += 2. * width * shape.scale.x;
        shape.rect.size.h += 2. * width * shape.scale.y;
        if shape.radius > 0. {
            shape.radius += width;
        }
        shape
    }
    pub fn coverage(&self, point: Point<f64, Physical>) -> f64 {
        let inner = self.shape.coverage(point);
        let outer = self.outer().coverage(point);
        // Draw behind the client without introducing a transparent seam at the shared edge.
        if inner == 1. {
            0.
        } else {
            ((outer - inner) / (1. - inner)).clamp(0., 1.)
        }
    }
}

#[derive(Debug)]
pub struct RingElement<R: AppearanceRenderer> {
    pub ring: Ring,
    pub programs: R::Programs,
    area: Rectangle<i32, Physical>,
}

impl<R: AppearanceRenderer> RingElement<R> {
    pub(super) fn new(
        ring: Ring,
        programs: R::Programs,
        output: Option<Rectangle<f64, Physical>>,
    ) -> Option<Self> {
        let outer = ring.outer().rect;
        let area = match output {
            Some(output) => outer.intersection(output)?,
            None => outer,
        };
        Some(Self {
            ring,
            programs,
            area: area.to_i32_up(),
        })
    }
}
impl<R: AppearanceRenderer> Element for RingElement<R> {
    fn id(&self) -> &Id {
        &self.ring.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.ring.commit
    }
    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(smithay::utils::Size::from((
            self.area.size.w as f64,
            self.area.size.h as f64,
        )))
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }
}
impl<R: AppearanceRenderer> RenderElement<R> for RingElement<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        R::draw_ring(
            frame,
            &self.programs,
            &self.ring,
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ShadowSpec {
    pub blur: f64,
    pub spread: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub color: [f32; 4],
}

#[derive(Debug)]
pub struct Shadow {
    pub(super) id: Id,
    pub(super) commit: CommitCounter,
    pub window_shape: Shape,
    pub caster: Shape,
    pub blur: f64,
    pub color: [f32; 4],
}

impl Shadow {
    pub(super) fn new(states: &SurfaceData, window_shape: Shape, spec: ShadowSpec) -> Self {
        states
            .data_map
            .insert_if_missing(|| RefCell::new(SurfaceAppearance::default()));
        let mut cache = states
            .data_map
            .get::<RefCell<SurfaceAppearance>>()
            .unwrap()
            .borrow_mut();
        if cache.shadow_style != Some((window_shape, spec)) {
            cache.shadow_style = Some((window_shape, spec));
            cache.shadow_commit.increment();
        }
        let scale = window_shape.scale;
        let caster_w = (window_shape.rect.size.w + 2. * spec.spread * scale.x).max(0.);
        let caster_h = (window_shape.rect.size.h + 2. * spec.spread * scale.y).max(0.);
        let logical_w = caster_w / scale.x.max(1e-6);
        let logical_h = caster_h / scale.y.max(1e-6);
        let caster_radius = if window_shape.radius > 0. {
            (window_shape.radius + spec.spread).max(0.)
        } else {
            0.
        }
        .min(logical_w / 2.)
        .min(logical_h / 2.);
        let caster = Shape {
            rect: Rectangle::new(
                (
                    window_shape.rect.loc.x + (spec.offset_x - spec.spread) * scale.x,
                    window_shape.rect.loc.y + (spec.offset_y - spec.spread) * scale.y,
                )
                    .into(),
                (caster_w, caster_h).into(),
            ),
            scale,
            radius: caster_radius,
        };
        Self {
            id: cache.shadow_id.clone(),
            commit: cache.shadow_commit,
            window_shape,
            caster,
            blur: spec.blur.max(0.),
            color: spec.color,
        }
    }

    pub fn outer_rect(&self) -> Rectangle<f64, Physical> {
        let margin_x = self.blur * self.caster.scale.x + 1.;
        let margin_y = self.blur * self.caster.scale.y + 1.;
        Rectangle::new(
            (
                self.caster.rect.loc.x - margin_x,
                self.caster.rect.loc.y - margin_y,
            )
                .into(),
            (
                self.caster.rect.size.w + 2. * margin_x,
                self.caster.rect.size.h + 2. * margin_y,
            )
                .into(),
        )
    }

    pub fn coverage(&self, point: Point<f64, Physical>) -> f64 {
        let inner = self.window_shape.coverage(point);
        if inner >= 1. {
            return 0.;
        }
        let falloff = if self.blur <= 0. {
            self.caster.coverage(point)
        } else {
            let p = point - self.caster.rect.loc;
            let qx = ((p.x - self.caster.rect.size.w / 2.) / self.caster.scale.x).abs()
                - self.caster.rect.size.w / self.caster.scale.x / 2.
                + self.caster.radius;
            let qy = ((p.y - self.caster.rect.size.h / 2.) / self.caster.scale.y).abs()
                - self.caster.rect.size.h / self.caster.scale.y / 2.
                + self.caster.radius;
            let dist = qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - self.caster.radius;
            if dist >= self.blur {
                0.
            } else if dist <= 0. {
                1.
            } else {
                let t = 1. - dist / self.blur;
                t * t * t
            }
        };
        (falloff * (1. - inner)).clamp(0., 1.)
    }
}

#[derive(Debug)]
pub struct ShadowElement<R: AppearanceRenderer> {
    pub shadow: Shadow,
    pub programs: R::Programs,
    area: Rectangle<i32, Physical>,
}

impl<R: AppearanceRenderer> ShadowElement<R> {
    pub(super) fn new(
        shadow: Shadow,
        programs: R::Programs,
        output: Option<Rectangle<f64, Physical>>,
    ) -> Option<Self> {
        let outer = shadow.outer_rect();
        if outer.is_empty() || shadow.color[3] <= 0. {
            return None;
        }
        let area = match output {
            Some(output) => outer.intersection(output)?,
            None => outer,
        };
        Some(Self {
            shadow,
            programs,
            area: area.to_i32_up(),
        })
    }
}

impl<R: AppearanceRenderer> Element for ShadowElement<R> {
    fn id(&self) -> &Id {
        &self.shadow.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.shadow.commit
    }
    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(smithay::utils::Size::from((
            self.area.size.w as f64,
            self.area.size.h as f64,
        )))
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for ShadowElement<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        R::draw_shadow(
            frame,
            &self.programs,
            &self.shadow,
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
mod rounding_tests {
    use super::*;

    #[test]
    fn subpixel_opaque_regions_do_not_claim_pixels_or_create_negative_sizes() {
        let thin = Rectangle::new((0.2, 0.2).into(), (504.8, 0.5).into());
        assert_eq!(inward_opaque_region(thin), None);
        let narrow = Rectangle::new((-0.8, -1.8).into(), (0.5, 504.8).into());
        assert_eq!(inward_opaque_region(narrow), None);
        let normal = Rectangle::new((-0.8, 0.2).into(), (504.8, 10.8).into());
        assert_eq!(
            inward_opaque_region(normal),
            Some(Rectangle::new((0, 1).into(), (504, 10).into()))
        );
    }
}
