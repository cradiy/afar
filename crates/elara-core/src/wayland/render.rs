use std::cell::Cell;

use smithay::{
    backend::renderer::{
        ImportAll, Renderer,
        element::{Kind, surface::WaylandSurfaceRenderElement},
        utils::RendererSurfaceStateUserData,
    },
    utils::{Physical, Point, Scale},
    wayland::compositor::{SurfaceData, TraversalAction, with_states, with_surface_tree_downward},
};

use super::{ObjectId, WaylandServer};

impl WaylandServer {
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
            WaylandSurfaceRenderElement::from_surface(
                renderer,
                surface,
                states,
                location,
                1.0,
                Kind::Unspecified,
            )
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
                match WaylandSurfaceRenderElement::from_surface(
                    renderer,
                    surface,
                    states,
                    location,
                    1.0,
                    Kind::Unspecified,
                ) {
                    Ok(Some(element)) => elements.push(element),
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
            None => Ok(elements),
        }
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
