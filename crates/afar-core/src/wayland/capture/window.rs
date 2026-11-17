use smithay::utils::{Logical, Physical, Point};

use super::super::{
    CursorImage, OutputConfiguration, SceneElement, WaylandServer, WindowMapping,
    appearance::AppearanceRenderer,
};

impl WaylandServer {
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
