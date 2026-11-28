use super::*;
use smithay::backend::renderer::{
    Color32F, Frame, element::surface::WaylandSurfaceTexture, pixman::PixmanRenderer,
};
use std::collections::BTreeMap;

// Pixman's software path groups equal-coverage runs; the GLES path evaluates the mask in its shader.
fn spans(
    dst: Rectangle<i32, Physical>,
    damage: &[Rectangle<i32, Physical>],
    coverage: impl Fn(Point<f64, Physical>) -> f64,
) -> BTreeMap<u8, Vec<Rectangle<i32, Physical>>> {
    let mut spans = BTreeMap::<u8, Vec<_>>::new();
    for rect in damage {
        for y in rect.loc.y..rect.loc.y + rect.size.h {
            let mut start = rect.loc.x;
            let mut previous = 0;
            for x in rect.loc.x..=rect.loc.x + rect.size.w {
                let alpha = if x == rect.loc.x + rect.size.w {
                    0
                } else {
                    (coverage(
                        (
                            f64::from(dst.loc.x + x) + 0.5,
                            f64::from(dst.loc.y + y) + 0.5,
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

fn shape_spans(
    draw: &Draw<'_>,
    shape: Shape,
    fill: bool,
    coverage: impl Fn(Point<f64, Physical>) -> f64,
) -> BTreeMap<u8, Vec<Rectangle<i32, Physical>>> {
    let rect = shape.rect;
    let rx = shape.radius * shape.scale.x;
    let ry = shape.radius * shape.scale.y;
    // The straight bands are entirely inside the mask. Only rasterize the
    // damage along the curved corners and subpixel edges.
    let bands = [
        Rectangle::new(
            (rect.loc.x + rx, rect.loc.y).into(),
            ((rect.size.w - 2. * rx).max(0.), rect.size.h).into(),
        ),
        Rectangle::new(
            (rect.loc.x, rect.loc.y + ry).into(),
            (rect.size.w, (rect.size.h - 2. * ry).max(0.)).into(),
        ),
    ];
    let bands = bands
        .into_iter()
        .filter_map(inward_opaque_region)
        .map(|mut band| {
            band.loc -= draw.dst.loc;
            band
        });
    let mut edges = draw.damage.to_vec();
    let mut center = Vec::new();
    for band in bands {
        if fill {
            center.extend(edges.iter().filter_map(|damage| damage.intersection(band)));
        }
        edges = Rectangle::subtract_rects_many_in_place(edges, [band]);
    }
    let mut spans = spans(draw.dst, &edges, coverage);
    if !center.is_empty() {
        spans.entry(255).or_default().append(&mut center);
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
            |shape| shape_spans(&draw, shape, true, |point| shape.coverage(point)),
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
    fn draw_shape(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        shape: Shape,
        color: [f32; 4],
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        for (alpha, damage) in shape_spans(&draw, shape, true, |point| shape.coverage(point)) {
            frame.draw_solid(
                draw.dst,
                &damage,
                Color32F::from(color) * (draw.alpha * f32::from(alpha) / 255.),
            )?;
        }
        Ok(())
    }

    fn draw_ring(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        ring: &Ring,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        for (alpha, damage) in shape_spans(&draw, ring.shape, false, |point| ring.coverage(point)) {
            frame.draw_solid(
                draw.dst,
                &damage,
                Color32F::from(ring.color) * (f32::from(alpha) / 255.),
            )?;
        }
        Ok(())
    }

    fn draw_shadow(
        frame: &mut Self::Frame<'_, '_>,
        _: &(),
        shadow: &Shadow,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        for (alpha, damage) in
            shape_spans(&draw, shadow.window_shape, false, |point| {
                shadow.coverage(point)
            })
        {
            frame.draw_solid(
                draw.dst,
                &damage,
                Color32F::from(shadow.color) * (f32::from(alpha) / 255.),
            )?;
        }
        Ok(())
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
