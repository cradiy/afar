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

use super::{BlurElement, FrameImage, texture_capacity, texture_limit};
use crate::wayland::appearance::{Shape, gles::shape_uniforms};

#[derive(Debug, Clone)]
pub struct Programs {
    filter: GlesTexProgram,
    composite: GlesTexProgram,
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
    let programs = Programs {
        filter: renderer.compile_custom_texture_shader(
            include_str!("blur.frag"),
            &[
                UniformName::new("step", UniformType::_2f),
                UniformName::new("uv_min", UniformType::_2f),
                UniformName::new("uv_max", UniformType::_2f),
            ],
        )?,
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
    };
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| programs.clone());
    Ok(Some(programs))
}

struct Scratch {
    size: Size<i32, Buffer>,
    source: GlesTexture,
    horizontal: GlesTexture,
    result: GlesTexture,
}
type Cache = RefCell<Option<Scratch>>;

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
    let size: Size<i32, Buffer> = ((raw.size.w + 1) / 2, (raw.size.h + 1) / 2).into();
    let capacity = texture_capacity(size);
    let limit = texture_limit(size);
    let mut scratch = cache.get_or_insert(|| Cache::new(None)).borrow_mut();
    if scratch.as_ref().is_none_or(|scratch| {
        scratch.source.width() < size.w as u32
            || scratch.source.height() < size.h as u32
            || scratch.source.width() > limit.w as u32
            || scratch.source.height() > limit.h as u32
    }) {
        let mut guard = frame.renderer();
        let renderer = guard.as_mut();
        *scratch = Some(Scratch {
            size,
            source: renderer.create_buffer(Fourcc::Argb8888, capacity)?,
            horizontal: renderer.create_buffer(Fourcc::Argb8888, capacity)?,
            result: renderer.create_buffer(Fourcc::Argb8888, capacity)?,
        });
    }
    let scratch = scratch.as_mut().unwrap();
    scratch.size = size;
    let mut target = {
        let mut guard = frame.renderer();
        guard.as_mut().bind(&mut scratch.source)?
    };
    let full = Rectangle::from_size((size.w, size.h).into());
    // The output fence covers the blit and both filtering passes. No CPU
    // readback or wait is needed, including when the effect is recaptured.
    drop(frame.blit_to(&mut target, raw, full, TextureFilter::Linear)?);
    drop(target);
    let mut guard = frame.renderer();
    let renderer = guard.as_mut();
    let radius_scale = blur.placement.scale.x.max(blur.placement.scale.y) as f32;
    filter(
        renderer,
        &blur.programs.filter,
        &scratch.source,
        &mut scratch.horizontal,
        full,
        [radius_scale / scratch.source.width() as f32, 0.],
    )?;
    filter(
        renderer,
        &blur.programs.filter,
        &scratch.horizontal,
        &mut scratch.result,
        full,
        [0., radius_scale / scratch.horizontal.height() as f32],
    )?;

    Ok(())
}

fn filter(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    source: &GlesTexture,
    target: &mut GlesTexture,
    full: Rectangle<i32, Physical>,
    step: [f32; 2],
) -> Result<(), GlesError> {
    let mut target = renderer.bind(target)?;
    let capacity = source.size();
    let mut pass = renderer.render(
        &mut target,
        (capacity.w, capacity.h).into(),
        Transform::Normal,
    )?;
    let result = (|| {
        pass.clear(
            Color32F::new(0., 0., 0., 0.),
            &[Rectangle::from_size(full.size)],
        )?;
        pass.render_texture_from_to(
            source,
            Rectangle::from_size((f64::from(full.size.w), f64::from(full.size.h)).into()),
            full,
            &[Rectangle::from_size(full.size)],
            &[],
            Transform::Normal,
            1.,
            Some(program),
            &[
                Uniform::new("step", step),
                Uniform::new("uv_min", [0.5 / capacity.w as f32, 0.5 / capacity.h as f32]),
                Uniform::new(
                    "uv_max",
                    [
                        (full.size.w as f32 - 0.5) / capacity.w as f32,
                        (full.size.h as f32 - 0.5) / capacity.h as f32,
                    ],
                ),
            ],
        )
    })();
    drop(pass.finish()?);
    result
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
    let scratch = scratch.as_ref().unwrap();
    let texture = &scratch.result;
    let bounds = blur.placement.bounds;
    let damage: Vec<_> = blur
        .placement
        .regions
        .iter()
        .flat_map(|region| {
            let local = Rectangle::new(region.loc - bounds.loc, region.size);
            damage
                .iter()
                .filter_map(move |damage| damage.intersection(local))
        })
        .collect();
    let shape = blur.placement.shape.unwrap_or(Shape {
        rect: bounds.to_f64(),
        scale: 1.0.into(),
        radius: 0.,
    });
    let [mask, scale, radius] = shape_uniforms(frame, shape);
    let capacity = texture.size();
    frame.render_texture_from_to(
        texture,
        Rectangle::from_size(scratch.size.to_f64()),
        bounds,
        &damage,
        &[],
        frame.transformation().invert(),
        blur.placement.opacity,
        Some(&blur.programs.composite),
        &[
            mask,
            scale,
            radius,
            Uniform::new("uv_min", [0.5 / capacity.w as f32, 0.5 / capacity.h as f32]),
            Uniform::new(
                "uv_max",
                [
                    (scratch.size.w as f32 - 0.5) / capacity.w as f32,
                    (scratch.size.h as f32 - 0.5) / capacity.h as f32,
                ],
            ),
        ],
    )
}
