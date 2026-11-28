use smithay::backend::renderer::{
    Frame,
    element::surface::WaylandSurfaceTexture,
    gles::{GlesPixelProgram, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType},
};

use super::*;

#[derive(Debug, Clone)]
pub struct Programs {
    texture: GlesTexProgram,
    dock: GlesTexProgram,
    solid: GlesPixelProgram,
    ring: GlesPixelProgram,
    shadow: GlesPixelProgram,
}

pub(in crate::wayland) fn shape_uniforms(
    frame: &smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    shape: Shape,
) -> [Uniform<'static>; 3] {
    let transform = frame.transformation();
    let rect = transform.transform_rect_in(shape.rect, &frame.output_size().to_f64());
    let scale = transform.transform_size(smithay::utils::Size::<f64, Physical>::from((
        shape.scale.x,
        shape.scale.y,
    )));
    [
        Uniform::new(
            "mask_rect",
            [
                rect.loc.x as f32,
                rect.loc.y as f32,
                rect.size.w as f32,
                rect.size.h as f32,
            ],
        ),
        Uniform::new("mask_scale", [scale.w as f32, scale.h as f32]),
        Uniform::new("corner_radius", shape.radius as f32),
    ]
}

impl AppearanceRenderer for GlesRenderer {
    type BlurPrograms = super::super::background::gles::Programs;
    fn blur_programs(&mut self) -> Result<Option<Self::BlurPrograms>, Self::Error> {
        super::super::background::gles::programs(self)
    }
    fn capture_blur(
        frame: &mut Self::Frame<'_, '_>,
        blur: &super::super::background::BlurElement<Self>,
        cache: &UserDataMap,
    ) -> Result<(), Self::Error> {
        super::super::background::gles::capture(frame, blur, cache)
    }
    fn draw_blur(
        frame: &mut Self::Frame<'_, '_>,
        blur: &super::super::background::BlurElement<Self>,
        damage: &[Rectangle<i32, Physical>],
        cache: &UserDataMap,
    ) -> Result<(), Self::Error> {
        super::super::background::gles::draw(frame, blur, damage, cache)
    }
    type Programs = Programs;
    fn capture_background(
        frame: &mut Self::Frame<'_, '_>,
        previous: Option<super::super::background::FrameImage<Self>>,
        bounds: Rectangle<i32, Physical>,
        _: &Self::BlurPrograms,
    ) -> Result<super::super::background::FrameImage<Self>, Self::Error> {
        super::super::background::gles::capture_background(frame, previous, bounds)
    }
    type Snapshot = smithay::backend::renderer::gles::GlesTexture;
    fn window_snapshot(
        &mut self,
        previous: Option<Self::Snapshot>,
        image: &super::super::transition::WindowImage<Self>,
    ) -> Result<(Self::Snapshot, Self::TextureId), Self::Error> {
        super::super::transition::snapshot::gles(self, previous, image)
    }
    fn prepare_window(
        frame: &mut Self::Frame<'_, '_>,
        image: &super::super::transition::WindowImage<Self>,
    ) -> Result<(), Self::Error> {
        use smithay::backend::renderer::FrameContext;
        let mut renderer = frame.renderer();
        image.prepare_group(renderer.as_mut())
    }
    fn appearance_programs(&mut self) -> Result<Programs, Self::Error> {
        if let Some(programs) = self.egl_context().user_data().get::<Programs>() {
            return Ok(programs.clone());
        }
        let uniforms = [
            UniformName::new("mask_rect", UniformType::_4f),
            UniformName::new("mask_scale", UniformType::_2f),
            UniformName::new("corner_radius", UniformType::_1f),
        ];
        let source = |source: &str| source.replace("//_SHAPE_", include_str!("shape.glsl"));
        let texture =
            self.compile_custom_texture_shader(source(include_str!("texture.frag")), &uniforms)?;
        let dock = self.compile_custom_texture_shader(
            include_str!("dock.frag"),
            &[
                UniformName::new("dst_rect", UniformType::_4f),
                UniformName::new("dock_meta", UniformType::_4f),
                UniformName::new("dock_flow", UniformType::_4f),
                UniformName::new("dock_edges", UniformType::_4f),
                UniformName::new("dock_curve", UniformType::_4f),
                UniformName::new("uv_span", UniformType::_2f),
                UniformName::new("uv_min", UniformType::_2f),
                UniformName::new("uv_max", UniformType::_2f),
            ],
        )?;
        let mut uniforms = uniforms.to_vec();
        uniforms.push(UniformName::new("fill_color", UniformType::_4f));
        let solid =
            self.compile_custom_pixel_shader(source(include_str!("solid.frag")), &uniforms)?;
        uniforms.push(UniformName::new("border_width", UniformType::_1f));
        let ring =
            self.compile_custom_pixel_shader(source(include_str!("ring.frag")), &uniforms)?;
        let shadow_uniforms = [
            UniformName::new("mask_rect", UniformType::_4f),
            UniformName::new("mask_scale", UniformType::_2f),
            UniformName::new("corner_radius", UniformType::_1f),
            UniformName::new("fill_color", UniformType::_4f),
            UniformName::new("shadow_rect", UniformType::_4f),
            UniformName::new("shadow_radius", UniformType::_1f),
            UniformName::new("blur_radius", UniformType::_1f),
        ];
        let shadow = self
            .compile_custom_pixel_shader(source(include_str!("shadow.frag")), &shadow_uniforms)?;
        let programs = Programs {
            texture,
            dock,
            solid,
            ring,
            shadow,
        };
        self.egl_context()
            .user_data()
            .insert_if_missing(|| programs.clone());
        Ok(programs)
    }
    fn draw_surface(
        frame: &mut Self::Frame<'_, '_>,
        programs: Option<&Programs>,
        surface: &WaylandSurfaceRenderElement<Self>,
        shape: Option<Shape>,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let uniforms = shape.map(|shape| shape_uniforms(frame, shape));
        match surface.texture() {
            WaylandSurfaceTexture::Texture(texture) => frame.render_texture_from_to(
                texture,
                draw.src,
                draw.dst,
                draw.damage,
                draw.opaque,
                surface.transform(),
                surface.alpha() * draw.alpha,
                programs
                    .filter(|_| shape.is_some())
                    .map(|programs| &programs.texture),
                uniforms
                    .as_ref()
                    .map_or(&[], |uniforms| uniforms.as_slice()),
            ),
            WaylandSurfaceTexture::SolidColor(color) => {
                if let Some([a, b, c]) = uniforms {
                    let uniforms = [a, b, c, Uniform::new("fill_color", color.components())];
                    frame.render_pixel_shader_to(
                        &programs.unwrap().solid,
                        draw.src,
                        draw.dst,
                        smithay::utils::Size::from((draw.dst.size.w, draw.dst.size.h)),
                        Some(draw.damage),
                        surface.alpha() * draw.alpha,
                        &uniforms,
                    )
                } else {
                    frame.draw_solid(
                        draw.dst,
                        draw.damage,
                        *color * (surface.alpha() * draw.alpha),
                    )
                }
            }
        }
    }
    fn draw_shape(
        frame: &mut Self::Frame<'_, '_>,
        programs: &Programs,
        shape: Shape,
        color: [f32; 4],
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let [a, b, c] = shape_uniforms(frame, shape);
        let uniforms = [a, b, c, Uniform::new("fill_color", color)];
        frame.render_pixel_shader_to(
            &programs.solid,
            draw.src,
            draw.dst,
            (draw.dst.size.w, draw.dst.size.h).into(),
            Some(draw.damage),
            draw.alpha,
            &uniforms,
        )
    }

    fn draw_ring(
        frame: &mut Self::Frame<'_, '_>,
        programs: &Programs,
        ring: &Ring,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let [a, b, c] = shape_uniforms(frame, ring.shape);
        let uniforms = [
            a,
            b,
            c,
            Uniform::new("fill_color", ring.color),
            Uniform::new("border_width", ring.width as f32),
        ];
        frame.render_pixel_shader_to(
            &programs.ring,
            draw.src,
            draw.dst,
            smithay::utils::Size::from((draw.dst.size.w, draw.dst.size.h)),
            Some(draw.damage),
            1.,
            &uniforms,
        )
    }

    fn draw_shadow(
        frame: &mut Self::Frame<'_, '_>,
        programs: &Programs,
        shadow: &Shadow,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        let [a, b, c] = shape_uniforms(frame, shadow.window_shape);
        let caster_rect = frame
            .transformation()
            .transform_rect_in(shadow.caster.rect, &frame.output_size().to_f64());
        let uniforms = [
            a,
            b,
            c,
            Uniform::new("fill_color", shadow.color),
            Uniform::new(
                "shadow_rect",
                [
                    caster_rect.loc.x as f32,
                    caster_rect.loc.y as f32,
                    caster_rect.size.w as f32,
                    caster_rect.size.h as f32,
                ],
            ),
            Uniform::new("shadow_radius", shadow.caster.radius as f32),
            Uniform::new("blur_radius", shadow.blur as f32),
        ];
        frame.render_pixel_shader_to(
            &programs.shadow,
            draw.src,
            draw.dst,
            smithay::utils::Size::from((draw.dst.size.w, draw.dst.size.h)),
            Some(draw.damage),
            1.,
            &uniforms,
        )
    }

    fn draw_dock_transition(
        frame: &mut Self::Frame<'_, '_>,
        programs: Option<&Programs>,
        texture: &Self::TextureId,
        source_size: smithay::utils::Size<i32, BufferCoord>,
        spec: super::super::transition::dock::Spec<Physical>,
        draw: Draw<'_>,
    ) -> Result<(), Self::Error> {
        use super::super::DockAnimation;
        use smithay::backend::renderer::Texture;
        if draw.alpha <= 0. || draw.dst.is_empty() || source_size.is_empty() {
            return Ok(());
        }
        let Some(programs) = programs else {
            return frame.render_texture_from_to(
                texture,
                draw.src,
                draw.dst,
                draw.damage,
                draw.opaque,
                Transform::Normal,
                draw.alpha,
                None,
                &[],
            );
        };
        let cap = texture.size();
        let cap_w = (cap.w as f32).max(1.);
        let cap_h = (cap.h as f32).max(1.);
        let span_u = (source_size.w as f32 / cap_w).clamp(0.0001, 1.);
        let span_v = (source_size.h as f32 / cap_h).clamp(0.0001, 1.);
        let uv_min = [0.5 / cap_w, 0.5 / cap_h];
        let uv_max = [
            ((source_size.w as f32 - 0.5).max(0.5)) / cap_w,
            ((source_size.h as f32 - 0.5).max(0.5)) / cap_h,
        ];
        let mode = match spec.style {
            DockAnimation::Genie | DockAnimation::Suck => 0.,
            DockAnimation::Scale => 1.,
            DockAnimation::Card => 2.,
            DockAnimation::Fold => 3.,
            DockAnimation::Vortex => 4.,
        };
        let uniforms = [
            Uniform::new(
                "dst_rect",
                [
                    draw.dst.loc.x as f32,
                    draw.dst.loc.y as f32,
                    draw.dst.size.w as f32,
                    draw.dst.size.h as f32,
                ],
            ),
            Uniform::new(
                "dock_meta",
                [
                    mode,
                    if spec.edge.is_horizontal() { 1. } else { 0. },
                    if spec.edge.flow_positive() { 1. } else { 0. },
                    spec.corner_radius as f32,
                ],
            ),
            Uniform::new(
                "dock_flow",
                [
                    spec.flow_min as f32,
                    spec.flow_max as f32,
                    spec.flow_param as f32,
                    spec.aux_param as f32,
                ],
            ),
            Uniform::new(
                "dock_edges",
                [
                    spec.edge_x[0] as f32,
                    spec.edge_x[1] as f32,
                    spec.edge_x[2] as f32,
                    spec.edge_x[3] as f32,
                ],
            ),
            Uniform::new(
                "dock_curve",
                [spec.curve[0] as f32, spec.curve[1] as f32, 0., 0.],
            ),
            Uniform::new("uv_span", [span_u, span_v]),
            Uniform::new("uv_min", uv_min),
            Uniform::new("uv_max", uv_max),
        ];
        frame.render_texture_from_to(
            texture,
            Rectangle::from_size((f64::from(source_size.w), f64::from(source_size.h)).into()),
            draw.dst,
            draw.damage,
            &[],
            Transform::Normal,
            draw.alpha,
            Some(&programs.dock),
            &uniforms,
        )
    }
}
