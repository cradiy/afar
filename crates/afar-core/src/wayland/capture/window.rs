use std::collections::HashMap;

use smithay::{
    backend::renderer::{
        Color32F,
        gles::{GlesError, GlesRenderer},
    },
    output::WeakOutput,
    utils::{Logical, Physical, Point},
    wayland::image_copy_capture::CaptureFailureReason,
};

use super::super::{
    CursorImage, OutputConfiguration, SceneElement, WaylandServer, WindowMapping,
    appearance::AppearanceRenderer,
};
use super::ImageRequest;

/// Window trees sampled before deciding whether the output needs a frame.
pub struct WindowCaptureScenes(HashMap<WindowMapping, Sample>);

struct Sample {
    configuration: OutputConfiguration,
    generation: u64,
    elements: Result<Vec<SceneElement<GlesRenderer>>, GlesError>,
}

impl WindowCaptureScenes {
    pub(crate) fn take(&mut self, target: &WindowMapping) -> Vec<SceneElement<GlesRenderer>> {
        self.0
            .remove(target)
            .expect("cursor-free captures use the sampled window tree")
            .elements
            .expect("invalid samples already failed their requests")
    }
}

impl ImageRequest {
    pub(super) fn window_damage_target(&self) -> Option<&WindowMapping> {
        self.damage.as_ref().and(self.target.as_ref())
    }
}

impl WaylandServer {
    /// Sample window trees before testing capture readiness. The same trees
    /// are rendered if their requests are admitted for this output frame.
    pub fn sample_window_captures(
        &mut self,
        identity: &WeakOutput,
        renderer: &mut GlesRenderer,
    ) -> WindowCaptureScenes {
        let mut samples = HashMap::new();
        if !self.state.capture.as_ref().is_some_and(|capture| {
            capture.pending.iter().any(|request| {
                request.output == *identity && request.window_damage_target().is_some()
            })
        }) {
            return WindowCaptureScenes(samples);
        }
        self.state.refresh_output_captures();
        let capture = self.state.capture.as_ref().unwrap();
        for request in capture
            .pending
            .iter()
            .filter(|request| request.output == *identity)
        {
            if let Some(target) = request.window_damage_target() {
                samples.entry(target.clone()).or_insert_with(|| Sample {
                    configuration: request.configuration,
                    generation: request.generation,
                    elements: self.window_capture_elements(
                        renderer,
                        target,
                        request.configuration,
                        false,
                    ),
                });
            }
        }
        let capture = self.state.capture.as_mut().unwrap();
        samples.retain(|target, sample| match &sample.elements {
            Ok(elements) => {
                capture.window_damage.observe(
                    target.clone(),
                    sample.configuration,
                    sample.generation,
                    elements,
                    Color32F::TRANSPARENT,
                );
                true
            }
            Err(error) => {
                log::warn!("Window capture import failed: {error}");
                for request in capture
                    .pending
                    .extract_if(.., |request| request.window_damage_target() == Some(target))
                {
                    request.frame.fail(CaptureFailureReason::Unknown);
                }
                false
            }
        });
        WindowCaptureScenes(samples)
    }

    pub(crate) fn window_capture_elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        target: &WindowMapping,
        configuration: OutputConfiguration,
        paint_cursor: bool,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R::TextureId: Clone + 'static,
    {
        let mut elements = Vec::new();
        if paint_cursor
            && let CursorImage::Surface { surface, hotspot } = self.cursor_image()
            && let Some(position) = self.window_capture_cursor(target, configuration)
        {
            elements.extend(
                self.surface_tree_render_elements(
                    surface,
                    renderer,
                    (position - *hotspot).to_physical(configuration.scale),
                    configuration.scale.into(),
                )?
                .into_iter()
                .map(SceneElement::Surface),
            );
        }
        let location = Point::<f64, Logical>::from((
            -f64::from(configuration.location.x),
            -f64::from(configuration.location.y),
        ))
        .to_physical(configuration.scale);
        elements.extend(
            self.surface_tree_render_elements(
                &target.id().surface,
                renderer,
                location,
                configuration.scale.into(),
            )?
            .into_iter()
            .map(SceneElement::Surface),
        );
        Ok(elements)
    }

    fn window_capture_cursor(
        &self,
        target: &WindowMapping,
        configuration: OutputConfiguration,
    ) -> Option<Point<f64, Logical>> {
        let position = self.cursor_position()?;
        let hit = self.window_under(position)?;
        if &hit.window != target.id() {
            return None;
        }
        let window = self.window(target.id())?;
        let transform = self.state.surface_transform(window.surface())?;
        Some(transform.local(position) - configuration.location.to_f64())
    }

    pub(crate) fn window_capture_cursor_offset(
        &self,
        target: &WindowMapping,
        configuration: OutputConfiguration,
        identity: &smithay::output::WeakOutput,
    ) -> Option<Point<i32, Physical>> {
        let local = self.window_capture_cursor(target, configuration)?;
        let original = self.cursor_position()?
            - self
                .state
                .readback_configuration(identity)?
                .location
                .to_f64();
        Some(
            (local - original)
                .to_physical(configuration.scale)
                .to_i32_round(),
        )
    }
}
