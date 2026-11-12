use super::super::appearance::{AppearanceRenderer, RoundedSurface};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, ExportMem, Frame, ImportMem, Offscreen, Renderer, Texture,
            gles::{GlesError, GlesRenderer, GlesTexture},
            pixman::{PixmanError, PixmanRenderer, PixmanTexture},
        },
    },
    utils::{Physical, Rectangle, Scale, Transform},
};

fn paint<R: AppearanceRenderer>(
    frame: &mut R::Frame<'_, '_>,
    elements: &[RoundedSurface<R>],
    bounds: Rectangle<i32, Physical>,
    scale: Scale<f64>,
) -> Result<(), R::Error> {
    let damage = [Rectangle::from_size(bounds.size)];
    frame.clear(Color32F::new(0., 0., 0., 0.), &damage)?;
    for element in elements.iter().rev() {
        use smithay::backend::renderer::element::Element;
        let geometry = element.geometry(scale);
        let Some(visible) = geometry.intersection(bounds) else {
            continue;
        };
        let mut destination = geometry;
        destination.loc -= bounds.loc;
        let local_damage = [Rectangle::new(visible.loc - geometry.loc, visible.size)];
        // Masks are expressed in output coordinates; shifting the destination
        // must shift the window mask by the same amount in this offscreen pass.
        element.draw_translated(frame, element.src(), destination, &local_damage, bounds.loc)?;
    }
    Ok(())
}

pub(in crate::wayland) fn gles(
    renderer: &mut GlesRenderer,
    previous: Option<GlesTexture>,
    elements: &[RoundedSurface<GlesRenderer>],
    bounds: Rectangle<i32, Physical>,
    scale: Scale<f64>,
) -> Result<(GlesTexture, GlesTexture), GlesError> {
    let size = bounds.size;
    let mut target = match previous
        .filter(|target| target.width() >= size.w as u32 && target.height() >= size.h as u32)
    {
        Some(target) => target,
        None => renderer.create_buffer(
            Fourcc::Argb8888,
            (
                (f64::from(size.w) / 0.96).ceil() as i32,
                (f64::from(size.h) / 0.96).ceil() as i32,
            )
                .into(),
        )?,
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
    let result = paint::<GlesRenderer>(&mut frame, elements, bounds, scale);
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
    elements: &[RoundedSurface<PixmanRenderer>],
    bounds: Rectangle<i32, Physical>,
    scale: Scale<f64>,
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
    let (mut target, previous_texture) = match previous.filter(|(target, _)| {
        target.width() >= bounds.size.w as usize && target.height() >= bounds.size.h as usize
    }) {
        Some((target, texture)) => (target, Some(texture)),
        None => (
            renderer.create_buffer(
                Fourcc::Argb8888,
                (
                    (f64::from(bounds.size.w) / 0.96).ceil() as i32,
                    (f64::from(bounds.size.h) / 0.96).ceil() as i32,
                )
                    .into(),
            )?,
            None,
        ),
    };
    let size = (target.width() as i32, target.height() as i32).into();
    let mut framebuffer = renderer.bind(&mut target)?;
    let mut frame = renderer.render(&mut framebuffer, size, Transform::Normal)?;
    let result = paint::<PixmanRenderer>(&mut frame, elements, bounds, scale);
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
