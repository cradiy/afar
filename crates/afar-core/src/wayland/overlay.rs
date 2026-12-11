use std::time::Instant;

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, solid::SolidColorRenderElement},
        utils::CommitCounter,
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, user_data::UserDataMap},
};

use super::{
    Appearance, RenderTarget, SceneElement,
    appearance::{AppearanceRenderer, Draw, Ring, RingElement, Shape},
    background::OverlayBlur,
    transition::Fade,
};

pub(super) const PANEL: [f32; 4] = [0.075, 0.078, 0.108, 0.96];
pub(super) const PANEL_GLASS: [f32; 4] = [0.082, 0.088, 0.126, 0.72];
pub(super) const CARD: [f32; 4] = [0.128, 0.135, 0.184, 0.90];
pub(super) const CARD_HOVER: [f32; 4] = [0.182, 0.192, 0.258, 0.95];
pub(super) const OUTLINE: [f32; 4] = [0.85, 0.87, 1., 0.16];
pub(super) const ACCENT: [f32; 4] = [0.73, 0.64, 0.99, 1.];

pub(super) fn accent_from(appearance: Appearance) -> [f32; 4] {
    let [r, g, b, a] = appearance.focus_color;
    if a > 0.01 {
        [
            (r / a).clamp(0., 1.),
            (g / a).clamp(0., 1.),
            (b / a).clamp(0., 1.),
            1.,
        ]
    } else {
        ACCENT
    }
}

pub(super) fn color(color: [f32; 4], opacity: f32) -> [f32; 4] {
    let [r, g, b, a] = color;
    let a = a * opacity;
    [r * a, g * a, b * a, a]
}

pub(super) fn start_fade(now: Instant) -> Fade {
    let mut fade = Fade::default();
    fade.integrate(now, 1.);
    fade
}

#[derive(Clone, Copy)]
pub(super) struct OverlayGeometry {
    pub origin: Point<i32, Logical>,
    pub scale: Scale<f64>,
    pub output: Option<Rectangle<i32, Physical>>,
    pub target: RenderTarget,
}

impl OverlayGeometry {
    pub fn shape(self, rect: Rectangle<f64, Logical>, radius: u32) -> Shape {
        Shape::new(rect, radius, self.origin, self.scale)
    }
}

pub(super) struct Overlay<'a, R: AppearanceRenderer> {
    pub programs: &'a R::Programs,
    pub blur: Option<&'a R::BlurPrograms>,
    pub output: Option<Rectangle<i32, Physical>>,
    pub revision: CommitCounter,
    pub target: RenderTarget,
}

impl<R: AppearanceRenderer> Overlay<'_, R> {
    pub fn has_blur(&self) -> bool {
        self.blur.is_some() && self.output.is_some()
    }

    pub fn blur(&self, slot: &OverlayBlur, shape: Shape, opacity: f32) -> Option<SceneElement<R>> {
        let (programs, output) = self.blur.zip(self.output)?;
        slot.element(programs, shape, output, opacity)
            .map(SceneElement::Blur)
    }

    pub fn fill(&self, id: &Id, shape: Shape, color: [f32; 4]) -> SceneElement<R> {
        if shape.radius == 0. {
            return SolidColorRenderElement::new(
                id.clone(),
                shape.rect.to_i32_up(),
                self.revision,
                color,
                Kind::Unspecified,
            )
            .into();
        }
        SceneElement::Overlay(OverlayQuad {
            id: id.clone(),
            shape,
            color,
            revision: self.revision,
            programs: self.programs.clone(),
        })
    }

    pub fn stroke(&self, id: &Id, shape: Shape, width: f64, color: [f32; 4]) -> SceneElement<R> {
        let stroke = Ring::overlay(id.clone(), self.revision, shape, width, color);
        SceneElement::Ring(RingElement::new(stroke, self.programs.clone(), None).unwrap())
    }
}

pub struct OverlayQuad<R: AppearanceRenderer> {
    id: Id,
    shape: Shape,
    color: [f32; 4],
    revision: CommitCounter,
    programs: R::Programs,
}

impl<R: AppearanceRenderer> OverlayQuad<R> {
    pub(super) fn new(
        id: Id,
        shape: Shape,
        color: [f32; 4],
        revision: CommitCounter,
        programs: R::Programs,
    ) -> Self {
        Self {
            id,
            shape,
            color,
            revision,
            programs,
        }
    }
}

impl<R: AppearanceRenderer> Element for OverlayQuad<R> {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.revision
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.shape.rect.to_i32_up()
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((self.shape.rect.size.w, self.shape.rect.size.h).into())
    }
    fn alpha(&self) -> f32 {
        self.color[3]
    }
}

impl<R: AppearanceRenderer> RenderElement<R> for OverlayQuad<R> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        R::draw_shape(
            frame,
            &self.programs,
            self.shape,
            self.color,
            Draw {
                src,
                dst,
                damage,
                opaque,
                alpha: 1.,
            },
        )
    }
}
