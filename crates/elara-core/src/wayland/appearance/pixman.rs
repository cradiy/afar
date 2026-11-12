use super::*;
use smithay::backend::renderer::{
    Color32F, Frame, element::surface::WaylandSurfaceTexture, pixman::PixmanRenderer,
};
use std::collections::BTreeMap;

// Pixman's software path groups equal-coverage runs; the GLES path evaluates the mask in its shader.
fn spans(
    draw: &Draw<'_>,
    coverage: impl Fn(Point<f64, Physical>) -> f64,
) -> BTreeMap<u8, Vec<Rectangle<i32, Physical>>> {
    let mut spans = BTreeMap::<u8, Vec<_>>::new();
    for rect in draw.damage {
        for y in rect.loc.y..rect.loc.y + rect.size.h {
            let mut start = rect.loc.x;
            let mut previous = 0;
            for x in rect.loc.x..=rect.loc.x + rect.size.w {
                let alpha = if x == rect.loc.x + rect.size.w {
                    0
                } else {
                    (coverage(
                        (
                            f64::from(draw.dst.loc.x + x) + 0.5,
                            f64::from(draw.dst.loc.y + y) + 0.5,
                        )
                            .into(),
                    ) * 255.)
                        .round() as u8
                };
                if alpha != previous {
                    if previous != 0 {
                        spans
                            .entry(previous)
                            .or_default()
                            .push(Rectangle::new((start, y).into(), (x - start, 1).into()));
                    }
                    start = x;
                    previous = alpha;
                }
            }
        }
    }
    spans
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
        use smithay::backend::renderer::FrameContext;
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
        let spans = shape.map_or_else(
            || BTreeMap::from([(255, draw.damage.to_vec())]),
            |shape| spans(&draw, |point| shape.coverage(point)),
        );
        for (alpha, damage) in spans {
            let alpha = surface.alpha() * draw.alpha * f32::from(alpha) / 255.;
            match surface.texture() {
                WaylandSurfaceTexture::Texture(texture) => frame.render_texture_from_to(
                    texture,
                    draw.src,
                    draw.dst,
                    &damage,
                    &[],
                    surface.transform(),
                    alpha,
                )?,
                WaylandSurfaceTexture::SolidColor(color) => {
                    frame.draw_solid(draw.dst, &damage, *color * alpha)?
                }
            }
        }
        Ok(())
    }
    fn draw_ring(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        ring: &Ring,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        for (alpha, damage) in spans(&draw, |point| ring.coverage(point)) {
            frame.draw_solid(
                draw.dst,
                &damage,
                Color32F::from(ring.color) * (f32::from(alpha) / 255.),
            )?;
        }
        Ok(())
    }
}
