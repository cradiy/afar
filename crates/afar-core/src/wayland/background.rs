use std::cell::RefCell;

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement},
        gles::{GlesError, GlesRenderer},
        utils::{CommitCounter, DamageSet},
    },
    utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap},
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

pub(super) struct Background {
    protocol: BackgroundEffectState,
    available: bool,
}

impl Background {
    pub(super) fn new(display: &smithay::reexports::wayland_server::DisplayHandle) -> Self {
        Self {
            protocol: BackgroundEffectState::new::<State>(display),
            available: false,
        }
    }
    pub(super) fn available(&self) -> bool {
        self.available
    }
}

impl WaylandServer {
    /// Publishes the implemented protocol with empty capabilities before shell
    /// startup. Clients can bind once and observe renderer readiness afterward.
    pub fn initialize_background_effects(&mut self) {
        if self.state.background.is_none() {
            self.state.background = Some(Background::new(&self.display.handle()));
        }
    }

    /// Enables the Blur capability only after compiling the GPU path and
    /// verifying its required blit and fence capabilities.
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
            self.state.output_update = true;
        }
        Ok(true)
    }

    /// Withdraws blur while the graphics backend is unavailable. Existing
    /// surface requests stay committed and resume after capability restoration.
    pub fn suspend_background_blur(&mut self) {
        if let Some(background) = &mut self.state.background
            && background.available
        {
            background.available = false;
            background.protocol.send_capabilities(Capability::empty());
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
struct Placement {
    bounds: Rectangle<i32, Physical>,
    regions: Vec<Rectangle<i32, Physical>>,
    shape: Option<Shape>,
    opacity: f32,
    scale: Scale<f64>,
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
        let margin = (8. * shape.scale.x.max(shape.scale.y)).ceil() as i32 + 2;
        let bounds = Rectangle::new(
            (area.loc.x - margin, area.loc.y - margin).into(),
            (area.size.w + margin * 2, area.size.h + margin * 2).into(),
        )
        .intersection(output)?;
        let placement = Placement {
            bounds,
            regions: vec![area],
            shape: (shape.radius > 0.).then_some(shape),
            opacity,
            scale: shape.scale,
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
/// margin; only the committed, clipped region is composited back to the output.
pub struct BlurElement<R: AppearanceRenderer> {
    id: Id,
    commit: CommitCounter,
    placement: Placement,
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
        for region in &mut placement.regions {
            region.loc -= offset;
        }
        if let Some(shape) = &mut placement.shape {
            shape.rect.loc -= offset.to_f64();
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
        let size = texture_limit(((size.w + 1) / 2, (size.h + 1) / 2).into());
        3 * size.w as u64 * size.h as u64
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
            mut shape,
            opacity,
            kind,
        } = geometry;
        let region = states
            .cached_state
            .get::<BackgroundEffectSurfaceCachedState>()
            .current()
            .blur_region
            .clone()?;
        if opacity == 0. {
            return None;
        }
        let local = Rectangle::from_size(surface.size.to_logical(scale));
        let (regions, area) = if shape.is_none()
            && let Some((logical_rect, radius)) = infer_rounded_strip_shape(&region.rects, local)
        {
            let physical_rect = Rectangle::new(
                surface.loc + logical_rect.loc.to_physical(scale),
                logical_rect.size.to_physical(scale),
            );
            let area = physical_rect
                .to_i32_round()
                .intersection(surface.to_i32_round())
                .and_then(|rect| rect.intersection(output))?;
            shape = Some(Shape {
                rect: physical_rect,
                scale,
                radius,
            });
            (vec![area], area)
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
                    .intersection(surface.to_i32_round())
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
            (regions, area)
        };
        let margin = (8. * scale.x.max(scale.y)).ceil() as i32 + 2;
        let bounds = Rectangle::new(
            (area.loc.x - margin, area.loc.y - margin).into(),
            (area.size.w + margin * 2, area.size.h + margin * 2).into(),
        )
        .intersection(output)?;
        let placement = Placement {
            bounds,
            regions,
            shape,
            opacity,
            scale,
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

fn infer_rounded_strip_shape(
    rects: &[(RectangleKind, Rectangle<i32, smithay::utils::Logical>)],
    local: Rectangle<f64, smithay::utils::Logical>,
) -> Option<(Rectangle<f64, smithay::utils::Logical>, f64)> {
    let k = rects.len();
    if k < 3 || k.is_multiple_of(2) {
        return None;
    }
    if rects
        .iter()
        .any(|(kind, r)| !matches!(kind, RectangleKind::Add) || r.size.w <= 0 || r.size.h <= 0)
    {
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
    let radius = f64::from(corner_h);
    if radius < 2. || corner_h * 2 > full_h || corner_h * 2 > full_w {
        return None;
    }
    for (_, strip) in &rects[..mid] {
        let y0 = f64::from(strip.loc.y - min_y);
        let y1 = y0 + f64::from(strip.size.h);
        let nearest = (y0 + y1) * 0.5 - 0.5;
        let dy = (radius - nearest - 0.5).max(0.);
        let expected = (radius - (radius * radius - dy * dy).max(0.).sqrt()).ceil();
        let actual = f64::from(strip.loc.x - min_x);
        if (actual - expected).abs() > 1.5 {
            return None;
        }
    }
    let logical = Rectangle::new(
        (f64::from(min_x), f64::from(min_y)).into(),
        (f64::from(full_w), f64::from(full_h)).into(),
    );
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
        let (rect, radius) = infer_rounded_strip_shape(&dock, local).expect("dock rounded pill");
        assert_eq!(rect, Rectangle::new((80., 20.).into(), (240., 58.).into()));
        assert_eq!(radius, 20.);

        // Subtracted regions and non-circular stepped polygons must keep exact client strips.
        let mut with_hole = dock;
        with_hole.push((
            RectangleKind::Subtract,
            Rectangle::new((100, 30).into(), (20, 10).into()),
        ));
        assert!(infer_rounded_strip_shape(&with_hole, local).is_none());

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
        assert!(infer_rounded_strip_shape(&plus_shape, local).is_none());
    }
}
