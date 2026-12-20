use smithay::{
    backend::renderer::{
        Color32F, Renderer,
        damage::{Error, OutputDamageTracker, RenderOutputResult},
        element::RenderElement,
    },
    utils::{Physical, Scale, Size, Transform},
};

/// Geometry supplied by the output backend after validating its active mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputGeometry {
    pub size: Size<i32, Physical>,
    pub scale: Scale<f64>,
    pub transform: Transform,
}

/// Composition history for one output. Buffer allocation and submission belong
/// to the backend; scene elements and their buffer holds belong to the caller.
#[derive(Debug)]
pub struct OutputCompositor {
    geometry: OutputGeometry,
    damage_tracker: OutputDamageTracker,
}

impl OutputCompositor {
    pub fn new(geometry: OutputGeometry) -> Self {
        Self {
            geometry,
            damage_tracker: OutputDamageTracker::new(
                geometry.size,
                geometry.scale,
                geometry.transform,
            ),
        }
    }

    pub fn geometry(&self) -> OutputGeometry {
        self.geometry
    }

    /// Changes size, scale, and transform together. A changed configuration
    /// invalidates old damage history even if the backend reports a positive age.
    pub fn configure(&mut self, geometry: OutputGeometry) {
        if self.geometry != geometry {
            *self = Self::new(geometry);
        }
    }

    /// Requires a full repaint after a discarded submission or target loss.
    pub fn invalidate(&mut self) {
        *self = Self::new(self.geometry);
    }

    /// Draws front-to-back scene elements, skipping an unchanged output.
    /// Buffer age counts successful submissions; zero means unknown contents.
    /// The caller retains elements until the returned sync point signals and
    /// invalidates history if the backend discards a rendered submission.
    /// Rendering completion does not signal Wayland frame or presentation events.
    pub fn render<R, E>(
        &mut self,
        renderer: &mut R,
        framebuffer: &mut R::Framebuffer<'_>,
        buffer_age: usize,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<RenderOutputResult<'_>, Error<R::Error>>
    where
        R: Renderer,
        E: RenderElement<R>,
    {
        self.damage_tracker
            .render_output(renderer, framebuffer, buffer_age, elements, clear_color)
    }
}
