use std::cell::Cell;

use smithay::{
    backend::renderer::{
        ImportAll, Renderer,
        element::{Kind, surface::WaylandSurfaceRenderElement},
        utils::{RendererSurfaceStateUserData, clear_surface_renderer_cache},
    },
    desktop::utils::SurfacePresentationFeedback,
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind as PresentationKind,
    utils::{Physical, Point, Scale},
    wayland::compositor::{SurfaceData, TraversalAction, with_states, with_surface_tree_downward},
};

use super::{ObjectId, WaylandServer, WlSurface};

impl WaylandServer {
    /// Evicts this context's surface imports and renderer-owned caches without
    /// detaching client buffers. Supports the Pixman/GLES import paths used by
    /// this crate. Context aliases share this eviction; unrelated
    /// contexts remain cached. Scene snapshots keep their own resources, so keep
    /// the renderer and in-flight snapshots alive until their fences retire.
    pub fn clear_render_cache<R>(&mut self, renderer: &mut R) -> Result<(), R::Error>
    where
        R: Renderer,
        R::TextureId: 'static,
    {
        self.state.cancel_screenshot();
        self.state.screenshot.clear_pending_frozen();
        self.state.finish_visuals();
        let context = renderer.context_id();
        for surface in self.surfaces() {
            with_states(surface, |states| {
                clear_surface_renderer_cache(states, context.clone())
            });
        }
        renderer.invalidate_caches()
    }

    /// Imports effective content for rendering, retaining its buffer until the
    /// element is dropped. The location is in output-physical coordinates.
    /// Import failure is returned to the caller; this does not signal presentation.
    pub fn surface_render_element<R>(
        &self,
        id: &ObjectId,
        renderer: &mut R,
        location: Point<f64, Physical>,
    ) -> Result<Option<WaylandSurfaceRenderElement<R>>, R::Error>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        let Some(surface) = self.surface(id) else {
            return Ok(None);
        };
        with_states(surface, |states| {
            self.render_surface_element(renderer, surface, states, location, 1.0)
        })
    }

    /// Imports a mapped surface tree in front-to-back order. Locations are
    /// output-physical; subsurface offsets are converted with the output scale.
    /// Unmapped ancestors hide their descendants. An import error rejects the
    /// whole snapshot instead of returning a partially imported tree.
    pub fn surface_tree_render_elements<R>(
        &self,
        id: &ObjectId,
        renderer: &mut R,
        location: Point<f64, Physical>,
        scale: Scale<f64>,
    ) -> Result<Vec<WaylandSurfaceRenderElement<R>>, R::Error>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        let Some(root) = self.surface(id) else {
            return Ok(Vec::new());
        };
        let mut elements = Vec::new();
        self.append_surface_tree_render_elements(
            root,
            renderer,
            (location, scale),
            1.0,
            &mut elements,
            |_, element, _| element,
        )?;
        Ok(elements)
    }

    pub(super) fn append_surface_tree_render_elements<R, E>(
        &self,
        root: &WlSurface,
        renderer: &mut R,
        (location, scale): (Point<f64, Physical>, Scale<f64>),
        opacity: f32,
        elements: &mut Vec<E>,
        mut map: impl FnMut(&SurfaceData, WaylandSurfaceRenderElement<R>, Point<f64, Physical>) -> E,
    ) -> Result<(), R::Error>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        let mut error = None;
        let failed = Cell::new(false);
        with_surface_tree_downward(
            root,
            location,
            |_, states, location| {
                if failed.get() {
                    return TraversalAction::Break;
                }
                match surface_location(states, *location, scale) {
                    Some(location) => TraversalAction::DoChildren(location),
                    None => TraversalAction::SkipChildren,
                }
            },
            |surface, states, location| {
                let Some(location) = surface_location(states, *location, scale) else {
                    return;
                };
                match self.render_surface_element(renderer, surface, states, location, opacity) {
                    Ok(Some(element)) => elements.push(map(states, element, location)),
                    Ok(None) => {}
                    Err(err) => {
                        failed.set(true);
                        error = Some(err);
                    }
                }
            },
            |_, _, _| !failed.get(),
        );
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn render_surface_element<R>(
        &self,
        renderer: &mut R,
        surface: &WlSurface,
        states: &SurfaceData,
        location: Point<f64, Physical>,
        opacity: f32,
    ) -> Result<Option<WaylandSurfaceRenderElement<R>>, R::Error>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        if self
            .state
            .dmabuf
            .unavailable_in(states, renderer.context_id().erased())
        {
            // Hardware loss after successful creation is not a client protocol
            // error. Never report pixels from this buffer as presented.
            if let Some(mut feedback) =
                SurfacePresentationFeedback::from_states(states, PresentationKind::empty())
            {
                feedback.discarded();
            }
            return Ok(None);
        }
        WaylandSurfaceRenderElement::from_surface(
            renderer,
            surface,
            states,
            location,
            opacity,
            Kind::Unspecified,
        )
    }
}

fn surface_location(
    states: &SurfaceData,
    parent: Point<f64, Physical>,
    scale: Scale<f64>,
) -> Option<Point<f64, Physical>> {
    let state = states.data_map.get::<RendererSurfaceStateUserData>()?;
    let view = state.lock().unwrap().view()?;
    Some(parent + view.offset.to_f64().to_physical(scale))
}
