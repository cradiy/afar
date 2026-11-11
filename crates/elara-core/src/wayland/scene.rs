use std::ops::ControlFlow;

use smithay::wayland::shell::wlr_layer::Layer;
use smithay::{
    backend::renderer::{
        ImportAll, ImportMem, Renderer,
        element::{
            Kind,
            memory::MemoryRenderBufferRenderElement,
            render_elements,
            solid::{SolidColorBuffer, SolidColorRenderElement},
            surface::WaylandSurfaceRenderElement,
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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum SceneOwner {
    Window(WindowId),
    Layer(super::layer::LayerId),
}

impl SceneOwner {
    pub(super) fn surface(&self) -> &ObjectId {
        match self {
            Self::Window(id) => &id.surface,
            Self::Layer(id) => &id.surface,
        }
    }

    pub(super) fn window(&self) -> Option<&WindowId> {
        match self {
            Self::Window(id) => Some(id),
            Self::Layer(_) => None,
        }
    }
}

/// A scene hit owns its exact surface and desktop origin. Some input targets,
/// such as lock surfaces, do not belong to a managed window.
pub(super) struct SurfaceHit {
    pub surface: WlSurface,
    pub origin: Point<f64, Logical>,
    pub window: Option<WindowId>,
}

pub(super) enum SceneNode<'a> {
    Tree {
        surface: &'a WlSurface,
        origin: Point<f64, Logical>,
        window: Option<&'a WindowId>,
        input: bool,
    },
    Backdrop {
        buffer: &'a SolidColorBuffer,
        area: Rectangle<f64, Logical>,
        occludes_output: bool,
    },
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
        let inserted = self.window(id).unwrap().location.is_none();
        self.state.place_window_geometry(id, location);
        self.state
            .finish_window_placements(std::iter::once(id), inserted);
        true
    }

    /// Raises a placed window and all its placed descendants, preserving their
    /// relative order. Returns whether stacking changed; no focus is granted.
    pub fn raise_window(&mut self, id: &WindowId) -> bool {
        self.state.raise_window(id)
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
        self.scene_render_elements_with_cursor(renderer, output_origin, scale, true)
    }

    pub(crate) fn scene_render_elements_with_cursor<R>(
        &self,
        renderer: &mut R,
        output_origin: Point<i32, Logical>,
        scale: Scale<f64>,
        cursor: bool,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Clone + 'static,
    {
        let mut elements = Vec::new();
        let result = self.state.visit_scene_with_cursor(cursor, |node| {
            match node {
                SceneNode::Tree {
                    surface, origin, ..
                } => {
                    if let Err(error) = self.append_surface_tree_render_elements(
                        surface,
                        renderer,
                        (origin - output_origin.to_f64()).to_physical(scale),
                        scale,
                        &mut elements,
                    ) {
                        return ControlFlow::Break(Err(error));
                    }
                }
                SceneNode::Backdrop {
                    buffer,
                    area,
                    occludes_output,
                } => {
                    elements.push(
                        SolidColorRenderElement::from_buffer(
                            buffer,
                            (area.loc - output_origin.to_f64())
                                .to_physical(scale)
                                .to_i32_round(),
                            scale,
                            1.0,
                            Kind::Unspecified,
                        )
                        .into(),
                    );
                    if occludes_output {
                        return ControlFlow::Break(Ok(()));
                    }
                }
            }
            ControlFlow::Continue(())
        });
        if let ControlFlow::Break(result) = result {
            result?;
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
    pub(super) fn raise_window(&mut self, id: &WindowId) -> bool {
        if self.session_lock.active()
            || !self
                .window(id)
                .is_some_and(|window| window.location.is_some())
        {
            return false;
        }
        let changed = self.raise_window_branch(&id.surface);
        if changed {
            self.refresh_pointer(smithay::backend::input::InputTime::now());
        }
        changed
    }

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
        self.surface_under_excluding(point, None)
    }

    pub(super) fn surface_under_excluding(
        &self,
        point: Point<f64, Logical>,
        excluded: Option<&WindowId>,
    ) -> Option<SurfaceHit> {
        self.visit_scene(|node| {
            match node {
                SceneNode::Tree {
                    surface,
                    origin,
                    window,
                    input: true,
                } => {
                    if window.is_some() && window == excluded {
                        return ControlFlow::Continue(());
                    }
                    if let Some((surface, offset)) = under_from_surface_tree(
                        surface,
                        point - origin,
                        (0, 0),
                        WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                    ) {
                        return ControlFlow::Break(Some(SurfaceHit {
                            surface,
                            origin: origin + offset.to_f64(),
                            window: window.cloned(),
                        }));
                    }
                }
                SceneNode::Backdrop { area, .. } if area.contains(point) => {
                    return ControlFlow::Break(None);
                }
                _ => (),
            }
            ControlFlow::Continue(())
        })
        .break_value()
        .flatten()
    }

    pub(super) fn visit_scene<B>(
        &self,
        visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        self.visit_scene_with_cursor(true, visit)
    }

    fn visit_scene_with_cursor<B>(
        &self,
        cursor: bool,
        mut visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        if cursor
            && self.pointer_present
            && let super::CursorImage::Surface { surface, hotspot } = self.cursor_image()
        {
            visit(SceneNode::Tree {
                surface: &self.surfaces[surface],
                origin: self.pointer.current_location() - *hotspot,
                window: None,
                input: false,
            })?;
        }
        if self.session_lock.active() {
            if let Some(surface) = self.lock_surface() {
                visit(SceneNode::Tree {
                    surface: surface.wl_surface(),
                    origin: self
                        .output
                        .as_ref()
                        .unwrap()
                        .configuration
                        .location
                        .to_f64(),
                    window: None,
                    input: true,
                })?;
            }
            return ControlFlow::Continue(());
        }
        if let Some((surface, origin, _)) = self.drag_icon() {
            visit(SceneNode::Tree {
                surface,
                origin,
                window: None,
                input: false,
            })?;
        }
        for layer in [Layer::Overlay, Layer::Top] {
            for surface in self.scene_layers(layer) {
                self.visit_scene_branch(
                    surface.native.wl_surface(),
                    surface.location.unwrap().to_f64(),
                    None,
                    &mut visit,
                )?;
            }
        }
        for window in self.stacked_windows() {
            if window.is_minimized() {
                continue;
            }
            self.visit_scene_branch(
                window.surface(),
                window.surface_origin(),
                Some(&window.id),
                &mut visit,
            )?;
            if let Some(buffer) = &window.mode.backdrop
                && let Some(output) = &self.output
            {
                let mut area = output.configuration.bounds();
                if let Some(origin) = window.tiled.and_then(|tile| tile.mode_origin) {
                    area.loc = origin.to_f64();
                }
                visit(SceneNode::Backdrop {
                    buffer,
                    area,
                    occludes_output: area.contains_rect(output.configuration.bounds()),
                })?;
            }
        }
        for layer in [Layer::Bottom, Layer::Background] {
            for surface in self.scene_layers(layer) {
                self.visit_scene_branch(
                    surface.native.wl_surface(),
                    surface.location.unwrap().to_f64(),
                    None,
                    &mut visit,
                )?;
            }
        }
        ControlFlow::Continue(())
    }

    fn visit_scene_branch<B>(
        &self,
        surface: &WlSurface,
        origin: Point<f64, Logical>,
        window: Option<&WindowId>,
        visit: &mut impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        if let Some((popup, origin)) = self.input_popup_for_owner(&surface.id()) {
            visit(SceneNode::Tree {
                surface: popup,
                origin,
                window,
                input: true,
            })?;
        }
        for (popup, origin) in self.scene_popups(&surface.id()) {
            visit(SceneNode::Tree {
                surface: popup.native.wl_surface(),
                origin,
                window,
                input: true,
            })?;
        }
        visit(SceneNode::Tree {
            surface,
            origin,
            window,
            input: true,
        })
    }

    pub(super) fn surface_owner(&self, surface: &WlSurface) -> Option<SceneOwner> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        self.windows
            .get(&root.id())
            .map(|window| SceneOwner::Window(window.id.clone()))
            .or_else(|| {
                self.layers
                    .surfaces
                    .iter()
                    .find(|layer| layer.native.wl_surface() == &root)
                    .map(|layer| SceneOwner::Layer(layer.id.clone()))
            })
            .or_else(|| {
                self.popups
                    .get(&root.id())
                    .and_then(|popup| popup.owner.clone())
            })
    }

    pub(super) fn eligible_scene_owner(&self, owner: &SceneOwner) -> bool {
        match owner {
            SceneOwner::Window(id) => self.windows.get(&id.surface).is_some_and(|window| {
                window.id == *id
                    && window.mapped
                    && !window.is_minimized()
                    && window.location.is_some()
                    && window.surface().is_alive()
                    && (window
                        .native()
                        .is_some_and(|native| native.xdg_toplevel().is_alive())
                        || window.x11().is_some_and(|native| {
                            native.alive()
                                && native.input_model()
                                    != smithay::xwayland::xwm::WmInputModel::None
                        }))
            }),
            SceneOwner::Layer(id) => self.layer(id).is_some_and(|layer| {
                layer.mapped && layer.location.is_some() && layer.native.alive()
            }),
        }
    }

    pub(super) fn scene_owner_origin(&self, owner: &SceneOwner) -> Option<Point<f64, Logical>> {
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id && window.mapped && !window.is_minimized())
                .and_then(|window| window.location)
                .map(|location| location.to_f64()),
            SceneOwner::Layer(id) => self
                .layer(id)
                .filter(|layer| layer.mapped)
                .and_then(|layer| layer.location)
                .map(|location| location.to_f64()),
        }
    }

    pub(super) fn scene_owner_surface(&self, owner: &SceneOwner) -> Option<&WlSurface> {
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id)
                .map(|window| window.surface()),
            SceneOwner::Layer(id) => self.layer(id).map(|layer| layer.native.wl_surface()),
        }
    }

    pub(super) fn scene_owner_size(
        &self,
        owner: &SceneOwner,
    ) -> Option<smithay::utils::Size<i32, Logical>> {
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id)
                .and_then(|window| window.geometry())
                .map(|geometry| geometry.size),
            SceneOwner::Layer(id) => {
                with_renderer_surface_size(self.layer(id)?.native.wl_surface())
            }
        }
    }

    pub(super) fn place_window_geometry(&mut self, id: &WindowId, location: Point<i32, Logical>) {
        self.supersede_interaction(id);
        self.place_arranged_window_geometry(id, location);
    }

    pub(super) fn place_arranged_window_geometry(
        &mut self,
        id: &WindowId,
        location: Point<i32, Logical>,
    ) {
        self.observe_window(id, super::WindowChange::Geometry);
        let window = self.windows.get_mut(&id.surface).unwrap();
        let inserted = window.location.is_none();
        window.place_mode(location);
        if inserted {
            self.dialog_focus_dirty = true;
            // Insert below descendants that may already have placements.
            self.stacking.insert(0, id.clone());
            self.observe_order();
            self.raise_window_branch_order(&id.surface);
        }
        self.output_update = true;
    }

    pub(super) fn finish_window_placements<'a>(
        &mut self,
        windows: impl IntoIterator<Item = &'a WindowId>,
        inserted: bool,
    ) {
        let mut changed = false;
        for id in windows {
            changed = true;
            self.refresh_root_popups(&id.surface);
            self.placed_x11(id);
            let surface = self.window(id).unwrap().surface().clone();
            self.refresh_output_tree(&surface);
        }
        if changed {
            self.refresh_input_popup();
            self.refresh_pointer(smithay::backend::input::InputTime::now());
        }
        if inserted {
            self.sync_x11_stacking();
        }
    }

    pub(super) fn raise_window_branch(&mut self, surface: &ObjectId) -> bool {
        let changed = self.raise_window_branch_order(surface);
        if changed {
            self.sync_x11_stacking();
        }
        changed
    }

    fn raise_window_branch_order(&mut self, surface: &ObjectId) -> bool {
        let windows = &self.windows;
        let in_branch = |candidate: &WindowId| window_in_branch(windows, candidate, surface);
        let Some(last_outside) = self.stacking.iter().rposition(|id| !in_branch(id)) else {
            return false;
        };
        if !self.stacking[..last_outside].iter().any(in_branch) {
            return false;
        }
        // Only the affected branch is retained temporarily, off the frame path.
        let raised: Vec<_> = self.stacking.extract_if(.., |id| in_branch(id)).collect();
        self.stacking.extend(raised);
        self.observe_order();
        self.output_update = true;
        true
    }
}

pub(super) fn window_in_branch(
    windows: &std::collections::HashMap<ObjectId, Window>,
    id: &WindowId,
    root: &ObjectId,
) -> bool {
    let mut window = &windows[&id.surface];
    loop {
        if &window.id.surface == root {
            return true;
        }
        let Some(parent) = &window.parent else {
            return false;
        };
        window = &windows[&parent.surface];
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

fn with_renderer_surface_size(surface: &WlSurface) -> Option<smithay::utils::Size<i32, Logical>> {
    smithay::backend::renderer::utils::with_renderer_surface_state(surface, |state| {
        state.view().map(|view| view.dst)
    })
    .flatten()
}
