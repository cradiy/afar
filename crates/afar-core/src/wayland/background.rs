use std::cell::RefCell;

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement},
        gles::{GlesError, GlesRenderer},
        utils::{CommitCounter, DamageSet},
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap},
    wayland::{
        background_effect::{
            BackgroundEffectState, BackgroundEffectSurfaceCachedState, Capability,
            ExtBackgroundEffectHandler,
        },
        compositor::{RectangleKind, SurfaceData},
    },
};

use super::appearance::{AppearanceRenderer, Shape};
use super::{State, WaylandServer};

pub(super) mod gles;
pub(super) mod protocol;

pub(in crate::wayland) use protocol::AfarBackdropSurfaceCachedState;

/// Default logical blur radius for standard `ext-background-effect-v1` surfaces
/// and compositor-owned `OverlayBlur` chrome.
pub(super) const DEFAULT_BLUR_RADIUS: f32 = 9.0;

/// Maximum logical capture margin (logical pixels) bounded compositor-side so
/// untrusted client parameters cannot force oversized offscreen captures.
const MAX_LOGICAL_MARGIN: f64 = 64.0;

pub(super) fn texture_capacity(size: Size<i32, Buffer>) -> Size<i32, Buffer> {
    (
        (f64::from(size.w) / 0.96).ceil() as i32,
        (f64::from(size.h) / 0.96).ceil() as i32,
    )
        .into()
}

// Keep a second growth interval as shrink hysteresis. This bounds retained
// storage without reallocating textures on every pixel of a resize animation.
pub(super) fn texture_limit(size: Size<i32, Buffer>) -> Size<i32, Buffer> {
    (
        (f64::from(size.w) / (0.96 * 0.96)).ceil() as i32,
        (f64::from(size.h) / (0.96 * 0.96)).ceil() as i32,
    )
        .into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BevelProfile {
    Smooth,
    Spherical,
    Dome,
}

impl BevelProfile {
    pub(super) fn shader_id(self) -> f32 {
        match self {
            Self::Smooth => 0.0,
            Self::Spherical => 1.0,
            Self::Dome => 2.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BackdropMaterial {
    pub corner_radii: [f32; 4],
    pub corner_exponent: f32,
    pub blur_radius: f32,
    pub frost: f32,
    pub edge_frost: f32,
    pub bevel_width: f32,
    pub refraction: f32,
    pub bevel_profile: BevelProfile,
    pub bevel_power: f32,
    pub dispersion: f32,
    pub saturation: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub tint: [f32; 4],
    pub top_sheen: f32,
    pub bottom_caustic: f32,
    pub rim_width: f32,
    pub light_angle_deg: f32,
    pub noise: f32,
}

impl BackdropMaterial {
    /// Neutral defaults for a newly created `afar_backdrop_region_v1`.
    pub(super) fn neutral() -> Self {
        Self {
            corner_radii: [0.0; 4],
            corner_exponent: 2.0,
            blur_radius: 0.0,
            frost: 1.0,
            edge_frost: 0.0,
            bevel_width: 0.0,
            refraction: 0.0,
            bevel_profile: BevelProfile::Spherical,
            bevel_power: 1.0,
            dispersion: 0.0,
            saturation: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            tint: [0.0; 4],
            top_sheen: 0.0,
            bottom_caustic: 0.0,
            rim_width: 2.0,
            light_angle_deg: 270.0,
            noise: 0.0,
        }
    }

    /// Standard creamy frosted blur (used by `ext-background-effect-v1` and `OverlayBlur`).
    pub(super) fn simple_blur(radius: f32, blur_radius: f32) -> Self {
        Self {
            corner_radii: [radius; 4],
            blur_radius,
            frost: 1.0,
            edge_frost: 1.0,
            ..Self::neutral()
        }
    }

    pub(super) fn uniform_radius(&self) -> Option<f32> {
        let r = self.corner_radii[0];
        if self.corner_radii.iter().all(|v| (*v - r).abs() < 1e-4) {
            Some(r)
        } else {
            None
        }
    }

    pub(super) fn needs_blur(&self) -> bool {
        self.blur_radius > 1e-3 && (self.frost > 1e-3 || self.edge_frost > 1e-3)
    }

    pub(super) fn needs_sharp(&self) -> bool {
        !self.needs_blur()
            || self.frost < 0.999
            || (self.bevel_width > 1e-3 && self.edge_frost < 0.999)
    }

    /// True when the fast single-texture `composite.frag` shader produces the exact output.
    pub(super) fn is_simple_blur(&self) -> bool {
        self.uniform_radius().is_some()
            && (self.corner_exponent - 2.0).abs() < 1e-4
            && self.needs_blur()
            && !self.needs_sharp()
            && self.refraction.abs() < 1e-4
            && self.dispersion < 1e-4
            && (self.saturation - 1.0).abs() < 1e-4
            && self.brightness.abs() < 1e-4
            && (self.contrast - 1.0).abs() < 1e-4
            && self.tint[3] < 1e-4
            && self.top_sheen < 1e-4
            && self.bottom_caustic < 1e-4
            && self.noise < 1e-4
    }

    pub(super) fn logical_margin(&self) -> f64 {
        let blur = if self.needs_blur() {
            f64::from(self.blur_radius)
        } else {
            0.0
        };
        let refraction = f64::from(self.refraction.abs());
        let dispersion = f64::from(self.dispersion);
        (blur + refraction + dispersion).min(MAX_LOGICAL_MARGIN)
    }
}

pub(super) struct Background {
    protocol: BackgroundEffectState,
    afar_protocol: protocol::AfarBackdropState,
    available: bool,
}

impl Background {
    pub(super) fn new(display: &smithay::reexports::wayland_server::DisplayHandle) -> Self {
        Self {
            protocol: BackgroundEffectState::new::<State>(display),
            afar_protocol: protocol::AfarBackdropState::new(display),
            available: false,
        }
    }
    pub(super) fn available(&self) -> bool {
        self.available
    }
}

impl WaylandServer {
    /// Publishes the implemented backdrop protocols with empty capabilities before
    /// shell startup. Clients can bind once and observe renderer readiness afterward.
    pub fn initialize_background_effects(&mut self) {
        if self.state.background.is_none() {
            self.state.background = Some(Background::new(&self.display.handle()));
        }
    }

    /// Enables backdrop blur and optical liquid glass capabilities only after
    /// compiling the GPU shaders and verifying required blit and fence support.
    pub fn enable_background_blur(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> Result<bool, GlesError> {
        if renderer.blur_programs()?.is_none() {
            self.suspend_background_blur();
            return Ok(false);
        }
        self.initialize_background_effects();
        let background = self.state.background.as_mut().unwrap();
        if !background.available {
            background.available = true;
            background.protocol.send_capabilities(Capability::Blur);
            background
                .afar_protocol
                .send_capabilities(protocol::full_capabilities());
            self.state.output_update = true;
        }
        Ok(true)
    }

    /// Withdraws backdrop capabilities while the graphics backend is unavailable.
    /// Existing surface requests stay committed and resume after capability restoration.
    pub fn suspend_background_blur(&mut self) {
        if let Some(background) = &mut self.state.background
            && background.available
        {
            background.available = false;
            background.protocol.send_capabilities(Capability::empty());
            background
                .afar_protocol
                .send_capabilities(afar_protocols::afar_backdrop::server::afar_backdrop_manager_v1::Capability::empty());
            self.state.output_update = true;
        }
    }
}

impl ExtBackgroundEffectHandler for State {
    fn capabilities(&self) -> Capability {
        if self.background.as_ref().is_some_and(Background::available) {
            Capability::Blur
        } else {
            Capability::empty()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct BackdropItem {
    pub regions: Vec<Rectangle<i32, Physical>>,
    pub rect: Option<Rectangle<f64, Physical>>,
    pub scale: Scale<f64>,
    pub material: BackdropMaterial,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Placement {
    pub bounds: Rectangle<i32, Physical>,
    pub items: Vec<BackdropItem>,
    pub clip_shape: Option<Shape>,
    pub opacity: f32,
    pub scale: Scale<f64>,
    pub max_blur_radius: f32,
    pub needs_sharp: bool,
    pub needs_blur: bool,
}

#[derive(Default)]
struct Identity(RefCell<Option<(Id, Placement, CommitCounter)>>);

pub(super) struct OverlayBlur {
    id: Id,
    cached: RefCell<Option<(Placement, CommitCounter)>>,
}

impl Default for OverlayBlur {
    fn default() -> Self {
        Self {
            id: Id::new(),
            cached: RefCell::new(None),
        }
    }
}

impl OverlayBlur {
    pub(super) fn element<R: AppearanceRenderer>(
        &self,
        programs: &R::BlurPrograms,
        shape: Shape,
        output: Rectangle<i32, Physical>,
        opacity: f32,
    ) -> Option<BlurElement<R>> {
        if opacity <= 0. || shape.rect.is_empty() || output.is_empty() {
            return None;
        }
        let area = shape.rect.to_i32_round().intersection(output)?;
        if area.is_empty() {
            return None;
        }
        let material = BackdropMaterial::simple_blur(shape.radius as f32, DEFAULT_BLUR_RADIUS);
        let margin = (material.logical_margin() * shape.scale.x.max(shape.scale.y)).ceil() as i32
            + 4;
        let bounds = Rectangle::new(
            (area.loc.x - margin, area.loc.y - margin).into(),
            (area.size.w + margin * 2, area.size.h + margin * 2).into(),
        )
        .intersection(output)?;
        let placement = Placement {
            bounds,
            items: vec![BackdropItem {
                regions: vec![area],
                rect: (shape.radius > 0.).then_some(shape.rect),
                scale: shape.scale,
                material,
            }],
            clip_shape: None,
            opacity,
            scale: shape.scale,
            max_blur_radius: DEFAULT_BLUR_RADIUS,
            needs_sharp: false,
            needs_blur: true,
        };
        let mut cached = self.cached.borrow_mut();
        let commit = match cached.as_mut() {
            Some((previous, commit)) => {
                if previous != &placement {
                    *previous = placement.clone();
                    commit.increment();
                }
                *commit
            }
            None => {
                let commit = CommitCounter::default();
                *cached = Some((placement.clone(), commit));
                commit
            }
        };
        Some(BlurElement {
            id: self.id.clone(),
            commit,
            placement,
            kind: Kind::Unspecified,
            programs: programs.clone(),
        })
    }
}

/// A background framebuffer effect. Its geometry includes the filter's sampling
/// margin; only the committed, clipped regions are composited back to the output.
pub struct BlurElement<R: AppearanceRenderer> {
    id: Id,
    commit: CommitCounter,
    pub(super) placement: Placement,
    kind: Kind,
    pub(crate) programs: R::BlurPrograms,
}

/// A framebuffer region retained for composing a surface tree before applying
/// its group opacity. Coordinates describe the valid part of the texture.
pub struct FrameImage<R: AppearanceRenderer> {
    pub(super) texture: R::TextureId,
    pub(super) size: Size<i32, Buffer>,
    pub(super) transform: Transform,
}

pub(super) struct Geometry {
    pub surface: Rectangle<f64, Physical>,
    pub output: Rectangle<i32, Physical>,
    pub scale: Scale<f64>,
    pub shape: Option<Shape>,
    pub opacity: f32,
    pub kind: Kind,
}

impl<R: AppearanceRenderer> BlurElement<R> {
    pub(super) fn translated(&self, offset: Point<i32, Physical>) -> Self {
        let mut placement = self.placement.clone();
        placement.bounds.loc -= offset;
        let offset_f = offset.to_f64();
        for item in &mut placement.items {
            for region in &mut item.regions {
                region.loc -= offset;
            }
            if let Some(rect) = &mut item.rect {
                rect.loc -= offset_f;
            }
        }
        if let Some(clip) = &mut placement.clip_shape {
            clip.rect.loc -= offset_f;
        }
        Self {
            id: self.id.clone(),
            commit: self.commit,
            placement,
            kind: self.kind,
            programs: self.programs.clone(),
        }
    }

    pub(super) fn scratch_texels(&self) -> u64 {
        let size = self.placement.bounds.size;
        let mut texels = 0u64;
        if self.placement.needs_sharp {
            let full = texture_limit((size.w, size.h).into());
            texels += full.w as u64 * full.h as u64;
        }
        if self.placement.needs_blur {
            let half = texture_limit(((size.w + 1) / 2, (size.h + 1) / 2).into());
            let quarter = texture_limit(((half.w + 1) / 2, (half.h + 1) / 2).into());
            texels += 2 * half.w as u64 * half.h as u64 + quarter.w as u64 * quarter.h as u64;
            let phys_blur = f64::from(self.placement.max_blur_radius)
                * self.placement.scale.x.max(self.placement.scale.y);
            if phys_blur > 22.0 && size.w >= 16 && size.h >= 16 {
                let eighth = texture_limit(((quarter.w + 1) / 2, (quarter.h + 1) / 2).into());
                texels += eighth.w as u64 * eighth.h as u64;
            }
        }
        texels
    }

    pub(super) fn new(
        states: &SurfaceData,
        programs: R::BlurPrograms,
        geometry: Geometry,
    ) -> Option<Self> {
        let Geometry {
            surface,
            output,
            scale,
            shape,
            opacity,
            kind,
        } = geometry;
        if opacity == 0. {
            return None;
        }
        let local = Rectangle::from_size(surface.size.to_logical(scale));
        let surface_i32 = surface.to_i32_round();

        // Precedence: non-empty committed afar_backdrop_v1 overrides ext-background-effect-v1.
        let afar_regions = states
            .cached_state
            .get::<AfarBackdropSurfaceCachedState>()
            .current()
            .regions
            .clone();

        let (items, area, clip_shape) = if !afar_regions.is_empty() {
            let mut items = Vec::with_capacity(afar_regions.len());
            for spec in afar_regions {
                let Some(clipped_logical) = spec.rect.intersection(local) else {
                    continue;
                };
                let area = Rectangle::new(
                    surface.loc + clipped_logical.loc.to_physical(scale),
                    clipped_logical.size.to_physical(scale),
                )
                .to_i32_round();
                let Some(area) = area
                    .intersection(surface_i32)
                    .and_then(|rect| rect.intersection(output))
                else {
                    continue;
                };
                if area.is_empty() {
                    continue;
                }
                let physical_rect = Rectangle::new(
                    surface.loc + spec.rect.loc.to_physical(scale),
                    spec.rect.size.to_physical(scale),
                );
                items.push(BackdropItem {
                    regions: vec![area],
                    rect: Some(physical_rect),
                    scale,
                    material: spec.material,
                });
            }
            let area = items
                .iter()
                .flat_map(|item| item.regions.iter().copied())
                .reduce(|a, b| a.merge(b))?;
            (items, area, shape)
        } else {
            let region = states
                .cached_state
                .get::<BackgroundEffectSurfaceCachedState>()
                .current()
                .blur_region
                .clone()?;
            if shape.is_none()
                && let Some(inferred) = infer_rounded_strip_shapes(&region.rects, local)
            {
                let mut items = Vec::with_capacity(inferred.len());
                for (logical_rect, radius) in inferred {
                    let physical_rect = Rectangle::new(
                        surface.loc + logical_rect.loc.to_physical(scale),
                        logical_rect.size.to_physical(scale),
                    );
                    let Some(area) = physical_rect
                        .to_i32_round()
                        .intersection(surface_i32)
                        .and_then(|rect| rect.intersection(output))
                    else {
                        continue;
                    };
                    if area.is_empty() {
                        continue;
                    }
                    items.push(BackdropItem {
                        regions: vec![area],
                        rect: (radius > 0.).then_some(physical_rect),
                        scale,
                        material: BackdropMaterial::simple_blur(radius as f32, DEFAULT_BLUR_RADIUS),
                    });
                }
                let area = items
                    .iter()
                    .flat_map(|item| item.regions.iter().copied())
                    .reduce(|a, b| a.merge(b))?;
                (items, area, None)
            } else {
                let mut regions = Vec::new();
                for (kind, rect) in region.rects {
                    // Clip before conversion so a client's coordinates cannot overflow
                    // output-physical arithmetic. wl_region operations are ordered.
                    let Some(rect) = rect.to_f64().intersection(local) else {
                        continue;
                    };
                    let rect = Rectangle::new(
                        surface.loc + rect.loc.to_physical(scale),
                        rect.size.to_physical(scale),
                    )
                    .to_i32_round();
                    let Some(rect) = rect
                        .intersection(surface_i32)
                        .and_then(|rect| rect.intersection(output))
                    else {
                        continue;
                    };
                    regions = Rectangle::subtract_rects_many_in_place(regions, [rect]);
                    if matches!(kind, RectangleKind::Add) {
                        regions.push(rect);
                    }
                }
                let area = regions.iter().copied().reduce(|a, b| a.merge(b))?;
                let (rect, radius) = match shape {
                    Some(shape) => (Some(shape.rect), shape.radius as f32),
                    None => (None, 0.0),
                };
                let item = BackdropItem {
                    regions,
                    rect,
                    scale,
                    material: BackdropMaterial::simple_blur(radius, DEFAULT_BLUR_RADIUS),
                };
                (vec![item], area, None)
            }
        };

        let max_logical_margin = items
            .iter()
            .map(|item| item.material.logical_margin())
            .fold(0.0_f64, f64::max);
        let max_blur_radius = items
            .iter()
            .filter(|item| item.material.needs_blur())
            .map(|item| item.material.blur_radius)
            .fold(0.0_f32, f32::max);
        let needs_sharp = items.iter().any(|item| item.material.needs_sharp());
        let needs_blur = items.iter().any(|item| item.material.needs_blur());
        let margin = (max_logical_margin * scale.x.max(scale.y)).ceil() as i32 + 4;
        let bounds = Rectangle::new(
            (area.loc.x - margin, area.loc.y - margin).into(),
            (area.size.w + margin * 2, area.size.h + margin * 2).into(),
        )
        .intersection(output)?;
        let placement = Placement {
            bounds,
            items,
            clip_shape,
            opacity,
            scale,
            max_blur_radius,
            needs_sharp,
            needs_blur,
        };
        let mut identity = states
            .data_map
            .get_or_insert(Identity::default)
            .0
            .borrow_mut();
        match identity.as_mut() {
            Some((_, previous, commit)) if previous != &placement => {
                *previous = placement.clone();
                commit.increment();
            }
            None => *identity = Some((Id::new(), placement.clone(), CommitCounter::default())),
            _ => (),
        }
        Some(Self {
            id: identity.as_ref().unwrap().0.clone(),
            commit: identity.as_ref().unwrap().2,
            placement,
            kind,
            programs,
        })
    }
}

impl<R: AppearanceRenderer> Element for BlurElement<R> {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.commit
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(
            (
                f64::from(self.placement.bounds.size.w),
                f64::from(self.placement.bounds.size.h),
            )
                .into(),
        )
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.placement.bounds
    }
    fn damage_since(
        &self,
        _: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.current_commit()) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.placement.bounds.size)])
        }
    }
    fn kind(&self) -> Kind {
        self.kind
    }
    fn is_framebuffer_effect(&self) -> bool {
        true
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for BlurElement<R> {
    fn capture_framebuffer(
        &self,
        frame: &mut R::Frame<'_, '_>,
        _: Rectangle<f64, Buffer>,
        _: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), R::Error> {
        R::capture_blur(frame, self, cache)
    }
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        _: Rectangle<f64, Buffer>,
        _: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        R::draw_blur(
            frame,
            self,
            damage,
            cache.expect("framebuffer effects own an output cache"),
        )
    }
}

fn rects_touch_or_overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> Option<bool> {
    let a_right = a.loc.x.checked_add(a.size.w)?;
    let b_right = b.loc.x.checked_add(b.size.w)?;
    let a_bottom = a.loc.y.checked_add(a.size.h)?;
    let b_bottom = b.loc.y.checked_add(b.size.h)?;
    // Strips within a rounded pill overlap horizontally and touch vertically.
    let x_overlap = a.loc.x < b_right && b.loc.x < a_right;
    let y_touch = a.loc.y <= b_bottom && b.loc.y <= a_bottom;
    let y_overlap = a.loc.y < b_bottom && b.loc.y < a_bottom;
    let x_touch = a.loc.x <= b_right && b.loc.x <= a_right;
    Some((x_overlap && y_touch) || (y_overlap && x_touch))
}

fn infer_rounded_strip_shapes(
    rects: &[(RectangleKind, Rectangle<i32, Logical>)],
    local: Rectangle<f64, Logical>,
) -> Option<Vec<(Rectangle<f64, Logical>, f64)>> {
    if rects.is_empty() || rects.len() > 2048 {
        return None;
    }
    if rects
        .iter()
        .any(|(kind, r)| !matches!(kind, RectangleKind::Add) || r.size.w <= 0 || r.size.h <= 0)
    {
        return None;
    }
    let mut visited = vec![false; rects.len()];
    let mut queue = Vec::new();
    let mut shapes = Vec::new();
    for start in 0..rects.len() {
        if visited[start] {
            continue;
        }
        if shapes.len() >= 64 {
            return None;
        }
        visited[start] = true;
        queue.clear();
        queue.push(start);
        let mut group = Vec::new();
        while let Some(idx) = queue.pop() {
            let current = rects[idx].1;
            group.push(rects[idx]);
            for other in 0..rects.len() {
                if !visited[other] && rects_touch_or_overlap(current, rects[other].1)? {
                    visited[other] = true;
                    queue.push(other);
                }
            }
        }
        group.sort_by_key(|(_, r)| (r.loc.y, r.loc.x));
        if let Some(shape) = infer_single_rounded_strip_shape(&group, local) {
            shapes.push(shape);
        } else if group.len() == 1 {
            let r = group[0].1;
            let logical = Rectangle::new(
                (f64::from(r.loc.x), f64::from(r.loc.y)).into(),
                (f64::from(r.size.w), f64::from(r.size.h)).into(),
            );
            if !local.contains_rect(logical) {
                return None;
            }
            shapes.push((logical, 0.0));
        } else {
            return None;
        }
    }
    shapes.iter().any(|(_, radius)| *radius > 0.0).then_some(shapes)
}

fn infer_single_rounded_strip_shape(
    rects: &[(RectangleKind, Rectangle<i32, Logical>)],
    local: Rectangle<f64, Logical>,
) -> Option<(Rectangle<f64, Logical>, f64)> {
    let k = rects.len();
    if k < 3 || k.is_multiple_of(2) {
        return None;
    }
    for pair in rects.windows(2) {
        if pair[1].1.loc.y != pair[0].1.loc.y.checked_add(pair[0].1.size.h)? {
            return None;
        }
    }
    let min_x = rects.iter().map(|(_, r)| r.loc.x).min()?;
    let max_right = rects
        .iter()
        .filter_map(|(_, r)| r.loc.x.checked_add(r.size.w))
        .max()?;
    let min_y = rects[0].1.loc.y;
    let max_y = rects[k - 1].1.loc.y.checked_add(rects[k - 1].1.size.h)?;
    let full_w = max_right.checked_sub(min_x)?;
    let full_h = max_y.checked_sub(min_y)?;
    let mid = k / 2;
    if rects[0].1.loc.x <= min_x || rects[mid].1.loc.x != min_x {
        return None;
    }
    for index in 0..k {
        let strip = rects[index].1;
        if (strip.loc.x - min_x) != (max_right - (strip.loc.x + strip.size.w)) {
            return None;
        }
        let mirror = rects[k - 1 - index].1;
        if strip.loc.x != mirror.loc.x || strip.size != mirror.size {
            return None;
        }
    }
    for index in 0..mid {
        if rects[index].1.loc.x <= rects[index + 1].1.loc.x {
            return None;
        }
    }
    let corner_h: i32 = rects[..mid].iter().map(|(_, r)| r.size.h).sum();
    let matches_circle = |radius: f64, inset_shift: f64| -> bool {
        if radius < 2. || radius * 2. > f64::from(full_h) + 0.5 {
            return false;
        }
        let eff_w = f64::from(full_w) + inset_shift * 2.;
        if radius * 2. > eff_w + 0.5 {
            return false;
        }
        rects[..mid].iter().all(|(_, strip)| {
            let y0 = f64::from(strip.loc.y - min_y);
            let y1 = y0 + f64::from(strip.size.h);
            let nearest = (y0 + y1) * 0.5 - 0.5;
            let dy = (radius - nearest - 0.5).max(0.);
            let expected = (radius - (radius * radius - dy * dy).max(0.).sqrt()).ceil()
                - inset_shift;
            let actual = f64::from(strip.loc.x - min_x);
            (actual - expected).abs() <= 1.5
        })
    };

    // Standard rounded rect (middle strip has inset 0) or full capsule pill
    // (radius == height / 2, where ceil-quantized inset == 1 merges into the middle strip).
    let (logical, radius) = if matches_circle(f64::from(corner_h), 0.) {
        (
            Rectangle::new(
                (f64::from(min_x), f64::from(min_y)).into(),
                (f64::from(full_w), f64::from(full_h)).into(),
            ),
            f64::from(corner_h),
        )
    } else if matches_circle(f64::from(full_h) * 0.5, 1.) {
        (
            Rectangle::new(
                (f64::from(min_x - 1), f64::from(min_y)).into(),
                (f64::from(full_w + 2), f64::from(full_h)).into(),
            ),
            f64::from(full_h) * 0.5,
        )
    } else {
        return None;
    };
    local.contains_rect(logical).then_some((logical, radius))
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::utils::Logical;

    fn rounded_strips(
        origin: (i32, i32),
        size: (i32, i32),
        radius: f64,
    ) -> Vec<(RectangleKind, Rectangle<i32, Logical>)> {
        let (w, h) = size;
        let r = radius.clamp(0., f64::from(w.min(h)) / 2.);
        let mut strips: Vec<(RectangleKind, Rectangle<i32, Logical>)> = Vec::new();
        for y in 0..h {
            let nearest = f64::from(y.min(h - y - 1));
            let inset = if nearest < r {
                let dy = r - nearest - 0.5;
                (r - (r * r - dy * dy).max(0.).sqrt()).ceil() as i32
            } else {
                0
            };
            let sw = w - inset * 2;
            if sw <= 0 {
                continue;
            }
            let rect = Rectangle::new((origin.0 + inset, origin.1 + y).into(), (sw, 1).into());
            if let Some((_, prev)) = strips.last_mut()
                && prev.loc.x == rect.loc.x
                && prev.size.w == rect.size.w
            {
                prev.size.h += 1;
            } else {
                strips.push((RectangleKind::Add, rect));
            }
        }
        strips
    }

    #[test]
    fn rounded_strip_stack_synthesizes_exact_sdf_shape_while_preserving_arbitrary_regions() {
        let local = Rectangle::from_size((400., 96.).into());
        let dock = rounded_strips((80, 20), (240, 58), 20.);
        let shapes = infer_rounded_strip_shapes(&dock, local).expect("dock rounded pill");
        assert_eq!(
            shapes,
            vec![(Rectangle::new((80., 20.).into(), (240., 58.).into()), 20.)]
        );

        // Subtracted regions and non-circular stepped polygons must keep exact client strips.
        let mut with_hole = dock;
        with_hole.push((
            RectangleKind::Subtract,
            Rectangle::new((100, 30).into(), (20, 10).into()),
        ));
        assert!(infer_rounded_strip_shapes(&with_hole, local).is_none());

        let plus_shape = vec![
            (
                RectangleKind::Add,
                Rectangle::new((20, 0).into(), (20, 12).into()),
            ),
            (
                RectangleKind::Add,
                Rectangle::new((0, 12).into(), (60, 20).into()),
            ),
            (
                RectangleKind::Add,
                Rectangle::new((20, 32).into(), (20, 12).into()),
            ),
        ];
        assert!(infer_rounded_strip_shapes(&plus_shape, local).is_none());
    }

    #[test]
    fn multi_pill_top_bar_infers_independent_rounded_shapes() {
        let local = Rectangle::from_size((1920., 44.).into());
        let mut bar = rounded_strips((12, 6), (260, 32), 14.);
        bar.extend(rounded_strips((820, 6), (280, 32), 16.));
        bar.extend(rounded_strips((1620, 6), (288, 32), 14.));
        let shapes = infer_rounded_strip_shapes(&bar, local).expect("three top-bar pills");
        assert_eq!(
            shapes,
            vec![
                (Rectangle::new((12., 6.).into(), (260., 32.).into()), 14.),
                (Rectangle::new((820., 6.).into(), (280., 32.).into()), 16.),
                (Rectangle::new((1620., 6.).into(), (288., 32.).into()), 14.),
            ]
        );

        // Pure axis-aligned rectangles should not trigger rounded-strip synthesis.
        let plain = vec![
            (
                RectangleKind::Add,
                Rectangle::new((10, 6).into(), (200, 32).into()),
            ),
            (
                RectangleKind::Add,
                Rectangle::new((400, 6).into(), (200, 32).into()),
            ),
        ];
        assert!(infer_rounded_strip_shapes(&plain, local).is_none());
    }
}
