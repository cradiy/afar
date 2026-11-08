use smithay::{
    backend::renderer::{
        ImportAll, ImportMem, Renderer,
        element::{
            Kind, memory::MemoryRenderBufferRenderElement, render_elements,
            solid::SolidColorRenderElement, surface::WaylandSurfaceRenderElement,
        },
    },
    desktop::{
        WindowSurfaceType,
        utils::{bbox_from_surface_tree, under_from_surface_tree},
    },
    utils::{Logical, Point, Rectangle, Scale},
    wayland::{compositor::with_states, shell::xdg::SurfaceCachedState},
};

use super::{ObjectId, Resource, State, WaylandServer, Window, WindowId, WlSurface};

render_elements! {
    pub SceneElement<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Backdrop=SolidColorRenderElement,
    Cursor=MemoryRenderBufferRenderElement<R>,
}

/// An input-region hit in desktop logical coordinates. The position is relative
/// to the hit wl_surface, after subtracting placement and subsurface offsets.
#[derive(Debug)]
pub struct WindowHit {
    pub window: WindowId,
    pub surface: ObjectId,
    pub position: Point<f64, Logical>,
}

/// A scene hit owns its exact surface and desktop origin. Some input targets,
/// such as lock surfaces, do not belong to a managed window.
pub(super) struct SurfaceHit {
    pub surface: WlSurface,
    pub origin: Point<f64, Logical>,
    pub window: Option<WindowId>,
}

impl Window {
    /// Accepted desktop position of the effective window geometry's top left.
    /// Unmapping discards placement; remapping requires a new placement decision.
    pub fn location(&self) -> Option<Point<i32, Logical>> {
        self.location
    }

    /// Committed geometry clamped to the mapped surface tree's bounds, or the
    /// full bounds when the client has not supplied an intersecting hint.
    pub fn geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.mapped.then(|| {
            if self.native().is_some() {
                surface_geometry(self.surface())
            } else {
                bbox_from_surface_tree(self.surface(), (0, 0))
            }
        })
    }

    pub(super) fn surface_origin(&self) -> Point<f64, Logical> {
        self.location
            .expect("scene window has a placement")
            .to_f64()
            - self
                .geometry()
                .expect("scene window is mapped")
                .loc
                .to_f64()
    }
}

impl WaylandServer {
    /// Placed windows in front-to-back order. Protocol mapping alone does not
    /// select a placement or insert a window into the scene.
    pub fn stacked_windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.state.stacked_windows()
    }

    /// Accepts a placement for a mapped window. First placement inserts and
    /// raises its branch; moving an existing window preserves stacking. Returns
    /// whether the scene changed. Stale or unmapped targets are rejected. First
    /// placement admits constrained windows at their committed mode geometry;
    /// later owner movement is restricted to windows in stable floating mode.
    pub fn place_window(&mut self, id: &WindowId, location: Point<i32, Logical>) -> bool {
        if self.session_locked() {
            return false;
        }
        if !self.window(id).is_some_and(|window| window.mapped) {
            return false;
        }
        if self.window(id).unwrap().location.is_some()
            && !self.window(id).unwrap().accepts_floating_operation()
        {
            return false;
        }
        if self.window(id).unwrap().location == Some(location) {
            return false;
        }
        self.state.supersede_interaction(id);
        let window = self.state.windows.get_mut(&id.surface).unwrap();
        let inserted = window.location.is_none();
        window.place_mode(location);
        if inserted {
            // Insert below descendants that may already have placements.
            self.state.stacking.insert(0, id.clone());
            self.state.raise_window_branch(&id.surface);
        }
        self.state.output_update = true;
        self.state.refresh_window_popups(id);
        self.state.refresh_input_popup();
        self.state
            .refresh_pointer(smithay::backend::input::InputTime::now());
        self.state.placed_x11(id);
        if inserted {
            self.state.sync_x11_stacking();
        }
        let surface = self.state.windows[&id.surface].surface().clone();
        self.state.refresh_output_tree(&surface);
        true
    }

    /// Raises a placed window and all its placed descendants, preserving their
    /// relative order. Returns whether stacking changed; no focus is granted.
    pub fn raise_window(&mut self, id: &WindowId) -> bool {
        if self.session_locked() {
            return false;
        }
        if !self
            .window(id)
            .is_some_and(|window| window.location.is_some())
        {
            return false;
        }
        let changed = self.state.raise_window_branch(&id.surface);
        if changed {
            self.state
                .refresh_pointer(smithay::backend::input::InputTime::now());
        }
        changed
    }

    /// Imports the scene in front-to-back order. The output origin is desktop
    /// logical; scale converts the shared window origin to output physical.
    /// Output rotation belongs to OutputCompositor. Any import failure rejects
    /// the complete snapshot. Elements retain their buffers until dropped.
    pub fn scene_render_elements<R>(
        &self,
        renderer: &mut R,
        output_origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Clone + 'static,
    {
        let mut elements = Vec::new();
        self.append_cursor_elements(renderer, output_origin, scale, &mut elements)?;
        if self.session_locked() {
            if let Some(surface) = self.state.lock_surface() {
                let origin = self.state.output.as_ref().unwrap().configuration.location;
                self.append_surface_tree_render_elements(
                    surface.wl_surface(),
                    renderer,
                    (origin - output_origin).to_f64().to_physical(scale),
                    scale,
                    &mut elements,
                )?;
            }
            return Ok(elements);
        }
        if let Some((surface, origin, _)) = self.state.drag_icon() {
            self.append_surface_tree_render_elements(
                surface,
                renderer,
                (origin - output_origin.to_f64()).to_physical(scale),
                scale,
                &mut elements,
            )?;
        }
        for window in self.stacked_windows() {
            if let Some((popup, origin)) = self.state.input_popup_for_window(&window.id) {
                self.append_surface_tree_render_elements(
                    popup,
                    renderer,
                    (origin - output_origin.to_f64()).to_physical(scale),
                    scale,
                    &mut elements,
                )?;
            }
            for (popup, origin) in self.state.scene_popups(&window.id) {
                self.append_surface_tree_render_elements(
                    popup.native.wl_surface(),
                    renderer,
                    (origin - output_origin.to_f64()).to_physical(scale),
                    scale,
                    &mut elements,
                )?;
            }
            let origin = (window.surface_origin() - output_origin.to_f64()).to_physical(scale);
            self.append_surface_tree_render_elements(
                window.surface(),
                renderer,
                origin,
                scale,
                &mut elements,
            )?;
            if let Some(backdrop) = &window.mode.backdrop
                && let Some(output) = &self.state.output
            {
                elements.push(
                    SolidColorRenderElement::from_buffer(
                        backdrop,
                        (output.configuration.location - output_origin)
                            .to_f64()
                            .to_physical(scale)
                            .to_i32_round(),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    )
                    .into(),
                );
                break;
            }
        }
        Ok(elements)
    }

    /// Finds the managed window associated with the frontmost input hit.
    /// Visual opacity does not imply input coverage.
    pub fn window_under(&self, point: Point<f64, Logical>) -> Option<WindowHit> {
        self.state.window_under(point)
    }
}

impl State {
    fn stacked_windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.stacking
            .iter()
            .rev()
            .map(|id| &self.windows[&id.surface])
    }
    pub(super) fn window_under(&self, point: Point<f64, Logical>) -> Option<WindowHit> {
        let hit = self.surface_under(point)?;
        Some(WindowHit {
            window: hit.window?,
            surface: hit.surface.id(),
            position: point - hit.origin,
        })
    }

    pub(super) fn surface_under(&self, point: Point<f64, Logical>) -> Option<SurfaceHit> {
        let hit_tree =
            |root: &WlSurface, origin: Point<f64, Logical>, window: Option<&WindowId>| {
                under_from_surface_tree(
                    root,
                    point - origin,
                    (0, 0),
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                )
                .map(|(surface, offset)| SurfaceHit {
                    surface,
                    origin: origin + offset.to_f64(),
                    window: window.cloned(),
                })
            };
        if self.session_lock.active() {
            let surface = self.lock_surface()?;
            let origin = self.output.as_ref()?.configuration.location.to_f64();
            return hit_tree(surface.wl_surface(), origin, None);
        }
        for window in self.stacked_windows() {
            if let Some((popup, origin)) = self.input_popup_for_window(&window.id)
                && let Some(hit) = hit_tree(popup, origin, Some(&window.id))
            {
                return Some(hit);
            }
            for (popup, origin) in self.scene_popups(&window.id) {
                if let Some(hit) = hit_tree(popup.native.wl_surface(), origin, Some(&window.id)) {
                    return Some(hit);
                }
            }
            if let Some(hit) = hit_tree(window.surface(), window.surface_origin(), Some(&window.id))
            {
                return Some(hit);
            }
            if window.mode.backdrop.is_some()
                && self
                    .output
                    .as_ref()
                    .is_some_and(|output| output.configuration.bounds().contains(point))
            {
                return None;
            }
        }
        None
    }

    pub(super) fn raise_window_branch(&mut self, surface: &ObjectId) -> bool {
        let windows = &self.windows;
        let in_branch = |candidate: &WindowId| {
            let mut window = &windows[&candidate.surface];
            loop {
                if &window.id.surface == surface {
                    return true;
                }
                let Some(parent) = &window.parent else {
                    return false;
                };
                window = &windows[&parent.surface];
            }
        };
        let Some(last_outside) = self.stacking.iter().rposition(|id| !in_branch(id)) else {
            return false;
        };
        if !self.stacking[..last_outside].iter().any(in_branch) {
            return false;
        }
        // Only the affected branch is retained temporarily, off the frame path.
        let raised: Vec<_> = self.stacking.extract_if(.., |id| in_branch(id)).collect();
        self.stacking.extend(raised);
        self.sync_x11_stacking();
        self.output_update = true;
        true
    }
}

pub(super) fn surface_geometry(surface: &super::WlSurface) -> Rectangle<i32, Logical> {
    let bounds = bbox_from_surface_tree(surface, (0, 0));
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    })
    .and_then(|geometry| geometry.intersection(bounds))
    .unwrap_or(bounds)
}
