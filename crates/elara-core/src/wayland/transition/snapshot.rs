use super::WindowImage;
use crate::wayland::background::{texture_capacity, texture_limit};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, ExportMem, Frame, ImportMem, Offscreen, Renderer, Texture,
            gles::{GlesError, GlesRenderer, GlesTexture},
            pixman::{PixmanError, PixmanRenderer, PixmanTexture},
        },
    },
    utils::{Rectangle, Transform},
};

pub(in crate::wayland) fn gles(
    renderer: &mut GlesRenderer,
    previous: Option<GlesTexture>,
    image: &WindowImage<GlesRenderer>,
) -> Result<(GlesTexture, GlesTexture), GlesError> {
    let bounds = image.bounds;
    let size = bounds.size;
    let capacity = texture_capacity((size.w, size.h).into());
    let limit = texture_limit((size.w, size.h).into());
    let mut target = match previous.filter(|target| {
        target.width() >= size.w as u32
            && target.height() >= size.h as u32
            && target.width() <= limit.w as u32
            && target.height() <= limit.h as u32
    }) {
        Some(target) => target,
        None => renderer.create_buffer(Fourcc::Argb8888, capacity)?,
    };
    let texture = target.clone();
    let mut framebuffer = renderer.bind(&mut target)?;
    let mut frame = renderer.render(
        &mut framebuffer,
        texture
            .size()
            .to_logical(1, Transform::Normal)
            .to_physical(1),
        Transform::Normal,
    )?;
    let result = image.paint(&mut frame);
    // The snapshot and output passes share one ordered renderer context. The
    // output fence covers both passes; waiting on the CPU here is unnecessary.
    drop(frame.finish()?);
    result?;
    drop(framebuffer);
    Ok((target, texture))
}

pub(in crate::wayland) fn pixman(
    renderer: &mut PixmanRenderer,
    previous: Option<(
        smithay::reexports::pixman::Image<'static, 'static>,
        PixmanTexture,
    )>,
    image: &WindowImage<PixmanRenderer>,
) -> Result<
    (
        (
            smithay::reexports::pixman::Image<'static, 'static>,
            PixmanTexture,
        ),
        PixmanTexture,
    ),
    PixmanError,
> {
    let bounds = image.bounds;
    let capacity = texture_capacity((bounds.size.w, bounds.size.h).into());
    let limit = texture_limit((bounds.size.w, bounds.size.h).into());
    let (mut target, previous_texture) = match previous.filter(|(target, _)| {
        target.width() >= bounds.size.w as usize
            && target.height() >= bounds.size.h as usize
            && target.width() <= limit.w as usize
            && target.height() <= limit.h as usize
    }) {
        Some((target, texture)) => (target, Some(texture)),
        None => (renderer.create_buffer(Fourcc::Argb8888, capacity)?, None),
    };
    let size = (target.width() as i32, target.height() as i32).into();
    let mut framebuffer = renderer.bind(&mut target)?;
    let mut frame = renderer.render(&mut framebuffer, size, Transform::Normal)?;
    let result = image.paint(&mut frame);
    // The snapshot and output passes share one ordered renderer context. The
    // output fence covers both passes; waiting on the CPU here is unnecessary.
    drop(frame.finish()?);
    result?;
    let region = Rectangle::from_size((size.w, size.h).into());
    let mapping = renderer.copy_framebuffer(&framebuffer, region, Fourcc::Argb8888)?;
    let data = renderer.map_texture(&mapping)?;
    let texture = match previous_texture {
        Some(texture) => {
            renderer.update_memory(&texture, data, region)?;
            texture
        }
        None => renderer.import_memory(data, Fourcc::Argb8888, region.size, false)?,
    };
    drop(framebuffer);
    Ok(((target, texture.clone()), texture))
}
