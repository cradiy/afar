use std::collections::HashMap;

use smithay::{
    backend::renderer::{
        Color32F,
        element::utils::{Relocate, RelocateRenderElement},
        gles::{GlesError, GlesRenderer},
    },
    output::WeakOutput,
    utils::{Logical, Physical, Point},
    wayland::image_copy_capture::CaptureFailureReason,
};

use super::super::{CursorImage, OutputConfiguration, SceneElement, WaylandServer, WindowMapping};
use super::ImageRequest;

pub(super) type WindowScope = (WindowMapping, bool);

/// Window trees sampled before deciding whether the output needs a frame.
pub struct WindowCaptureScenes(HashMap<WindowScope, Sample>);

pub(crate) struct WindowCaptureScene {
    pub elements: Vec<SceneElement<GlesRenderer>>,
    pub named_cursor_offset: Option<Point<i32, Physical>>,
}

struct Sample {
    configuration: OutputConfiguration,
    generation: u64,
    scene: Result<WindowCaptureScene, GlesError>,
}

impl WindowCaptureScenes {
    pub(crate) fn take(
        &mut self,
        target: &WindowMapping,
        paint_cursor: bool,
    ) -> WindowCaptureScene {
        self.0
            .remove(&(target.clone(), paint_cursor))
            .expect("window captures use the sampled window tree")
            .scene
            .expect("invalid samples already failed their requests")
    }
}

impl ImageRequest {
    pub(super) fn window_scope(&self) -> Option<WindowScope> {
        self.target
            .as_ref()
            .map(|target| (target.clone(), self.paint_cursor))
    }

    pub(super) fn matches_window_scope(&self, (target, paint_cursor): &WindowScope) -> bool {
        self.target.as_ref() == Some(target) && self.paint_cursor == *paint_cursor
    }
}

impl WaylandServer {
    /// Sample window trees before testing capture readiness. The same trees
    /// are rendered if their requests are admitted for this output frame.
    pub fn sample_window_captures(
        &mut self,
        identity: &WeakOutput,
        renderer: &mut GlesRenderer,
        named: Option<&SceneElement<GlesRenderer>>,
    ) -> WindowCaptureScenes {
        let mut samples = HashMap::new();
        if !self.state.capture.as_ref().is_some_and(|capture| {
            capture
                .pending
                .iter()
                .any(|request| request.output == *identity && request.target.is_some())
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
            if let Some(scope) = request.window_scope() {
                samples.entry(scope).or_insert_with(|| Sample {
                    configuration: request.configuration,
                    generation: request.generation,
                    scene: self.window_capture_scene(renderer, request, identity, named),
                });
            }
        }
        let capture = self.state.capture.as_mut().unwrap();
        samples.retain(|scope, sample| match &sample.scene {
            Ok(scene) => {
                let history = &mut capture.window_damage;
                if let Some((cursor, offset)) = named.zip(scene.named_cursor_offset) {
                    let elements: Vec<_> = std::iter::once(RelocateRenderElement::from_element(
                        cursor,
                        offset,
                        Relocate::Relative,
                    ))
                    .chain(scene.elements.iter().map(|element| {
                        RelocateRenderElement::from_element(element, (0, 0), Relocate::Relative)
                    }))
                    .collect();
                    history.observe(
                        scope.clone(),
                        sample.configuration,
                        sample.generation,
                        &elements,
                        Color32F::TRANSPARENT,
                    );
                } else {
                    history.observe(
                        scope.clone(),
                        sample.configuration,
                        sample.generation,
                        &scene.elements,
                        Color32F::TRANSPARENT,
                    );
                }
                true
            }
            Err(error) => {
                log::warn!("Window capture import failed: {error}");
                for request in capture
                    .pending
                    .extract_if(.., |request| request.matches_window_scope(scope))
                {
                    request.frame.fail(CaptureFailureReason::Unknown);
                }
                false
            }
        });
        WindowCaptureScenes(samples)
    }

    fn window_capture_scene(
        &self,
        renderer: &mut GlesRenderer,
        request: &ImageRequest,
        identity: &WeakOutput,
        named: Option<&SceneElement<GlesRenderer>>,
    ) -> Result<WindowCaptureScene, GlesError> {
        let target = request.target.as_ref().expect("window sample has a target");
        let configuration = request.configuration;
        if let Some(window) = self.window(target.id())
            && self
                .state
                .window_blocked_for(window, super::RenderTarget::Screencast)
        {
            return Ok(WindowCaptureScene {
                elements: vec![
                    smithay::backend::renderer::element::solid::SolidColorRenderElement::new(
                        window.block_out_id.clone(),
                        smithay::utils::Rectangle::from_size(configuration.size),
                        smithay::backend::renderer::utils::CommitCounter::default(),
                        [0.0, 0.0, 0.0, 1.0],
                        smithay::backend::renderer::element::Kind::Unspecified,
                    )
                    .into(),
                ],
                named_cursor_offset: None,
            });
        }
        let mut elements = Vec::new();
        let mut named_cursor_offset = None;
        if request.paint_cursor
            && let Some(position) = self.window_capture_cursor(target, configuration)
        {
            if let CursorImage::Surface { surface, hotspot } = self.cursor_image() {
                elements.extend(
                    self.surface_tree_render_elements(
                        surface,
                        renderer,
                        (position - *hotspot).to_physical(configuration.scale),
                        configuration.scale.into(),
                    )?
                    .into_iter()
                    .map(SceneElement::CursorSurface),
                );
            } else if named.is_some() {
                let output = self
                    .state
                    .readback_configuration(identity)
                    .expect("window capture has an output");
                let original = self.cursor_position().unwrap() - output.location.to_f64();
                named_cursor_offset = Some(
                    (position - original)
                        .to_physical(configuration.scale)
                        .to_i32_round(),
                );
            }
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
        Ok(WindowCaptureScene {
            elements,
            named_cursor_offset,
        })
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
}
