use smithay::{
    backend::renderer::{
        ImportAll, Renderer, element::surface::WaylandSurfaceRenderElement,
        utils::with_renderer_surface_state,
    },
    reexports::wayland_server::protocol::wl_seat,
    utils::{Logical, Physical, Point, Rectangle, Scale, Serial, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::{
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
            XdgShellState, XdgToplevelSurfaceData,
        },
    },
};

use super::{ObjectId, Resource, State, WaylandServer, WlSurface};

/// Identifies one native toplevel role, including client and object generation.
/// Recreating a role on the same wl_surface creates a different window identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowId {
    pub(super) surface: ObjectId,
    role: ObjectId,
}

/// One native toplevel. Protocol configure state and committed buffers remain
/// owned by Smithay; this record owns mapping, placement, and parent membership.
#[derive(Debug)]
pub struct Window {
    pub(super) id: WindowId,
    pub(super) native: ToplevelSurface,
    pub(super) mapped: bool,
    pub(super) parent: Option<WindowId>,
    pub(super) location: Option<Point<i32, Logical>>,
    pub(super) resize: Option<super::interaction::Resize>,
    pub(super) mode: super::window_mode::ModeState,
}

impl Window {
    pub fn id(&self) -> &WindowId {
        &self.id
    }

    pub fn surface_id(&self) -> &ObjectId {
        &self.id.surface
    }

    pub fn is_mapped(&self) -> bool {
        self.mapped
    }

    pub fn parent(&self) -> Option<&WindowId> {
        self.parent.as_ref()
    }

    pub fn title(&self) -> Option<String> {
        with_states(self.native.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .title
                .clone()
        })
    }

    pub fn app_id(&self) -> Option<String> {
        with_states(self.native.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .app_id
                .clone()
        })
    }

    /// Committed client geometry hint, separate from buffer dimensions and core
    /// scene placement. This rectangle has not been clipped to surface bounds.
    pub fn geometry_hint(&self) -> Option<Rectangle<i32, Logical>> {
        with_states(self.native.wl_surface(), |states| {
            states
                .cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
        })
    }
}

impl WaylandServer {
    pub fn windows(&self) -> impl ExactSizeIterator<Item = &Window> {
        self.state.windows.values()
    }

    pub fn window(&self, id: &WindowId) -> Option<&Window> {
        self.state
            .windows
            .get(&id.surface)
            .filter(|window| window.id == *id)
    }

    /// Suggests a floating logical content size; zero lets the client choose that
    /// axis. Constrained modes and pending mode transitions reject owner resizing.
    /// Before the first empty commit, the hint stays pending. Otherwise returns
    /// the sent configure serial. An acknowledgement does not change mapping or
    /// content until the client commits. Stale identities cannot target a new role.
    pub fn configure_window(&mut self, id: &WindowId, size: Size<i32, Logical>) -> Option<Serial> {
        assert!(
            size.w >= 0 && size.h >= 0,
            "configure dimensions must be nonnegative"
        );
        if !self.window(id)?.accepts_floating_operation() {
            return None;
        }
        self.state.supersede_interaction(id);
        let window = self.window(id).unwrap();
        window
            .native
            .with_pending_state(|state| state.size = Some(size));
        window
            .native
            .is_initial_configure_sent()
            .then(|| window.native.send_configure())
    }

    /// Sends the standard close request without unmapping or destroying the
    /// client's window. The client decides whether and when to close it.
    pub fn close_window(&mut self, id: &WindowId) -> bool {
        let Some(window) = self.window(id) else {
            return false;
        };
        window.native.send_close();
        true
    }

    /// Imports only a currently mapped managed window. Raw surfaces and dismissed
    /// popups do not enter this path. Returned elements retain their buffers.
    pub fn window_render_elements<R>(
        &self,
        id: &WindowId,
        renderer: &mut R,
        location: Point<f64, Physical>,
        scale: Scale<f64>,
    ) -> Result<Vec<WaylandSurfaceRenderElement<R>>, R::Error>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        match self.window(id).filter(|window| window.mapped) {
            Some(window) => {
                self.surface_tree_render_elements(window.surface_id(), renderer, location, scale)
            }
            None => Ok(Vec::new()),
        }
    }
}

impl State {
    pub(super) fn remove_window(&mut self, surface: &ObjectId) {
        if let Some(window) = self.windows.get(surface) {
            let owner = window.id.clone();
            self.dismiss_window_popups(&owner);
        }
        self.clear_output_tree(surface);
        if self
            .keyboard_focus
            .as_ref()
            .is_some_and(|id| &id.surface == surface)
        {
            self.cancel_keyboard();
        }
        if let Some(window) = self.windows.remove(surface) {
            self.stacking.retain(|id| id != &window.id);
            self.reparent_children(&window.id, window.parent);
        }
    }

    fn reparent_children(&mut self, removed: &WindowId, parent: Option<WindowId>) {
        let parent_surface = parent.as_ref().and_then(|id| {
            self.windows
                .get(&id.surface)
                .filter(|window| window.id == *id && window.mapped)
                .map(|window| window.native.wl_surface().clone())
        });
        let parent = parent.filter(|_| parent_surface.is_some());
        for child in self
            .windows
            .values_mut()
            .filter(|window| window.parent.as_ref() == Some(removed))
        {
            child.parent = parent.clone();
            with_states(child.native.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .parent = parent_surface.clone();
            });
        }
    }

    pub(super) fn commit_window(&mut self, surface: &WlSurface) {
        let Some(window) = self.windows.get_mut(&surface.id()) else {
            return;
        };
        let was_mapped = window.mapped;
        window.mapped = window
            .native
            .with_cached_state(|state| state.last_acked.is_some())
            && with_renderer_surface_state(surface, |state| state.buffer().is_some())
                .unwrap_or(false);
        // A null-buffer unmap is not the fresh initial commit of a remap.
        if !was_mapped && !window.mapped && !window.native.is_initial_configure_sent() {
            let serial = window.native.send_configure();
            self.initial_mode_configure(surface, serial);
        }
        let window = self.windows.get_mut(&surface.id()).unwrap();
        if was_mapped && !window.mapped {
            window.location = None;
            window.resize = None;
            window.mode = Default::default();
            let id = window.id.clone();
            let parent = window.parent.take();
            self.dismiss_window_popups(&id);
            self.stacking.retain(|entry| entry != &id);
            self.reparent_children(&id, parent);
            if self.keyboard_focus.as_ref() == Some(&id) {
                self.cancel_keyboard();
            }
        }
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, native: ToplevelSurface) {
        let id = WindowId {
            surface: native.wl_surface().id(),
            role: native.xdg_toplevel().id(),
        };
        self.windows.insert(
            id.surface.clone(),
            Window {
                id,
                native,
                mapped: false,
                parent: None,
                location: None,
                resize: None,
                mode: Default::default(),
            },
        );
    }

    fn toplevel_destroyed(&mut self, native: ToplevelSurface) {
        let id = native.wl_surface().id();
        if self
            .windows
            .get(&id)
            .is_some_and(|window| window.id.role == native.xdg_toplevel().id())
        {
            self.remove_window(&id);
            self.refresh_pointer(smithay::backend::input::InputTime::now());
            self.output_update = true;
        }
    }

    fn parent_changed(&mut self, native: ToplevelSurface) {
        // The role object can outlive its wl_surface and is then inert here.
        if !native.wl_surface().is_alive() {
            return;
        }
        let parent = native.parent().and_then(|surface| {
            self.windows
                .get(&surface.id())
                .filter(|window| window.mapped)
                .map(|window| window.id.clone())
        });
        if parent.is_none() {
            with_states(native.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .parent = None;
            });
        }
        self.windows
            .get_mut(&native.wl_surface().id())
            .expect("native role is registered")
            .parent = parent;
        self.raise_window_branch(&native.wl_surface().id());
        self.refresh_pointer(smithay::backend::input::InputTime::now());
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        self.begin_interaction(surface, seat, serial, None);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    ) {
        self.begin_interaction(surface, seat, serial, Some(edges));
    }

    fn ack_configure(
        &mut self,
        surface: WlSurface,
        configure: smithay::wayland::shell::xdg::Configure,
    ) {
        match configure {
            smithay::wayland::shell::xdg::Configure::Popup(configure) => {
                self.ack_popup(&surface, configure.serial)
            }
            configure => self.ack_resize(&surface, configure),
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.add_popup(surface, positioner);
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        self.begin_popup_grab(surface, seat, serial);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.reposition_popup(surface, positioner, token);
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.remove_popup(&surface.wl_surface().id(), true);
        self.refresh_pointer(smithay::backend::input::InputTime::now());
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(surface, Some(true), None);
    }
    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(surface, Some(false), None);
    }
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        self.request_mode(surface, None, Some(true));
    }
    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(surface, None, Some(false));
    }
}
