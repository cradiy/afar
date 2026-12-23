use std::cell::RefCell;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, BlitFrame, Color32F, Frame, FrameContext, Offscreen, Renderer, Texture,
            TextureFilter,
            gles::{
                Capability, GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture,
                Uniform, UniformName, UniformType,
            },
        },
    },
    utils::{Buffer, Physical, Rectangle, Size, Transform, user_data::UserDataMap},
};

use super::{BackdropItem, BlurElement, FrameImage, texture_capacity, texture_limit};
use crate::wayland::appearance::{Shape, gles::shape_uniforms};

#[derive(Debug, Clone)]
pub struct Programs {
    kawase_down: GlesTexProgram,
    kawase_up: GlesTexProgram,
    composite: GlesTexProgram,
    liquid_glass: GlesTexProgram,
}

pub(in crate::wayland) fn programs(
    renderer: &mut GlesRenderer,
) -> Result<Option<Programs>, GlesError> {
    if ![Capability::Blit, Capability::ExportFence]
        .iter()
        .all(|capability| renderer.capabilities().contains(capability))
    {
        return Ok(None);
    }
    if let Some(programs) = renderer.egl_context().user_data().get::<Programs>() {
        return Ok(Some(programs.clone()));
    }
    let kawase_uniforms = [
        UniformName::new("halfpixel", UniformType::_2f),
        UniformName::new("uv_min", UniformType::_2f),
        UniformName::new("uv_max", UniformType::_2f),
    ];
    let programs = Programs {
        kawase_down: renderer
            .compile_custom_texture_shader(include_str!("kawase_down.frag"), &kawase_uniforms)?,
        kawase_up: renderer
            .compile_custom_texture_shader(include_str!("kawase_up.frag"), &kawase_uniforms)?,
        composite: renderer.compile_custom_texture_shader(
            include_str!("composite.frag")
                .replace("//_SHAPE_", include_str!("../appearance/shape.glsl")),
            &[
                UniformName::new("mask_rect", UniformType::_4f),
                UniformName::new("mask_scale", UniformType::_2f),
                UniformName::new("corner_radius", UniformType::_1f),
                UniformName::new("uv_min", UniformType::_2f),
                UniformName::new("uv_max", UniformType::_2f),
            ],
        )?,
        liquid_glass: renderer.compile_custom_texture_shader(
            include_str!("liquid_glass.frag"),
            &[
                UniformName::new("tex_sharp", UniformType::_1i),
                UniformName::new("mask_rect", UniformType::_4f),
                UniformName::new("mask_scale", UniformType::_2f),
                UniformName::new("corner_radii", UniformType::_4f),
                UniformName::new("clip_rect", UniformType::_4f),
                UniformName::new("clip_radius", UniformType::_1f),
                UniformName::new("raw_bounds", UniformType::_4f),
                UniformName::new("uv0_bounds", UniformType::_4f),
                UniformName::new("uv0_span", UniformType::_2f),
                UniformName::new("uv1_bounds", UniformType::_4f),
                UniformName::new("uv1_span", UniformType::_2f),
                UniformName::new("glass_optics", UniformType::_4f),
                UniformName::new("glass_frost", UniformType::_4f),
                UniformName::new("glass_color", UniformType::_4f),
                UniformName::new("glass_tint", UniformType::_4f),
                UniformName::new("glass_specular", UniformType::_4f),
                UniformName::new("light_dir", UniformType::_2f),
            ],
        )?,
    };
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| programs.clone());
    Ok(Some(programs))
}

struct Level {
    valid: Size<i32, Buffer>,
    texture: GlesTexture,
}

impl Level {
    fn ensure<'a>(
        renderer: &mut GlesRenderer,
        slot: &'a mut Option<Self>,
        valid: Size<i32, Buffer>,
    ) -> Result<&'a mut Self, GlesError> {
        let valid: Size<i32, Buffer> = (valid.w.max(1), valid.h.max(1)).into();
        let capacity = texture_capacity(valid);
        let limit = texture_limit(valid);
        let realloc = slot.as_ref().is_none_or(|level| {
            level.texture.width() < valid.w as u32
                || level.texture.height() < valid.h as u32
                || level.texture.width() > limit.w as u32
                || level.texture.height() > limit.h as u32
        });
        if realloc {
            *slot = Some(Self {
                valid,
                texture: renderer.create_buffer(Fourcc::Argb8888, capacity)?,
            });
        } else {
            slot.as_mut().unwrap().valid = valid;
        }
        Ok(slot.as_mut().unwrap())
    }

    fn uv_metrics(&self) -> ([f32; 4], [f32; 2]) {
        let cap = self.texture.size();
        let cap_w = cap.w.max(1) as f32;
        let cap_h = cap.h.max(1) as f32;
        let valid_w = self.valid.w.max(1) as f32;
        let valid_h = self.valid.h.max(1) as f32;
        let uv_min_x = 0.5 / cap_w;
        let uv_min_y = 0.5 / cap_h;
        let uv_max_x = (valid_w - 0.5).max(0.5) / cap_w;
        let uv_max_y = (valid_h - 0.5).max(0.5) / cap_h;
        (
            [uv_min_x, uv_min_y, uv_max_x, uv_max_y],
            [valid_w / cap_w, valid_h / cap_h],
        )
    }
}

#[derive(Default)]
struct Scratch {
    sharp: Option<Level>,
    half_a: Option<Level>,
    quarter: Option<Level>,
    eighth: Option<Level>,
    result: Option<Level>,
}
type Cache = RefCell<Scratch>;

pub(in crate::wayland) fn capture_background(
    frame: &mut GlesFrame<'_, '_>,
    previous: Option<FrameImage<GlesRenderer>>,
    bounds: Rectangle<i32, Physical>,
) -> Result<FrameImage<GlesRenderer>, GlesError> {
    let transform = frame.transformation();
    let raw = transform.transform_rect_in(bounds, &frame.output_size());
    let size: Size<i32, Buffer> = (raw.size.w, raw.size.h).into();
    let capacity = texture_capacity(size);
    let limit = texture_limit(size);
    let mut texture = match previous.filter(|image| {
        image.texture.width() >= size.w as u32
            && image.texture.height() >= size.h as u32
            && image.texture.width() <= limit.w as u32
            && image.texture.height() <= limit.h as u32
    }) {
        Some(image) => image.texture,
        None => {
            let mut guard = frame.renderer();
            guard.as_mut().create_buffer(Fourcc::Argb8888, capacity)?
        }
    };
    let mut target = {
        let mut guard = frame.renderer();
        guard.as_mut().bind(&mut texture)?
    };
    drop(frame.blit_to(
        &mut target,
        raw,
        Rectangle::from_size(raw.size),
        TextureFilter::Nearest,
    )?);
    drop(target);
    Ok(FrameImage {
        texture,
        size,
        transform: transform.invert(),
    })
}

pub(in crate::wayland) fn capture(
    frame: &mut GlesFrame<'_, '_>,
    blur: &BlurElement<GlesRenderer>,
    cache: &UserDataMap,
) -> Result<(), GlesError> {
    let raw = frame
        .transformation()
        .transform_rect_in(blur.placement.bounds, &frame.output_size());
    let raw_size: Size<i32, Buffer> = (raw.size.w.max(1), raw.size.h.max(1)).into();
    let mut scratch = cache.get_or_insert(Cache::default).borrow_mut();

    if blur.placement.needs_sharp {
        {
            let mut guard = frame.renderer();
            Level::ensure(guard.as_mut(), &mut scratch.sharp, raw_size)?;
        }
        let sharp = scratch.sharp.as_mut().unwrap();
        let mut target = {
            let mut guard = frame.renderer();
            guard.as_mut().bind(&mut sharp.texture)?
        };
        let full = Rectangle::from_size((raw_size.w, raw_size.h).into());
        drop(frame.blit_to(&mut target, raw, full, TextureFilter::Nearest)?);
        drop(target);
    } else {
        scratch.sharp = None;
    }

    if !blur.placement.needs_blur {
        scratch.half_a = None;
        scratch.quarter = None;
        scratch.eighth = None;
        scratch.result = None;
        return Ok(());
    }

    let half_size: Size<i32, Buffer> = (((raw_size.w + 1) / 2).max(1), ((raw_size.h + 1) / 2).max(1)).into();
    let quarter_size: Size<i32, Buffer> =
        (((half_size.w + 1) / 2).max(1), ((half_size.h + 1) / 2).max(1)).into();
    let phys_blur = blur.placement.max_blur_radius
        * blur.placement.scale.x.max(blur.placement.scale.y) as f32;
    let use_eighth = phys_blur > 22.0 && raw_size.w >= 16 && raw_size.h >= 16;

    {
        let mut guard = frame.renderer();
        let renderer = guard.as_mut();
        Level::ensure(renderer, &mut scratch.half_a, half_size)?;
        Level::ensure(renderer, &mut scratch.quarter, quarter_size)?;
        Level::ensure(renderer, &mut scratch.result, half_size)?;
        if use_eighth {
            let eighth_size: Size<i32, Buffer> = (
                ((quarter_size.w + 1) / 2).max(1),
                ((quarter_size.h + 1) / 2).max(1),
            )
                .into();
            Level::ensure(renderer, &mut scratch.eighth, eighth_size)?;
        } else {
            scratch.eighth = None;
        }
    }

    // Blit into 1/2-res with linear filtering (already a 2x2 hardware downsample).
    {
        let half_a = scratch.half_a.as_mut().unwrap();
        let mut target = {
            let mut guard = frame.renderer();
            guard.as_mut().bind(&mut half_a.texture)?
        };
        let half_rect = Rectangle::from_size((half_size.w, half_size.h).into());
        drop(frame.blit_to(&mut target, raw, half_rect, TextureFilter::Linear)?);
        drop(target);
    }

    let mut guard = frame.renderer();
    let renderer = guard.as_mut();
    let Scratch {
        half_a,
        quarter,
        eighth,
        result,
        ..
    } = &mut *scratch;
    let half_a = half_a.as_ref().unwrap();
    let quarter = quarter.as_mut().unwrap();
    let result = result.as_mut().unwrap();

    if use_eighth {
        let eighth = eighth.as_mut().unwrap();
        let k = ((phys_blur - 4.5) / 18.0).clamp(0.75, 4.0);
        kawase_pass(renderer, &blur.programs.kawase_down, half_a, quarter, k)?;
        kawase_pass(renderer, &blur.programs.kawase_down, quarter, eighth, k)?;
        kawase_pass(renderer, &blur.programs.kawase_up, eighth, quarter, 0.5 * k)?;
        kawase_pass(renderer, &blur.programs.kawase_up, quarter, result, 0.5 * k)?;
    } else {
        let k = ((phys_blur - 2.5) / 6.0).clamp(0.35, 3.25);
        kawase_pass(renderer, &blur.programs.kawase_down, half_a, quarter, k)?;
        kawase_pass(renderer, &blur.programs.kawase_up, quarter, result, 0.5 * k)?;
    }

    Ok(())
}

fn kawase_pass(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    source: &Level,
    target_level: &mut Level,
    step_texels: f32,
) -> Result<(), GlesError> {
    let dst_cap = target_level.texture.size();
    let dst_full = Rectangle::from_size((target_level.valid.w, target_level.valid.h).into());
    let src_cap = source.texture.size();
    let (uv_bounds, _) = source.uv_metrics();

    let mut target = renderer.bind(&mut target_level.texture)?;
    let mut pass = renderer.render(&mut target, (dst_cap.w, dst_cap.h).into(), Transform::Normal)?;
    let result = (|| {
        pass.clear(Color32F::new(0., 0., 0., 0.), &[dst_full])?;
        pass.render_texture_from_to(
            &source.texture,
            Rectangle::from_size((f64::from(source.valid.w), f64::from(source.valid.h)).into()),
            dst_full,
            &[dst_full],
            &[],
            Transform::Normal,
            1.,
            Some(program),
            &[
                Uniform::new(
                    "halfpixel",
                    [
                        step_texels / src_cap.w.max(1) as f32,
                        step_texels / src_cap.h.max(1) as f32,
                    ],
                ),
                Uniform::new("uv_min", [uv_bounds[0], uv_bounds[1]]),
                Uniform::new("uv_max", [uv_bounds[2], uv_bounds[3]]),
            ],
        )
    })();
    drop(pass.finish()?);
    result
}

/// Maps logical corner radii `[TL, TR, BR, BL]` into raw framebuffer corner order
/// under `frame.transformation()`, matching `Transform::transform_rect_in` and
/// `GlesRenderer::render`'s projection matrix for all 8 transforms.
fn transform_corner_radii(transform: Transform, radii: [f32; 4]) -> [f32; 4] {
    let box_size: Size<i32, Physical> = (2, 2).into();
    let corners = [
        Rectangle::new((0, 0).into(), (1, 1).into()),
        Rectangle::new((1, 0).into(), (1, 1).into()),
        Rectangle::new((1, 1).into(), (1, 1).into()),
        Rectangle::new((0, 1).into(), (1, 1).into()),
    ];
    let mut mapped = [0.0f32; 4];
    for (idx, corner) in corners.into_iter().enumerate() {
        let r = transform.transform_rect_in(corner, &box_size);
        let slot = match (r.loc.x > 0, r.loc.y > 0) {
            (false, false) => 0,
            (true, false) => 1,
            (true, true) => 2,
            (false, true) => 3,
        };
        mapped[slot] = radii[idx];
    }
    mapped
}

/// Maps an output-space unit light direction (degrees: 0=+X right, 90=+Y down,
/// 270/-90=-Y up) into raw framebuffer orientation for all 8 transforms.
fn transform_light_dir(transform: Transform, angle_deg: f32) -> [f32; 2] {
    let rad = f64::from(angle_deg).to_radians();
    let lx = rad.cos();
    let ly = rad.sin();
    let box_size: Size<f64, Physical> = (4.0, 4.0).into();
    let probe = |x: f64, y: f64| {
        let r = transform.transform_rect_in(
            Rectangle::new((x, y).into(), (0.0, 0.0).into()),
            &box_size,
        );
        (r.loc.x, r.loc.y)
    };
    let (ox, oy) = probe(2.0, 2.0);
    let (tx, ty) = probe(2.0 + lx, 2.0 + ly);
    let dx = (tx - ox) as f32;
    let dy = (ty - oy) as f32;
    let len = (dx * dx + dy * dy).sqrt();
    if len > 1e-5 {
        [dx / len, dy / len]
    } else {
        [0.0, -1.0]
    }
}

pub(in crate::wayland) fn draw(
    frame: &mut GlesFrame<'_, '_>,
    blur: &BlurElement<GlesRenderer>,
    damage: &[Rectangle<i32, Physical>],
    cache: &UserDataMap,
) -> Result<(), GlesError> {
    let scratch = cache
        .get::<Cache>()
        .expect("blur capture precedes its first draw")
        .borrow();
    let bounds = blur.placement.bounds;
    let transform = frame.transformation();
    let output_size = frame.output_size();
    let raw_bounds = transform.transform_rect_in(bounds, &output_size);

    for item in &blur.placement.items {
        let item_damage: Vec<_> = item
            .regions
            .iter()
            .flat_map(|region| {
                let local = Rectangle::new(region.loc - bounds.loc, region.size);
                damage
                    .iter()
                    .filter_map(move |damage| damage.intersection(local))
            })
            .collect();
        if item_damage.is_empty() {
            continue;
        }
        if item.material.is_simple_blur() && blur.placement.clip_shape.is_none() {
            let level = scratch
                .result
                .as_ref()
                .expect("simple blur capture produces a blurred result texture");
            draw_simple_blur(frame, blur, item, level, &item_damage)?;
        } else {
            draw_liquid_glass(frame, blur, item, &scratch, raw_bounds, &item_damage)?;
        }
    }
    Ok(())
}

fn draw_simple_blur(
    frame: &mut GlesFrame<'_, '_>,
    blur: &BlurElement<GlesRenderer>,
    item: &BackdropItem,
    level: &Level,
    damage: &[Rectangle<i32, Physical>],
) -> Result<(), GlesError> {
    let bounds = blur.placement.bounds;
    let shape = item
        .rect
        .map(|rect| Shape {
            rect,
            scale: item.scale,
            radius: f64::from(item.material.corner_radii[0]),
        })
        .unwrap_or(Shape {
            rect: bounds.to_f64(),
            scale: 1.0.into(),
            radius: 0.,
        });
    let [mask, scale, radius] = shape_uniforms(frame, shape);
    let (uv_bounds, _) = level.uv_metrics();
    frame.render_texture_from_to(
        &level.texture,
        Rectangle::from_size(level.valid.to_f64()),
        bounds,
        damage,
        &[],
        frame.transformation().invert(),
        blur.placement.opacity,
        Some(&blur.programs.composite),
        &[
            mask,
            scale,
            radius,
            Uniform::new("uv_min", [uv_bounds[0], uv_bounds[1]]),
            Uniform::new("uv_max", [uv_bounds[2], uv_bounds[3]]),
        ],
    )
}

fn draw_liquid_glass(
    frame: &mut GlesFrame<'_, '_>,
    blur: &BlurElement<GlesRenderer>,
    item: &BackdropItem,
    scratch: &Scratch,
    raw_bounds: Rectangle<i32, Physical>,
    damage: &[Rectangle<i32, Physical>],
) -> Result<(), GlesError> {
    let bounds = blur.placement.bounds;
    let transform = frame.transformation();
    let output_size = frame.output_size().to_f64();

    let tex0 = scratch
        .result
        .as_ref()
        .or(scratch.sharp.as_ref())
        .expect("backdrop capture produces at least one texture");
    let tex1 = scratch.sharp.as_ref().unwrap_or(tex0);
    let (uv0_bounds, uv0_span) = tex0.uv_metrics();
    let (uv1_bounds, uv1_span) = tex1.uv_metrics();

    let mask_shape = item.rect.unwrap_or_else(|| bounds.to_f64());
    let raw_mask = transform.transform_rect_in(mask_shape, &output_size);
    let raw_scale = transform.transform_size(Size::<f64, Physical>::from((
        item.scale.x,
        item.scale.y,
    )));
    let radii = transform_corner_radii(transform, item.material.corner_radii);
    let light_dir = transform_light_dir(transform, item.material.light_angle_deg);

    let (clip_rect, clip_radius) = match blur.placement.clip_shape {
        Some(clip) => {
            let raw_clip = transform.transform_rect_in(clip.rect, &output_size);
            (
                [
                    raw_clip.loc.x as f32,
                    raw_clip.loc.y as f32,
                    raw_clip.size.w as f32,
                    raw_clip.size.h as f32,
                ],
                clip.radius as f32,
            )
        }
        None => ([0.0; 4], 0.0),
    };

    let (eff_frost, eff_edge_frost) =
        if !item.material.needs_blur() || blur.placement.max_blur_radius <= 1e-3 {
            (0.0, 0.0)
        } else {
            let weight = (item.material.blur_radius / blur.placement.max_blur_radius).clamp(0.0, 1.0);
            (
                item.material.frost * weight,
                item.material.edge_frost * weight,
            )
        };

    frame.render_texture_from_to_with_aux(
        &tex0.texture,
        &tex1.texture,
        Rectangle::from_size(tex0.valid.to_f64()),
        bounds,
        damage,
        &[],
        transform.invert(),
        blur.placement.opacity,
        Some(&blur.programs.liquid_glass),
        &[
            Uniform::new("tex_sharp", 1i32),
            Uniform::new(
                "mask_rect",
                [
                    raw_mask.loc.x as f32,
                    raw_mask.loc.y as f32,
                    raw_mask.size.w as f32,
                    raw_mask.size.h as f32,
                ],
            ),
            Uniform::new("mask_scale", [raw_scale.w as f32, raw_scale.h as f32]),
            Uniform::new("corner_radii", radii),
            Uniform::new("clip_rect", clip_rect),
            Uniform::new("clip_radius", clip_radius),
            Uniform::new(
                "raw_bounds",
                [
                    raw_bounds.loc.x as f32,
                    raw_bounds.loc.y as f32,
                    raw_bounds.size.w as f32,
                    raw_bounds.size.h as f32,
                ],
            ),
            Uniform::new("uv0_bounds", uv0_bounds),
            Uniform::new("uv0_span", uv0_span),
            Uniform::new("uv1_bounds", uv1_bounds),
            Uniform::new("uv1_span", uv1_span),
            Uniform::new(
                "glass_optics",
                [
                    item.material.bevel_width,
                    item.material.refraction,
                    item.material.dispersion,
                    item.material.corner_exponent,
                ],
            ),
            Uniform::new(
                "glass_frost",
                [
                    eff_frost,
                    eff_edge_frost,
                    item.material.bevel_profile.shader_id(),
                    item.material.bevel_power,
                ],
            ),
            Uniform::new(
                "glass_color",
                [
                    item.material.saturation,
                    item.material.brightness,
                    item.material.contrast,
                    item.material.noise,
                ],
            ),
            Uniform::new("glass_tint", item.material.tint),
            Uniform::new(
                "glass_specular",
                [
                    item.material.top_sheen,
                    item.material.bottom_caustic,
                    item.material.rim_width,
                    0.0,
                ],
            ),
            Uniform::new("light_dir", light_dir),
        ],
    )
}
