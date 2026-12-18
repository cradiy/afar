use super::*;
use smithay::backend::{
    allocator::Fourcc,
    renderer::{
        Color32F, Frame, FrameContext, ImportMem,
        element::surface::WaylandSurfaceTexture,
        pixman::{PixmanError, PixmanFrame, PixmanRenderer, PixmanTexture},
    },
};
use std::{cell::RefCell, collections::HashMap};

const MAX_CORNER_TEXTURE_EXTENT: i32 = 128;
const MAX_CORNER_CACHE_ENTRIES: usize = 64;

struct SpanScratch {
    buckets: [Vec<Rectangle<i32, Physical>>; 256],
    non_empty: [u64; 4],
    edges: Vec<Rectangle<i32, Physical>>,
    corner_damage: [Vec<Rectangle<i32, Physical>>; 4],
}

impl SpanScratch {
    fn new() -> Self {
        Self {
            buckets: std::array::from_fn(|_| Vec::new()),
            non_empty: [0; 4],
            edges: Vec::new(),
            corner_damage: std::array::from_fn(|_| Vec::new()),
        }
    }

    #[inline]
    fn push(&mut self, alpha: u8, rect: Rectangle<i32, Physical>) {
        let idx = usize::from(alpha);
        self.buckets[idx].push(rect);
        self.non_empty[idx >> 6] |= 1u64 << (idx & 63);
    }

    fn clear_all(&mut self) {
        for word_idx in 0..4 {
            let mut word = self.non_empty[word_idx];
            while word != 0 {
                let bit = word.trailing_zeros() as usize;
                self.buckets[(word_idx << 6) | bit].clear();
                word &= word - 1;
            }
            self.non_empty[word_idx] = 0;
        }
        for corner in &mut self.corner_damage {
            corner.clear();
        }
    }

    fn drain_each<E>(
        &mut self,
        mut f: impl FnMut(u8, &[Rectangle<i32, Physical>]) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut err = None;
        for word_idx in 0..4 {
            let mut word = self.non_empty[word_idx];
            self.non_empty[word_idx] = 0;
            while word != 0 {
                let bit = word.trailing_zeros() as usize;
                let alpha = (word_idx << 6) | bit;
                if err.is_none()
                    && let Err(e) = f(alpha as u8, &self.buckets[alpha])
                {
                    err = Some(e);
                }
                self.buckets[alpha].clear();
                word &= word - 1;
            }
        }
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
enum CornerCacheKey {
    Shape {
        radius: u64,
        sx: u64,
        sy: u64,
        color: [u32; 4],
        dims: [i32; 4],
    },
    Ring {
        radius: u64,
        width: u64,
        sx: u64,
        sy: u64,
        color: [u32; 4],
        dims: [i32; 4],
    },
    Shadow {
        win_radius: u64,
        caster_radius: u64,
        blur: u64,
        sx: u64,
        sy: u64,
        offsets: [u64; 4],
        color: [u32; 4],
        dims: [i32; 4],
    },
}

struct CornerRects {
    dst: [Rectangle<i32, Physical>; 4],
    dims: [i32; 4],
}

thread_local! {
    static SPAN_SCRATCH: RefCell<SpanScratch> = RefCell::new(SpanScratch::new());
    static CORNER_CACHE: RefCell<HashMap<CornerCacheKey, [PixmanTexture; 4]>> =
        RefCell::new(HashMap::new());
}

#[inline]
fn f64_bits(v: f64) -> u64 {
    if v == 0. { 0.0_f64.to_bits() } else { v.to_bits() }
}

#[inline]
fn color_bits(c: [f32; 4]) -> [u32; 4] {
    c.map(|v| if v == 0. { 0.0_f32.to_bits() } else { v.to_bits() })
}

#[inline]
fn is_integer_rect(rect: Rectangle<f64, Physical>) -> bool {
    rect.loc.x.fract() == 0.
        && rect.loc.y.fract() == 0.
        && rect.size.w.fract() == 0.
        && rect.size.h.fract() == 0.
}

#[inline]
fn to_alpha_u8(coverage: f64) -> u8 {
    (coverage * 255.).round() as u8
}

#[inline]
fn shape_opaque_bands(
    shape: Shape,
    dst_loc: Point<i32, Physical>,
) -> [Option<Rectangle<i32, Physical>>; 2] {
    let rect = shape.rect;
    let rx = shape.radius * shape.scale.x;
    let ry = shape.radius * shape.scale.y;
    let mut band_h = inward_opaque_region(Rectangle::new(
        (rect.loc.x + rx, rect.loc.y).into(),
        ((rect.size.w - 2. * rx).max(0.), rect.size.h).into(),
    ));
    if let Some(band) = &mut band_h {
        band.loc -= dst_loc;
    }
    let mut band_v = inward_opaque_region(Rectangle::new(
        (rect.loc.x, rect.loc.y + ry).into(),
        (rect.size.w, (rect.size.h - 2. * ry).max(0.)).into(),
    ));
    if let Some(band) = &mut band_v {
        band.loc -= dst_loc;
    }
    [band_h, band_v]
}

#[inline]
fn damage_inside_bands(
    damage: &[Rectangle<i32, Physical>],
    bands: [Option<Rectangle<i32, Physical>>; 2],
) -> bool {
    damage.iter().all(|rect| {
        bands[0].is_some_and(|band| band.contains_rect(*rect))
            || bands[1].is_some_and(|band| band.contains_rect(*rect))
    })
}

#[inline]
fn intersect_straight(
    a: (f64, f64, f64, f64),
    b: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    (a.0.max(b.0), a.1.min(b.1), a.2.max(b.2), a.3.min(b.3))
}

#[inline]
fn straight_pixel_range(min_phys: f64, max_phys: f64, dst_origin: i32) -> (i32, i32) {
    if min_phys > max_phys {
        return (0, 0);
    }
    let start = (min_phys - 0.5 - f64::from(dst_origin)).ceil() as i32;
    let end = (max_phys - 0.5 - f64::from(dst_origin)).floor() as i32 + 1;
    if end <= start { (0, 0) } else { (start, end) }
}

fn compute_corner_rects(
    outer: Rectangle<f64, Physical>,
    straight: (f64, f64, f64, f64),
) -> Option<CornerRects> {
    let outer = outer.to_i32_up();
    let ox0 = outer.loc.x;
    let oy0 = outer.loc.y;
    let ox1 = ox0 + outer.size.w;
    let oy1 = oy0 + outer.size.h;
    let (ax0, ax1) = straight_pixel_range(straight.0, straight.1, 0);
    let (ay0, ay1) = straight_pixel_range(straight.2, straight.3, 0);
    if ax0 >= ax1 || ay0 >= ay1 || ax0 <= ox0 || ax1 >= ox1 || ay0 <= oy0 || ay1 >= oy1 {
        return None;
    }
    let w_l = ax0 - ox0;
    let w_r = ox1 - ax1;
    let h_t = ay0 - oy0;
    let h_b = oy1 - ay1;
    if w_l > MAX_CORNER_TEXTURE_EXTENT
        || w_r > MAX_CORNER_TEXTURE_EXTENT
        || h_t > MAX_CORNER_TEXTURE_EXTENT
        || h_b > MAX_CORNER_TEXTURE_EXTENT
    {
        return None;
    }
    Some(CornerRects {
        dst: [
            Rectangle::new((ox0, oy0).into(), (w_l, h_t).into()),
            Rectangle::new((ax1, oy0).into(), (w_r, h_t).into()),
            Rectangle::new((ox0, ay1).into(), (w_l, h_b).into()),
            Rectangle::new((ax1, ay1).into(), (w_r, h_b).into()),
        ],
        dims: [w_l, w_r, h_t, h_b],
    })
}

fn rasterize_corner_texture(
    renderer: &mut PixmanRenderer,
    rect: Rectangle<i32, Physical>,
    color: [f32; 4],
    coverage: &impl Fn(f64, f64) -> f64,
) -> Result<PixmanTexture, PixmanError> {
    let w = rect.size.w;
    let h = rect.size.h;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let py = f64::from(rect.loc.y + y) + 0.5;
        let row = (y * w * 4) as usize;
        for x in 0..w {
            let alpha_u8 = to_alpha_u8(coverage(f64::from(rect.loc.x + x) + 0.5, py));
            if alpha_u8 == 0 {
                continue;
            }
            let f = f32::from(alpha_u8) / 255.;
            let a = (color[3] * f * 255.).round().clamp(0., 255.) as u8;
            if a == 0 {
                continue;
            }
            let r = ((color[0] * f * 255.).round().clamp(0., 255.) as u8).min(a);
            let g = ((color[1] * f * 255.).round().clamp(0., 255.) as u8).min(a);
            let b = ((color[2] * f * 255.).round().clamp(0., 255.) as u8).min(a);
            let word = (u32::from(a) << 24)
                | (u32::from(r) << 16)
                | (u32::from(g) << 8)
                | u32::from(b);
            let idx = row + (x * 4) as usize;
            pixels[idx..idx + 4].copy_from_slice(&word.to_ne_bytes());
        }
    }
    renderer.import_memory(&pixels, Fourcc::Argb8888, (w, h).into(), false)
}

fn get_or_build_corners(
    frame: &mut PixmanFrame<'_, '_>,
    key: CornerCacheKey,
    rects: &[Rectangle<i32, Physical>; 4],
    color: [f32; 4],
    coverage: &impl Fn(f64, f64) -> f64,
) -> Result<[PixmanTexture; 4], PixmanError> {
    if let Some(cached) = CORNER_CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return Ok(cached);
    }
    let textures = {
        let mut renderer = frame.renderer();
        let r = renderer.as_mut();
        [
            rasterize_corner_texture(r, rects[0], color, coverage)?,
            rasterize_corner_texture(r, rects[1], color, coverage)?,
            rasterize_corner_texture(r, rects[2], color, coverage)?,
            rasterize_corner_texture(r, rects[3], color, coverage)?,
        ]
    };
    CORNER_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_CORNER_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, textures.clone());
    });
    Ok(textures)
}

fn scan_2d(
    scratch: &mut SpanScratch,
    dst: Point<i32, Physical>,
    x0: i32,
    x1: i32,
    y0: i32,
    y1: i32,
    coverage: &impl Fn(f64, f64) -> f64,
) {
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        let py = f64::from(dst.y + y) + 0.5;
        let mut start = x0;
        let mut previous = 0u8;
        for x in x0..x1 {
            let alpha = to_alpha_u8(coverage(f64::from(dst.x + x) + 0.5, py));
            if alpha != previous {
                if previous != 0 {
                    scratch.push(
                        previous,
                        Rectangle::new((start, y).into(), (x - start, 1).into()),
                    );
                }
                start = x;
                previous = alpha;
            }
        }
        if previous != 0 {
            scratch.push(
                previous,
                Rectangle::new((start, y).into(), (x1 - start, 1).into()),
            );
        }
    }
}

#[inline]
fn record_corner_damage(
    scratch: &mut SpanScratch,
    corner_idx: usize,
    corner_dst: Rectangle<i32, Physical>,
    dst: Point<i32, Physical>,
    x0: i32,
    x1: i32,
    y0: i32,
    y1: i32,
) {
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let phys = Rectangle::new((dst.x + x0, dst.y + y0).into(), (x1 - x0, y1 - y0).into());
    if let Some(inter) = phys.intersection(corner_dst) {
        scratch.corner_damage[corner_idx].push(Rectangle::new(
            inter.loc - corner_dst.loc,
            inter.size,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_vertical_strip(
    scratch: &mut SpanScratch,
    dst: Point<i32, Physical>,
    x0: i32,
    x1: i32,
    ry0: i32,
    ry1: i32,
    iy0: i32,
    iy1: i32,
    top_corner: Option<(usize, Rectangle<i32, Physical>)>,
    bot_corner: Option<(usize, Rectangle<i32, Physical>)>,
    coverage: &impl Fn(f64, f64) -> f64,
) {
    if x0 >= x1 || ry0 >= ry1 {
        return;
    }
    if iy0 < iy1 {
        let top_end = ry1.min(iy0);
        if ry0 < top_end {
            if let Some((idx, corner_dst)) = top_corner {
                record_corner_damage(scratch, idx, corner_dst, dst, x0, x1, ry0, top_end);
            } else {
                scan_2d(scratch, dst, x0, x1, ry0, top_end, coverage);
            }
        }
        let sy0 = ry0.max(iy0);
        let sy1 = ry1.min(iy1);
        if sy0 < sy1 {
            let sample_y = f64::from(dst.y + sy0) + 0.5;
            let height = sy1 - sy0;
            let mut start = x0;
            let mut previous = 0u8;
            for x in x0..x1 {
                let alpha = to_alpha_u8(coverage(f64::from(dst.x + x) + 0.5, sample_y));
                if alpha != previous {
                    if previous != 0 {
                        scratch.push(
                            previous,
                            Rectangle::new((start, sy0).into(), (x - start, height).into()),
                        );
                    }
                    start = x;
                    previous = alpha;
                }
            }
            if previous != 0 {
                scratch.push(
                    previous,
                    Rectangle::new((start, sy0).into(), (x1 - start, height).into()),
                );
            }
        }
        let bot_start = ry0.max(iy1);
        if bot_start < ry1 {
            if let Some((idx, corner_dst)) = bot_corner {
                record_corner_damage(scratch, idx, corner_dst, dst, x0, x1, bot_start, ry1);
            } else {
                scan_2d(scratch, dst, x0, x1, bot_start, ry1, coverage);
            }
        }
        return;
    }
    scan_2d(scratch, dst, x0, x1, ry0, ry1, coverage);
}

// Pixman's software path groups equal-coverage runs; the GLES path evaluates the mask in its shader.
// Straight edge bands are 1D (evaluated once per row or column); solid-color integer-aligned corners
// blit pre-rasterized shared ARGB8888 corner textures instead of issuing dozens of tiny draw_solid calls.
fn draw_solid_with_corners(
    frame: &mut PixmanFrame<'_, '_>,
    draw: &Draw<'_>,
    shape: Shape,
    fill: bool,
    straight: (f64, f64, f64, f64),
    color: [f32; 4],
    corner_cache: Option<(CornerCacheKey, CornerRects)>,
    coverage: impl Fn(f64, f64) -> f64,
) -> Result<(), PixmanError> {
    let corners = match corner_cache {
        Some((key, rects)) => {
            let textures = get_or_build_corners(frame, key, &rects.dst, color, &coverage)?;
            Some((rects.dst, textures))
        }
        None => None,
    };
    let bands = shape_opaque_bands(shape, draw.dst.loc);
    let base_color = Color32F::from(color);
    SPAN_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.clear_all();
        let mut edges = std::mem::take(&mut scratch.edges);
        edges.clear();
        edges.extend_from_slice(draw.damage);

        for band in bands.into_iter().flatten() {
            if fill {
                for &damage in &edges {
                    if let Some(inter) = damage.intersection(band) {
                        scratch.push(255, inter);
                    }
                }
            }
            edges = Rectangle::subtract_rects_many_in_place(edges, [band]);
        }

        let (ix0, ix1) = straight_pixel_range(straight.0, straight.1, draw.dst.loc.x);
        let (iy0, iy1) = straight_pixel_range(straight.2, straight.3, draw.dst.loc.y);
        let dst = draw.dst.loc;
        let corner_dsts = corners.as_ref().map(|(dsts, _)| *dsts);

        for rect in &edges {
            let rx0 = rect.loc.x;
            let rx1 = rect.loc.x + rect.size.w;
            let ry0 = rect.loc.y;
            let ry1 = rect.loc.y + rect.size.h;
            if ix0 < ix1 {
                let left_end = rx1.min(ix0);
                if rx0 < left_end {
                    scan_vertical_strip(
                        &mut scratch,
                        dst,
                        rx0,
                        left_end,
                        ry0,
                        ry1,
                        iy0,
                        iy1,
                        corner_dsts.map(|d| (0, d[0])),
                        corner_dsts.map(|d| (2, d[2])),
                        &coverage,
                    );
                }
                let sx0 = rx0.max(ix0);
                let sx1 = rx1.min(ix1);
                if sx0 < sx1 {
                    let sample_x = f64::from(dst.x + sx0) + 0.5;
                    let width = sx1 - sx0;
                    let mut start = ry0;
                    let mut previous = 0u8;
                    for y in ry0..ry1 {
                        let alpha = to_alpha_u8(coverage(sample_x, f64::from(dst.y + y) + 0.5));
                        if alpha != previous {
                            if previous != 0 {
                                scratch.push(
                                    previous,
                                    Rectangle::new(
                                        (sx0, start).into(),
                                        (width, y - start).into(),
                                    ),
                                );
                            }
                            start = y;
                            previous = alpha;
                        }
                    }
                    if previous != 0 {
                        scratch.push(
                            previous,
                            Rectangle::new((sx0, start).into(), (width, ry1 - start).into()),
                        );
                    }
                }
                let right_start = rx0.max(ix1);
                if right_start < rx1 {
                    scan_vertical_strip(
                        &mut scratch,
                        dst,
                        right_start,
                        rx1,
                        ry0,
                        ry1,
                        iy0,
                        iy1,
                        corner_dsts.map(|d| (1, d[1])),
                        corner_dsts.map(|d| (3, d[3])),
                        &coverage,
                    );
                }
            } else {
                scan_vertical_strip(
                    &mut scratch,
                    dst,
                    rx0,
                    rx1,
                    ry0,
                    ry1,
                    iy0,
                    iy1,
                    None,
                    None,
                    &coverage,
                );
            }
        }
        scratch.edges = edges;
        let res = scratch.drain_each(|alpha, damage| {
            frame.draw_solid(draw.dst, damage, base_color * (f32::from(alpha) / 255.))
        });
        if let Some((dsts, textures)) = &corners {
            let mut corner_res = res;
            for i in 0..4 {
                if corner_res.is_ok() && !scratch.corner_damage[i].is_empty() {
                    let c_dst = dsts[i];
                    let src = Rectangle::from_size(
                        (f64::from(c_dst.size.w), f64::from(c_dst.size.h)).into(),
                    );
                    corner_res = frame.render_texture_from_to(
                        &textures[i],
                        src,
                        c_dst,
                        &scratch.corner_damage[i],
                        &[],
                        Transform::Normal,
                        1.0,
                    );
                }
                scratch.corner_damage[i].clear();
            }
            corner_res
        } else {
            res
        }
    })
}

fn for_each_shape_span<E>(
    draw: &Draw<'_>,
    shape: Shape,
    fill: bool,
    straight: (f64, f64, f64, f64),
    coverage: impl Fn(f64, f64) -> f64,
    emit: impl FnMut(u8, &[Rectangle<i32, Physical>]) -> Result<(), E>,
) -> Result<(), E> {
    let bands = shape_opaque_bands(shape, draw.dst.loc);
    SPAN_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.clear_all();
        let mut edges = std::mem::take(&mut scratch.edges);
        edges.clear();
        edges.extend_from_slice(draw.damage);

        for band in bands.into_iter().flatten() {
            if fill {
                for &damage in &edges {
                    if let Some(inter) = damage.intersection(band) {
                        scratch.push(255, inter);
                    }
                }
            }
            edges = Rectangle::subtract_rects_many_in_place(edges, [band]);
        }

        let (ix0, ix1) = straight_pixel_range(straight.0, straight.1, draw.dst.loc.x);
        let (iy0, iy1) = straight_pixel_range(straight.2, straight.3, draw.dst.loc.y);
        let dst = draw.dst.loc;

        for rect in &edges {
            let rx0 = rect.loc.x;
            let rx1 = rect.loc.x + rect.size.w;
            let ry0 = rect.loc.y;
            let ry1 = rect.loc.y + rect.size.h;
            if ix0 < ix1 {
                let left_end = rx1.min(ix0);
                if rx0 < left_end {
                    scan_vertical_strip(
                        &mut scratch,
                        dst,
                        rx0,
                        left_end,
                        ry0,
                        ry1,
                        iy0,
                        iy1,
                        None,
                        None,
                        &coverage,
                    );
                }
                let sx0 = rx0.max(ix0);
                let sx1 = rx1.min(ix1);
                if sx0 < sx1 {
                    let sample_x = f64::from(dst.x + sx0) + 0.5;
                    let width = sx1 - sx0;
                    let mut start = ry0;
                    let mut previous = 0u8;
                    for y in ry0..ry1 {
                        let alpha = to_alpha_u8(coverage(sample_x, f64::from(dst.y + y) + 0.5));
                        if alpha != previous {
                            if previous != 0 {
                                scratch.push(
                                    previous,
                                    Rectangle::new(
                                        (sx0, start).into(),
                                        (width, y - start).into(),
                                    ),
                                );
                            }
                            start = y;
                            previous = alpha;
                        }
                    }
                    if previous != 0 {
                        scratch.push(
                            previous,
                            Rectangle::new((sx0, start).into(), (width, ry1 - start).into()),
                        );
                    }
                }
                let right_start = rx0.max(ix1);
                if right_start < rx1 {
                    scan_vertical_strip(
                        &mut scratch,
                        dst,
                        right_start,
                        rx1,
                        ry0,
                        ry1,
                        iy0,
                        iy1,
                        None,
                        None,
                        &coverage,
                    );
                }
            } else {
                scan_vertical_strip(
                    &mut scratch,
                    dst,
                    rx0,
                    rx1,
                    ry0,
                    ry1,
                    iy0,
                    iy1,
                    None,
                    None,
                    &coverage,
                );
            }
        }
        scratch.edges = edges;
        scratch.drain_each(emit)
    })
}

impl AppearanceRenderer for PixmanRenderer {
    type BlurPrograms = std::convert::Infallible;
    fn blur_programs(&mut self) -> Result<Option<Self::BlurPrograms>, Self::Error> {
        Ok(None)
    }
    fn capture_blur(
        _: &mut Self::Frame<'_, '_>,
        blur: &super::super::background::BlurElement<Self>,
        _: &UserDataMap,
    ) -> Result<(), Self::Error> {
        match blur.programs {}
    }
    fn draw_blur(
        _: &mut Self::Frame<'_, '_>,
        blur: &super::super::background::BlurElement<Self>,
        _: &[Rectangle<i32, Physical>],
        _: &UserDataMap,
    ) -> Result<(), Self::Error> {
        match blur.programs {}
    }
    type Programs = ();
    fn capture_background(
        _: &mut Self::Frame<'_, '_>,
        _: Option<super::super::background::FrameImage<Self>>,
        _: Rectangle<i32, Physical>,
        programs: &Self::BlurPrograms,
    ) -> Result<super::super::background::FrameImage<Self>, Self::Error> {
        match *programs {}
    }
    type Snapshot = (
        smithay::reexports::pixman::Image<'static, 'static>,
        smithay::backend::renderer::pixman::PixmanTexture,
    );
    fn window_snapshot(
        &mut self,
        previous: Option<Self::Snapshot>,
        image: &super::super::transition::WindowImage<Self>,
    ) -> Result<(Self::Snapshot, Self::TextureId), Self::Error> {
        super::super::transition::snapshot::pixman(self, previous, image)
    }
    fn prepare_window(
        frame: &mut Self::Frame<'_, '_>,
        image: &super::super::transition::WindowImage<Self>,
    ) -> Result<(), Self::Error> {
        let mut renderer = frame.renderer();
        image.prepare_group(renderer.as_mut())
    }
    fn appearance_programs(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn draw_surface(
        frame: &mut Self::Frame<'_, '_>,
        _: Option<&()>,
        surface: &WaylandSurfaceRenderElement<Self>,
        shape: Option<Shape>,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let base_alpha = surface.alpha() * draw.alpha;
        let render_direct = |frame: &mut Self::Frame<'_, '_>,
                             damage: &[Rectangle<i32, Physical>],
                             alpha: f32| {
            match surface.texture() {
                WaylandSurfaceTexture::Texture(texture) => frame.render_texture_from_to(
                    texture,
                    draw.src,
                    draw.dst,
                    damage,
                    &[],
                    surface.transform(),
                    alpha,
                ),
                WaylandSurfaceTexture::SolidColor(color) => {
                    frame.draw_solid(draw.dst, damage, *color * alpha)
                }
            }
        };
        let Some(shape) = shape else {
            return render_direct(frame, draw.damage, base_alpha);
        };
        let bands = shape_opaque_bands(shape, draw.dst.loc);
        if damage_inside_bands(draw.damage, bands) {
            return render_direct(frame, draw.damage, base_alpha);
        }
        let eval = shape.eval();
        for_each_shape_span(
            &draw,
            shape,
            true,
            shape.straight_bounds(),
            |px, py| eval.coverage(px, py),
            |alpha, damage| render_direct(frame, damage, base_alpha * f32::from(alpha) / 255.),
        )
    }
    fn draw_shape(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        shape: Shape,
        color: [f32; 4],
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let scaled_color = color.map(|c| c * draw.alpha);
        let bands = shape_opaque_bands(shape, draw.dst.loc);
        if damage_inside_bands(draw.damage, bands) {
            return frame.draw_solid(draw.dst, draw.damage, Color32F::from(scaled_color));
        }
        let eval = shape.eval();
        let straight = shape.straight_bounds();
        let corner_cache = (shape.radius > 0. && is_integer_rect(shape.rect))
            .then(|| compute_corner_rects(shape.rect, straight))
            .flatten()
            .map(|rects| {
                let key = CornerCacheKey::Shape {
                    radius: f64_bits(shape.radius),
                    sx: f64_bits(shape.scale.x),
                    sy: f64_bits(shape.scale.y),
                    color: color_bits(scaled_color),
                    dims: rects.dims,
                };
                (key, rects)
            });
        draw_solid_with_corners(
            frame,
            &draw,
            shape,
            true,
            straight,
            scaled_color,
            corner_cache,
            |px, py| eval.coverage(px, py),
        )
    }

    fn draw_ring(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        ring: &Ring,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let bands = shape_opaque_bands(ring.shape, draw.dst.loc);
        if damage_inside_bands(draw.damage, bands) {
            return Ok(());
        }
        let outer = ring.outer();
        let inner_eval = ring.shape.eval();
        let outer_eval = outer.eval();
        let straight = intersect_straight(ring.shape.straight_bounds(), outer.straight_bounds());
        let corner_cache = (is_integer_rect(ring.shape.rect) && is_integer_rect(outer.rect))
            .then(|| compute_corner_rects(outer.rect, straight))
            .flatten()
            .map(|rects| {
                let key = CornerCacheKey::Ring {
                    radius: f64_bits(ring.shape.radius),
                    width: f64_bits(ring.width),
                    sx: f64_bits(ring.shape.scale.x),
                    sy: f64_bits(ring.shape.scale.y),
                    color: color_bits(ring.color),
                    dims: rects.dims,
                };
                (key, rects)
            });
        draw_solid_with_corners(
            frame,
            &draw,
            ring.shape,
            false,
            straight,
            ring.color,
            corner_cache,
            |px, py| {
                let inner = inner_eval.coverage(px, py);
                if inner == 1. {
                    0.
                } else {
                    let outer = outer_eval.coverage(px, py);
                    ((outer - inner) / (1. - inner)).clamp(0., 1.)
                }
            },
        )
    }

    fn draw_shadow(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        shadow: &Shadow,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let bands = shape_opaque_bands(shadow.window_shape, draw.dst.loc);
        if damage_inside_bands(draw.damage, bands) {
            return Ok(());
        }
        let win_eval = shadow.window_shape.eval();
        let caster_eval = shadow.caster.eval();
        let blur = shadow.blur;
        let inv_blur = if blur > 0. { 1. / blur } else { 0. };
        let caster_straight = if blur <= 0. {
            shadow.caster.straight_bounds()
        } else {
            shadow.caster.straight_sdf_bounds()
        };
        let straight = intersect_straight(shadow.window_shape.straight_bounds(), caster_straight);
        let corner_cache = (is_integer_rect(shadow.window_shape.rect)
            && is_integer_rect(shadow.caster.rect))
        .then(|| compute_corner_rects(shadow.outer_rect(), straight))
        .flatten()
        .map(|rects| {
            let w = shadow.window_shape.rect;
            let c = shadow.caster.rect;
            let key = CornerCacheKey::Shadow {
                win_radius: f64_bits(shadow.window_shape.radius),
                caster_radius: f64_bits(shadow.caster.radius),
                blur: f64_bits(blur),
                sx: f64_bits(shadow.window_shape.scale.x),
                sy: f64_bits(shadow.window_shape.scale.y),
                offsets: [
                    f64_bits(c.loc.x - w.loc.x),
                    f64_bits((c.loc.x + c.size.w) - (w.loc.x + w.size.w)),
                    f64_bits(c.loc.y - w.loc.y),
                    f64_bits((c.loc.y + c.size.h) - (w.loc.y + w.size.h)),
                ],
                color: color_bits(shadow.color),
                dims: rects.dims,
            };
            (key, rects)
        });
        draw_solid_with_corners(
            frame,
            &draw,
            shadow.window_shape,
            false,
            straight,
            shadow.color,
            corner_cache,
            |px, py| {
                let inner = win_eval.coverage(px, py);
                if inner >= 1. {
                    return 0.;
                }
                let falloff = if blur <= 0. {
                    caster_eval.coverage(px, py)
                } else {
                    let dist = caster_eval.distance(px, py);
                    if dist >= blur {
                        0.
                    } else if dist <= 0. {
                        1.
                    } else {
                        let t = 1. - dist * inv_blur;
                        t * t * t
                    }
                };
                (falloff * (1. - inner)).clamp(0., 1.)
            },
        )
    }

    fn draw_dock_transition(
        frame: &mut Self::Frame<'_, '_>,
        _: Option<&()>,
        texture: &Self::TextureId,
        source_size: smithay::utils::Size<i32, BufferCoord>,
        spec: super::super::transition::dock::Spec<Physical>,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        use super::super::DockAnimation;
        if draw.alpha <= 0.
            || draw.dst.is_empty()
            || source_size.is_empty()
            || draw.damage.is_empty()
        {
            return Ok(());
        }
        if spec.style == DockAnimation::Scale {
            return frame.render_texture_from_to(
                texture,
                Rectangle::from_size((f64::from(source_size.w), f64::from(source_size.h)).into()),
                draw.dst,
                draw.damage,
                &[],
                Transform::Normal,
                draw.alpha,
            );
        }

        let mut slice_damage = Vec::with_capacity(draw.damage.len());
        if spec.style == DockAnimation::Vortex || !spec.edge.is_horizontal() {
            let bounds = spec.bounds();
            let (y_min, y_max) = (bounds.loc.y, bounds.loc.y + bounds.size.h);
            let max_src_y = f64::from((source_size.h - 1).max(0));
            for local_y in 0..draw.dst.size.h {
                let py0 = f64::from(draw.dst.loc.y + local_y);
                let py1 = py0 + 1.;
                if py1 <= y_min || py0 >= y_max {
                    continue;
                }
                if !draw
                    .damage
                    .iter()
                    .any(|d| d.loc.y <= local_y && local_y < d.loc.y + d.size.h)
                {
                    continue;
                }
                let sample_y = (py0 + 0.5).clamp(y_min, y_max);
                let sampled = if spec.style == DockAnimation::Vortex {
                    spec.sample_vortex_row(sample_y)
                } else {
                    spec.sample_slice(sample_y)
                };
                let Some((x_left, x_right, v_tex)) = sampled else {
                    continue;
                };
                let sx0 = x_left.floor() as i32;
                let sx1 = x_right.ceil() as i32;
                if sx1 <= sx0 {
                    continue;
                }
                let row_dst = Rectangle::new(
                    (sx0, draw.dst.loc.y + local_y).into(),
                    (sx1 - sx0, 1).into(),
                );
                slice_damage.clear();
                for d in draw.damage {
                    let phys_d = Rectangle::new(d.loc + draw.dst.loc, d.size);
                    if let Some(inter) = phys_d.intersection(row_dst) {
                        slice_damage.push(Rectangle::new(inter.loc - row_dst.loc, inter.size));
                    }
                }
                if slice_damage.is_empty() {
                    continue;
                }
                let src_y = (v_tex * max_src_y).clamp(0., max_src_y);
                let row_src =
                    Rectangle::new((0., src_y).into(), (f64::from(source_size.w), 1.).into());
                frame.render_texture_from_to(
                    texture,
                    row_src,
                    row_dst,
                    &slice_damage,
                    &[],
                    Transform::Normal,
                    draw.alpha,
                )?;
            }
        } else {
            let max_src_x = f64::from((source_size.w - 1).max(0));
            for local_x in 0..draw.dst.size.w {
                let px0 = f64::from(draw.dst.loc.x + local_x);
                let px1 = px0 + 1.;
                if px1 <= spec.flow_min || px0 >= spec.flow_max {
                    continue;
                }
                if !draw
                    .damage
                    .iter()
                    .any(|d| d.loc.x <= local_x && local_x < d.loc.x + d.size.w)
                {
                    continue;
                }
                let sample_x = (px0 + 0.5).clamp(spec.flow_min, spec.flow_max);
                let Some((y_top, y_bot, u_tex)) = spec.sample_slice(sample_x) else {
                    continue;
                };
                let sy0 = y_top.floor() as i32;
                let sy1 = y_bot.ceil() as i32;
                if sy1 <= sy0 {
                    continue;
                }
                let col_dst = Rectangle::new(
                    (draw.dst.loc.x + local_x, sy0).into(),
                    (1, sy1 - sy0).into(),
                );
                slice_damage.clear();
                for d in draw.damage {
                    let phys_d = Rectangle::new(d.loc + draw.dst.loc, d.size);
                    if let Some(inter) = phys_d.intersection(col_dst) {
                        slice_damage.push(Rectangle::new(inter.loc - col_dst.loc, inter.size));
                    }
                }
                if slice_damage.is_empty() {
                    continue;
                }
                let src_x = (u_tex * max_src_x).clamp(0., max_src_x);
                let col_src =
                    Rectangle::new((src_x, 0.).into(), (1., f64::from(source_size.h)).into());
                frame.render_texture_from_to(
                    texture,
                    col_src,
                    col_dst,
                    &slice_damage,
                    &[],
                    Transform::Normal,
                    draw.alpha,
                )?;
            }
        }
        Ok(())
    }
}
