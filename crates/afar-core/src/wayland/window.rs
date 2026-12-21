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

/// Identifies one native role or X11 surface association, including the Wayland
/// client and object generation. A replacement association gets a new identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowId {
    pub(super) surface: ObjectId,
    pub(super) role: WindowRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum WindowRole {
    Native(ObjectId),
    X11(u32),
}

#[derive(Debug)]
pub(super) enum WindowProtocol {
    Native(ToplevelSurface),
    X11 {
        surface: WlSurface,
        window: Box<smithay::xwayland::X11Surface>,
    },
}

/// Identifies one mapped lifetime, renewed when the same role maps again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowMapping {
    pub(super) id: WindowId,
    pub(super) sequence: u64,
}

impl WindowMapping {
    pub fn id(&self) -> &WindowId {
        &self.id
    }
}

/// Compositor policy proposal applied to an unmapped `xdg_toplevel` before its
/// initial `xdg_surface.configure` is sent.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct InitialConfigure {
    /// Proposed outer window size (including any compositor titlebar).
    pub size: Option<Size<i32, Logical>>,
    /// Whether the window is entering a tiled layout on map.
    pub tiled: bool,
}

/// One managed window. Protocol state and committed buffers remain
/// owned by Smithay; this record owns mapping, placement, and parent membership.
#[derive(Debug)]
pub struct Window {
    pub(super) id: WindowId,
    pub(super) protocol: WindowProtocol,
    pub(super) space: super::SpaceId,
    pub(super) mapped: bool,
    pub(super) mapping_order: u64,
    pub(super) parent: Option<WindowId>,
    pub(super) output: Option<smithay::output::Output>,
    pub(super) location: Option<Point<i32, Logical>>,
    pub(super) motion: Option<super::motion::Motion>,
    pub(super) visual: super::transition::Visual,
    pub(super) resize: Option<super::interaction::Resize>,
    pub(super) owner_resize: Option<super::owner_resize::OwnerResize>,
    pub(super) mode: super::window_mode::ModeState,
    pub(super) tiled: Option<super::layout::TiledPlacement>,
    pub(super) constraint_floating: bool,
    pub(super) floating_override: bool,
    pub(super) floating: super::layout::FloatingState,
    pub(super) layout_limits: Option<(Size<i32, Logical>, Size<i32, Logical>)>,
    pub(super) cached_content_geometry: Option<Rectangle<i32, Logical>>,
    pub(super) cached_input_region: Option<smithay::wayland::compositor::RegionAttributes>,
    pub(super) cached_fast_hit_rect: Option<Rectangle<i32, Logical>>,
    pub(super) cached_surface_bbox: Option<Rectangle<i32, Logical>>,
    pub(super) surface_generation: u64,
    pub(super) metadata_generation: u64,
    pub(super) chrome: std::cell::RefCell<super::appearance::WindowChromeCache>,
    pub(super) decoration: super::decoration::DecorationState,
    pub(super) titlebar_height: i32,
    pub(super) titlebar_cache: std::cell::RefCell<Option<super::titlebar::TitlebarCache>>,
    pub(super) foreign: Option<smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle>,
    pub(super) management: Option<super::toplevel_management::Managed>,
    pub(super) visibility: super::minimize::Visibility,
    pub(super) icon: Option<std::sync::Arc<super::WindowIcon>>,
    pub(super) native_app_menu: Option<Box<super::app_menu::NativeMenu>>,
    pub(super) always_on_top_control: Option<Box<super::always_on_top::AlwaysOnTopControl>>,
    pub(super) pending_always_on_top: bool,
    pub(super) pending_initial_configure: bool,
    pub(super) block_out_id: smithay::backend::renderer::element::Id,
}

impl Window {
    pub(super) fn surface(&self) -> &WlSurface {
        match &self.protocol {
            WindowProtocol::Native(native) => native.wl_surface(),
            WindowProtocol::X11 { surface, .. } => surface,
        }
    }
    pub(super) fn native(&self) -> Option<&ToplevelSurface> {
        match &self.protocol {
            WindowProtocol::Native(native) => Some(native),
            _ => None,
        }
    }
    pub(super) fn x11(&self) -> Option<&smithay::xwayland::X11Surface> {
        match &self.protocol {
            WindowProtocol::X11 { window, .. } => Some(window),
            _ => None,
        }
    }
    pub fn x11_window_id(&self) -> Option<u32> {
        self.x11().map(smithay::xwayland::X11Surface::window_id)
    }

    pub fn accepts_tab_collection(&self) -> bool {
        if let Some(x11) = self.x11() {
            use smithay::xwayland::xwm::WmWindowType;
            !x11.is_override_redirect()
                && !x11.is_skip_taskbar()
                && !x11.is_skip_pager()
                && matches!(
                    x11.window_type(),
                    None | Some(WmWindowType::Normal | WmWindowType::Dialog)
                )
        } else {
            true
        }
    }

    pub fn prefers_floating(&self) -> bool {
        let Some(x11) = self.x11() else {
            return false;
        };
        use smithay::xwayland::xwm::WmWindowType;
        x11.is_skip_taskbar()
            || x11.is_modal()
            || matches!(
                x11.window_type(),
                Some(
                    WmWindowType::Dialog
                        | WmWindowType::Utility
                        | WmWindowType::Toolbar
                        | WmWindowType::Splash
                        | WmWindowType::Menu
                        | WmWindowType::DropdownMenu
                        | WmWindowType::PopupMenu
                        | WmWindowType::Tooltip
                        | WmWindowType::Combo
                        | WmWindowType::Notification
                )
            )
    }

    pub fn x11_requested_location(&self) -> Option<Point<i32, Logical>> {
        let x11 = self.x11()?;
        let explicit = x11
            .user_data()
            .get::<super::xwm::X11Identity>()
            .is_some_and(|identity| identity.client_positioned.get())
            || x11
                .size_hints()
                .is_some_and(|hints| hints.position.is_some());
        if !explicit {
            return None;
        }
        let content_loc = self.content_geometry().map_or((0, 0).into(), |g| g.loc);
        let x11_loc = x11.last_configure().loc;
        Some(x11_loc + content_loc - Point::from((0, self.titlebar_height)))
    }

    pub fn id(&self) -> &WindowId {
        &self.id
    }

    pub fn surface_id(&self) -> &ObjectId {
        &self.id.surface
    }

    pub fn is_mapped(&self) -> bool {
        self.mapped
    }

    /// Server-local commit order for this mapping, renewed after each unmap.
    /// Independent of role creation, client IDs, placement, focus and stacking.
    pub fn mapping_order(&self) -> Option<u64> {
        self.mapped.then_some(self.mapping_order)
    }

    pub fn mapping(&self) -> Option<WindowMapping> {
        self.mapped.then(|| WindowMapping {
            id: self.id.clone(),
            sequence: self.mapping_order,
        })
    }

    pub fn matches_mapping(&self, mapping: &WindowMapping) -> bool {
        self.mapped && self.mapping_order == mapping.sequence && self.id == mapping.id
    }

    pub fn foreign_identifier(&self) -> Option<String> {
        self.foreign.as_ref().map(|handle| handle.identifier())
    }

    pub fn output_identity(&self) -> Option<smithay::output::WeakOutput> {
        self.output.as_ref().map(smithay::output::Output::downgrade)
    }

    pub fn space(&self) -> super::SpaceId {
        self.space
    }

    /// Assigned output, including while minimized or not yet placed.
    pub fn output_name(&self) -> Option<String> {
        self.output.as_ref().map(smithay::output::Output::name)
    }

    pub fn parent(&self) -> Option<&WindowId> {
        self.parent.as_ref()
    }

    pub fn title(&self) -> Option<String> {
        if let Some(window) = self.x11() {
            return Some(window.title());
        }
        with_states(self.surface(), |states| {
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
        if let Some(window) = self.x11() {
            return Some(window.class());
        }
        with_states(self.surface(), |states| {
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

    /// Borrows `title` and `app_id` without allocating on native Wayland windows.
    pub(super) fn with_title_and_app_id<R>(
        &self,
        f: impl FnOnce(Option<&str>, Option<&str>) -> R,
    ) -> R {
        if let Some(window) = self.x11() {
            let title = window.title();
            let app_id = window.class();
            return f(Some(title.as_str()), Some(app_id.as_str()));
        }
        with_states(self.surface(), |states| {
            let guard = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            f(guard.title.as_deref(), guard.app_id.as_deref())
        })
    }

    pub(super) fn content_size_for_outer(
        outer: Size<i32, Logical>,
        titlebar_height: i32,
    ) -> Size<i32, Logical> {
        Size::from((
            outer.w,
            if outer.h == 0 || titlebar_height <= 0 {
                outer.h
            } else {
                (outer.h - titlebar_height).max(1)
            },
        ))
    }

    pub fn titlebar_height(&self) -> i32 {
        self.titlebar_height
    }

    /// Committed client geometry hint, separate from buffer dimensions and core
    /// scene placement. X11 has no xdg geometry hint. This rectangle has not
    /// been clipped to surface bounds.
    pub fn geometry_hint(&self) -> Option<Rectangle<i32, Logical>> {
        self.native()?;
        with_states(self.surface(), |states| {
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

    /// Live mappings in commit order, including unplaced and minimized windows.
    /// Unmapping removes membership; remapping appends a fresh entry. Placement,
    /// focus, stacking, and output availability do not change this order.
    pub fn mapped_windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.state.mapped_order.iter().map(|id| {
            self.state
                .window(id)
                .expect("mapped order contains live window identities")
        })
    }

    pub fn window(&self, id: &WindowId) -> Option<&Window> {
        self.state.window(id)
    }

    /// Suggests a floating logical content size. Zero lets a native client choose
    /// that axis; X11 retains its current size on that axis. Constrained modes
    /// and pending mode transitions reject owner resizing.
    /// Before the first empty commit, the hint stays pending. Otherwise returns
    /// the sent xdg configure serial. X11 configures have no Wayland serial and
    /// return None. An acknowledgement does not change mapping or
    /// content until the client commits. Stale identities cannot target a new role.
    pub fn configure_window(&mut self, id: &WindowId, size: Size<i32, Logical>) -> Option<Serial> {
        assert!(
            size.w >= 0 && size.h >= 0,
            "configure dimensions must be nonnegative"
        );
        if !self.window(id)?.accepts_floating_operation() {
            return None;
        }
        self.configure_normal_window(id, size)
    }

    pub(super) fn configure_normal_window(
        &mut self,
        id: &WindowId,
        size: Size<i32, Logical>,
    ) -> Option<Serial> {
        self.state.observe_window(id, super::WindowChange::Geometry);
        if !self.state.layout_resizing(id) && !self.state.unsnap_moving(id) {
            self.state.supersede_interaction(id);
        }
        let window = self.window(id).unwrap();
        let titlebar_height = window.titlebar_height;
        if let Some(x11) = window.x11().cloned() {
            let mut rect = x11.last_configure();
            let requested_outer = Size::from((
                if size.w == 0 { rect.size.w } else { size.w },
                if size.h == 0 {
                    rect.size.h.saturating_add(titlebar_height)
                } else {
                    size.h
                },
            ));
            let content = Window::content_size_for_outer(requested_outer, titlebar_height);
            rect.size = window.size_constraints().constrain_content(content);
            let result = x11.configure(rect);
            self.state.xwm_result(result);
            return None;
        }
        let native = window.native().unwrap();
        let content_size = Window::content_size_for_outer(size, titlebar_height);
        native.with_pending_state(|state| {
            super::layout::set_tiled_states(state, window.tiled.is_some());
            state.size = Some(content_size);
        });
        native
            .is_initial_configure_sent()
            .then(|| native.send_configure())
    }

    /// Hold initial `xdg_toplevel` configures for desktop windows until the
    /// owner calls `complete_initial_configure` during placement reconciliation.
    pub fn defer_initial_configure(&mut self) {
        self.state.defer_initial_configure = true;
    }

    /// Unmapped native toplevels waiting for their initial `xdg_surface.configure`,
    /// in commit order.
    pub fn pending_initial_configure_windows(&self) -> Vec<WindowId> {
        self.state
            .pending_initial_configures
            .iter()
            .filter(|id| {
                self.window(id).is_some_and(|window| {
                    !window.mapped
                        && window.pending_initial_configure
                        && window
                            .native()
                            .is_some_and(|native| !native.is_initial_configure_sent())
                })
            })
            .cloned()
            .collect()
    }

    /// Complete a deferred initial `xdg_toplevel` configure with the layout's
    /// proposed outer size and tiled state, honoring client constraints and
    /// higher-priority session restore or initial maximize/fullscreen requests.
    pub fn complete_initial_configure(
        &mut self,
        id: &WindowId,
        proposal: InitialConfigure,
    ) -> bool {
        self.state
            .pending_initial_configures
            .retain(|entry| entry != id);
        let Some(surface) = self
            .window(id)
            .filter(|window| !window.mapped && window.native().is_some())
            .map(|window| window.surface().clone())
        else {
            return false;
        };
        self.state.send_initial_configure(&surface, Some(proposal))
    }

    /// Sends the standard close request without unmapping or destroying the
    /// client's window. The client decides whether and when to close it.
    pub fn close_window(&mut self, id: &WindowId) -> bool {
        self.state.close_window(id)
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
        match self
            .window(id)
            .filter(|window| window.mapped && !window.is_minimized())
        {
            Some(window) => {
                self.surface_tree_render_elements(window.surface_id(), renderer, location, scale)
            }
            None => Ok(Vec::new()),
        }
    }
}

impl State {
    pub(super) fn prepare_toplevel_bounds(&self, native: &ToplevelSurface) -> bool {
        if native.xdg_toplevel().version() < 4 {
            return false;
        }
        let bounds = self
            .windows
            .get(&native.wl_surface().id())
            .and_then(|window| {
                let mut area = self
                    .window_output(window)
                    .map(|output| output.work_area.size)
                    .or_else(|| self.agent_spaces.work_area(window.space))?;
                area.h = area.h.saturating_sub(window.titlebar_height).max(1);
                Some(area)
            })
            .filter(|size| size.w > 0 && size.h > 0);
        native.with_pending_state(|state| {
            let changed = state.bounds != bounds;
            state.bounds = bounds;
            changed
        })
    }

    pub(super) fn window(&self, id: &WindowId) -> Option<&Window> {
        self.windows
            .get(&id.surface)
            .filter(|window| window.id == *id)
    }

    pub(super) fn close_window(&mut self, id: &WindowId) -> bool {
        if self.session_lock.active() {
            return false;
        }
        let Some(window) = self.window(id) else {
            return false;
        };
        if let Some(x11) = window.x11().cloned() {
            return self.xwm_result(x11.close()).is_some();
        }
        window.native().unwrap().send_close();
        true
    }

    pub(super) fn refresh_window_content_geometry(&mut self, surface_id: &ObjectId) -> bool {
        let Some(window) = self.windows.get(surface_id) else {
            return false;
        };
        let (next, fast_hit_rect, surface_bbox, input_region) = if !window.mapped {
            (None, None, None, None)
        } else {
            let surface = window.surface();
            let has_subsurfaces = !smithay::wayland::compositor::get_children(surface).is_empty();
            let is_native = window.native().is_some();
            if !has_subsurfaces {
                let (has_buf, view, xdg_geom, input_region) = with_states(surface, |states| {
                    let (has_buf, view) = states
                        .data_map
                        .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                        .map(|data| {
                            let guard = data.lock().unwrap();
                            (guard.buffer().is_some(), guard.view())
                        })
                        .unwrap_or((false, None));
                    let xdg_geom = is_native
                        .then(|| {
                            states
                                .cached_state
                                .get::<SurfaceCachedState>()
                                .current()
                                .geometry
                        })
                        .flatten();
                    let input_region = states
                        .cached_state
                        .get::<smithay::wayland::compositor::SurfaceAttributes>()
                        .current()
                        .input_region
                        .clone();
                    (has_buf, view, xdg_geom, input_region)
                });
                let bounds = view.map_or_else(
                    || Rectangle::new((0, 0).into(), (0, 0).into()),
                    |view| {
                        Rectangle::new((0, 0).into(), (0, 0).into())
                            .merge(Rectangle::new(view.offset, view.dst))
                    },
                );
                let content = if is_native {
                    xdg_geom
                        .and_then(|geom| geom.intersection(bounds))
                        .unwrap_or(bounds)
                } else {
                    bounds
                };
                let fast_hit = (has_buf && input_region.is_none())
                    .then_some(view)
                    .flatten()
                    .filter(|v| v.offset == (0, 0).into() && v.dst.w > 0 && v.dst.h > 0)
                    .map(|v| Rectangle::from_size(v.dst));
                (Some(content), fast_hit, Some(bounds), input_region)
            } else {
                let content = window.compute_content_geometry();
                let bbox = smithay::desktop::utils::bbox_from_surface_tree(surface, (0, 0));
                let input_region = with_states(surface, |states| {
                    states
                        .cached_state
                        .get::<smithay::wayland::compositor::SurfaceAttributes>()
                        .current()
                        .input_region
                        .clone()
                });
                (content, None, Some(bbox), input_region)
            }
        };
        let window = self.windows.get_mut(surface_id).unwrap();
        let changed = window.cached_content_geometry != next;
        window.cached_content_geometry = next;
        window.cached_fast_hit_rect = fast_hit_rect;
        window.cached_surface_bbox = surface_bbox;
        window.cached_input_region = input_region;
        window.surface_generation = window.surface_generation.wrapping_add(1);
        changed
    }

    pub(super) fn remove_window(&mut self, surface: &ObjectId) {
        if self.windows.contains_key(surface) {
            self.workspaces.mark_dirty();
        }
        if !self
            .windows
            .get(surface)
            .is_some_and(|window| self.tab_hidden(window))
        {
            self.close_window_visual(surface);
        }
        if self.windows.contains_key(surface) {
            self.observe_surface(surface, super::WindowChange::Full);
            self.observe_order();
        }
        let restore = self.windows.get(surface).and_then(|window| {
            self.focused_parent(window)
                .or_else(|| self.tab_focus_replacement(window))
        });
        self.retire_foreign_toplevel(surface);
        if let Some(window) = self.windows.get(surface) {
            let owner = window.id.clone();
            let space = window.space;
            let surf = window.surface().clone();
            self.forget_tracked_session_window(&owner);
            self.activation.forget_target(&owner);
            self.dismiss_root_popups(&owner.surface);
            self.unmap_focus_grab_surface(&owner.surface);
            self.retire_agent_window(space, &owner, &surf);
            if self
                .agent_spaces
                .view
                .as_ref()
                .is_some_and(|view| view.host_window.as_ref() == Some(&owner))
            {
                self.release_agent_takeover_buttons(smithay::backend::input::InputTime::now());
                self.agent_spaces.clear_view();
                self.output_update = true;
            }
        }
        self.clear_output_tree(surface);
        if self
            .focused_window()
            .is_some_and(|id| &id.surface == surface)
        {
            self.cancel_keyboard();
        }
        if let Some(window) = self.windows.remove(surface) {
            self.pending_initial_configures
                .retain(|id| id != &window.id);
            self.clear_window_titlebar_state(&window.id);
            if window.mapped {
                self.mapped_order.retain(|id| id != &window.id);
            }
            self.dialog_focus_dirty = true;
            self.placement_update = true;
            self.stacking.retain(|id| id != &window.id);
            self.reparent_children(&window.id, window.parent);
            let was_pinned = self.pinned_windows.remove(&window.id);
            let was_special = self.cleanup_sticky_and_scratchpad(&window.id);
            if was_pinned || was_special || self.has_stacking_priority() {
                self.refresh_stacking_order();
            }
        }
        self.restore_parent_focus(restore);
    }

    fn reparent_children(&mut self, removed: &WindowId, parent: Option<WindowId>) {
        self.dialog_focus_dirty = true;
        let parent_surface = parent.as_ref().and_then(|id| {
            self.windows
                .get(&id.surface)
                .filter(|window| window.id == *id && window.mapped)
                .map(|window| window.surface().clone())
        });
        let parent = parent.filter(|_| parent_surface.is_some());
        let mut changed = Vec::new();
        for child in self
            .windows
            .values_mut()
            .filter(|window| window.parent.as_ref() == Some(removed))
        {
            child.parent = parent.clone();
            changed.push(child.id.surface.clone());
            if child.native().is_none() {
                continue;
            }
            with_states(child.surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .parent = parent_surface.clone();
            });
        }
        for surface in changed {
            let id = self.windows[&surface].id.clone();
            self.inherit_parent_pin(&id);
            self.refresh_minimized_branch(&surface);
            self.refresh_managed_toplevel(&surface);
        }
    }

    pub(super) fn commit_window(&mut self, surface: &WlSurface) -> bool {
        let surface_id = surface.id();
        let Some(window) = self.windows.get(&surface_id) else {
            return false;
        };
        let was_mapped = window.mapped;
        let mapped = match &window.protocol {
            WindowProtocol::Native(native) => {
                native.with_cached_state(|state| state.last_acked.is_some())
            }
            WindowProtocol::X11 { window, .. } => window.alive() && window.is_mapped(),
        } && with_renderer_surface_state(surface, |state| state.buffer().is_some())
            .unwrap_or(false);
        let unmapping = was_mapped && !mapped;
        if unmapping {
            let id = window.id.clone();
            self.remember_session_window(&id);
        }
        let window = &self.windows[&surface_id];
        let restore = if unmapping {
            self.focused_parent(window)
                .or_else(|| self.tab_focus_replacement(window))
        } else {
            None
        };
        let tab_was_hidden = unmapping && self.tab_hidden(window);
        let assignment = if mapped && !was_mapped {
            let space = window
                .parent
                .as_ref()
                .and_then(|parent| self.window(parent))
                .map(|parent| parent.space)
                .unwrap_or_else(|| {
                    if self.spaces.is_agent(window.space) {
                        window.space
                    } else {
                        self.spaces.active()
                    }
                });
            let output = if self.spaces.is_agent(space) {
                self.agent_spaces.output(space)
            } else {
                self.drag_attached_toplevel_output(&surface_id)
                    .or_else(|| {
                        window
                            .parent
                            .as_ref()
                            .and_then(|parent| self.window(parent))
                            .and_then(|parent| parent.output.clone())
                    })
                    .or_else(|| self.restored_window_output(&window.id))
                    .or_else(|| self.outputs.focused().map(|output| output.output.clone()))
            };
            Some((space, output))
        } else {
            None
        };
        let window = self.windows.get_mut(&surface_id).unwrap();
        if window.native().is_some() {
            let limits = with_states(surface, |states| {
                let mut cached = states.cached_state.get::<SurfaceCachedState>();
                let current = cached.current();
                (current.min_size, current.max_size)
            });
            if window.layout_limits.replace(limits) != Some(limits) && was_mapped {
                self.placement_update = true;
            }
        }
        let mut retire_agent = None;
        window.mapped = mapped;
        if was_mapped != window.mapped {
            self.workspaces.mark_dirty();
            if let Some(changes) = &mut self.observations {
                changes
                    .windows
                    .insert(window.id.clone(), super::WindowChange::Full);
                changes.order = true;
            }
            self.dialog_focus_dirty = true;
            self.placement_update = true;
            if window.mapped {
                let (space, output) = assignment.expect("mapped assignment prepared");
                window.space = space;
                window.output = output.clone();
                if self.spaces.is_agent(space) {
                    self.agent_spaces.touch(space);
                    if let Some(out) = &output {
                        out.enter(surface);
                    }
                }
                if window.x11().is_some() {
                    window.floating.natural_size = window.geometry().map(|geometry| geometry.size);
                }
                self.mapping_sequence = self
                    .mapping_sequence
                    .checked_add(1)
                    .expect("mapping sequence exhausted");
                window.mapping_order = self.mapping_sequence;
                self.mapped_order.push(window.id.clone());
            } else {
                let space = window.space;
                let id = window.id.clone();
                window.output = None;
                self.mapped_order.retain(|item| item != &id);
                if self.spaces.is_agent(space) {
                    retire_agent = Some((space, id));
                }
            }
        }
        let window_mapped = window.mapped;
        if let Some((space, id)) = retire_agent {
            self.retire_agent_window(space, &id, surface);
        }
        // A null-buffer unmap is not the fresh initial commit of a remap.
        if !was_mapped
            && !window_mapped
            && let Some(native) = self.windows[&surface_id].native().cloned()
            && !native.is_initial_configure_sent()
        {
            if self.defer_initial_configure
                && !self.spaces.is_agent(self.windows[&surface_id].space)
            {
                self.refresh_window_decoration(&surface_id, false);
                let id = {
                    let window = self.windows.get_mut(&surface_id).unwrap();
                    window.pending_initial_configure = true;
                    window.id.clone()
                };
                if !self.pending_initial_configures.contains(&id) {
                    self.pending_initial_configures.push(id);
                }
                self.placement_update = true;
            } else {
                self.send_initial_configure(surface, None);
            }
        }
        if unmapping && !tab_was_hidden {
            self.close_window_visual(&surface_id);
        }
        let window = self.windows.get_mut(&surface_id).unwrap();
        if unmapping {
            window.revoke_app_menu_presentation();
            if let Some(native) = window.native()
                && let Some(manager) = &mut self.data_device.toplevel_drag
            {
                manager.toplevel_unmapped(native);
            }
            window.location = None;
            window.motion = None;
            window.resize = None;
            window.owner_resize = None;
            window.mode = Default::default();
            window.tiled = None;
            window.constraint_floating = false;
            window.floating_override = false;
            window.floating = Default::default();
            window.layout_limits = None;
            window.titlebar_height = 0;
            *window.titlebar_cache.borrow_mut() = None;
            window.visibility = Default::default();
            window.pending_always_on_top = false;
            window.pending_initial_configure = false;
            let id = window.id.clone();
            self.pending_initial_configures.retain(|entry| entry != &id);
            let parent = window.parent.take();
            self.clear_window_titlebar_state(&id);
            self.activation.forget_target(&id);
            self.dismiss_root_popups(&id.surface);
            self.unmap_focus_grab_surface(&id.surface);
            self.stacking.retain(|entry| entry != &id);
            self.reparent_children(&id, parent);
            let was_pinned = self.pinned_windows.remove(&id);
            let was_special = self.cleanup_sticky_and_scratchpad(&id);
            if was_pinned || was_special || self.has_stacking_priority() {
                self.refresh_stacking_order();
            }
            self.sync_always_on_top_window(&id.surface, false);
            if self.focused_window() == Some(&id) {
                self.cancel_keyboard();
            }
        }
        if self
            .windows
            .get(&surface_id)
            .is_some_and(|window| window.x11().is_some() && window.mapped != was_mapped)
        {
            self.refresh_x11_parents();
        }
        let changed = self.windows[&surface_id].mapped != was_mapped;
        if changed {
            self.refresh_minimized_branch(&surface_id);
        }
        if changed && was_mapped {
            self.restore_parent_focus(restore);
        }
        changed
    }

    pub(super) fn send_initial_configure(
        &mut self,
        surface: &WlSurface,
        proposal: Option<InitialConfigure>,
    ) -> bool {
        let surface_id = surface.id();
        let Some(native) = self
            .windows
            .get(&surface_id)
            .and_then(|window| window.native().cloned())
        else {
            return false;
        };
        if native.is_initial_configure_sent() {
            if let Some(window) = self.windows.get_mut(&surface_id) {
                window.pending_initial_configure = false;
            }
            return false;
        }
        self.refresh_window_decoration(&surface_id, false);
        self.prepare_toplevel_bounds(&native);
        self.refresh_window_suspension(&self.windows[&surface_id]);
        let has_mode_transition = self.windows[&surface_id].is_changing_mode();
        if !has_mode_transition {
            if let Some(size) =
                self.configure_restored_session_window(&self.windows[&surface_id].id)
            {
                let h = self.windows[&surface_id].titlebar_height;
                let content = Window::content_size_for_outer(size, h);
                native.with_pending_state(|pending| pending.size = Some(content));
            } else if let Some(proposal) = proposal {
                let window = &self.windows[&surface_id];
                let h = window.titlebar_height;
                let constrained = proposal
                    .size
                    .filter(|size| size.w > 0 && size.h > 0)
                    .map(|size| {
                        let outer = window.size_constraints().constrain(size);
                        Window::content_size_for_outer(outer, h)
                    });
                native.with_pending_state(|pending| {
                    super::layout::set_tiled_states(pending, proposal.tiled);
                    if let Some(content) = constrained {
                        pending.size = Some(content);
                    }
                });
            }
        }
        let serial = native.send_configure();
        self.initial_mode_configure(surface, serial);
        if let Some(window) = self.windows.get_mut(&surface_id) {
            window.pending_initial_configure = false;
        }
        true
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, native: ToplevelSurface) {
        let client_space = native
            .wl_surface()
            .client()
            .and_then(|client| super::ClientState::space(&client))
            .filter(|&space| self.spaces.is_agent(space));
        let surface_id = native.wl_surface().id();
        let id = WindowId {
            surface: surface_id.clone(),
            role: WindowRole::Native(native.xdg_toplevel().id()),
        };
        self.windows.insert(
            id.surface.clone(),
            Window {
                id,
                protocol: WindowProtocol::Native(native),
                space: client_space.unwrap_or_else(|| self.spaces.active()),
                mapped: false,
                mapping_order: 0,
                parent: None,
                output: None,
                location: None,
                motion: None,
                visual: Default::default(),
                resize: None,
                owner_resize: None,
                mode: Default::default(),
                tiled: None,
                constraint_floating: false,
                floating_override: false,
                floating: Default::default(),
                layout_limits: None,
                cached_content_geometry: None,
                cached_input_region: None,
                cached_fast_hit_rect: None,
                cached_surface_bbox: None,
                surface_generation: 0,
                metadata_generation: 0,
                chrome: Default::default(),
                decoration: Default::default(),
                titlebar_height: 0,
                titlebar_cache: Default::default(),
                foreign: None,
                management: None,
                visibility: Default::default(),
                icon: None,
                native_app_menu: None,
                always_on_top_control: None,
                pending_always_on_top: false,
                pending_initial_configure: false,
                block_out_id: smithay::backend::renderer::element::Id::new(),
            },
        );
        if self.kde_surface_decorations.contains_key(&surface_id) {
            self.refresh_window_decoration(&surface_id, false);
        }
    }

    fn toplevel_destroyed(&mut self, native: ToplevelSurface) {
        let id = native.wl_surface().id();
        if self
            .windows
            .get(&id)
            .is_some_and(|window| window.id.role == WindowRole::Native(native.xdg_toplevel().id()))
        {
            self.clear_icon(native.wl_surface());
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
        self.dialog_focus_dirty = true;
        self.placement_update = true;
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
        let parent_space = parent
            .as_ref()
            .and_then(|parent| self.windows.get(&parent.surface))
            .map(|parent| parent.space);
        let window = self.windows.get_mut(&native.wl_surface().id()).unwrap();
        let id = window.id.clone();
        if window.parent != parent {
            let has_parent = parent.is_some();
            window.parent = parent;
            if has_parent {
                let _ = self.cleanup_sticky_and_scratchpad(&id);
            }
            self.inherit_parent_pin(&id);
        }
        if let Some(space) = parent_space {
            self.set_branch_space(&id.surface, space);
        }
        self.raise_window_branch(&id.surface);
        self.refresh_minimized_branch(&id.surface);
        self.refresh_pointer(smithay::backend::input::InputTime::now());
        self.refresh_managed_toplevel(&native.wl_surface().id());
    }

    fn title_changed(&mut self, native: ToplevelSurface) {
        let surface = native.wl_surface().id();
        if let Some(window) = self.windows.get_mut(&surface) {
            window.metadata_generation = window.metadata_generation.wrapping_add(1);
        }
        self.refresh_foreign_toplevel(&surface);
        self.refresh_window_decoration(&surface, true);
        self.placement_update |= self.windows.get(&surface).is_some_and(Window::is_mapped);
    }

    fn app_id_changed(&mut self, native: ToplevelSurface) {
        let surface = native.wl_surface().id();
        if let Some(window) = self.windows.get_mut(&surface) {
            window.metadata_generation = window.metadata_generation.wrapping_add(1);
        }
        self.refresh_foreign_toplevel(&surface);
        self.refresh_window_decoration(&surface, true);
        self.placement_update |= self.windows.get(&surface).is_some_and(Window::is_mapped);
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
        let id = surface.wl_surface().id();
        if let Some(window) = self.windows.get(&id)
            && !self.client_maximize_allowed(window)
        {
            log::info!(
                target: "afar::window",
                "Ignoring client maximize request in tiled layout window={:?} mapping={:?} app_id={:?}",
                window.id,
                window.mapping_order(),
                window.app_id()
            );
            if surface.is_initial_configure_sent() {
                surface.send_configure();
            }
            return;
        }
        self.request_mode(surface, Some(true), None, true);
    }
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        log::info!(target: "afar::window", "Client minimize request surface={:?}", surface.wl_surface().id());
        if let Some(window) = self
            .windows
            .get(&surface.wl_surface().id())
            .filter(|window| window.native() == Some(&surface))
        {
            let id = window.id.clone();
            let changed = self.set_window_minimized(&id, true);
            log::info!(target: "afar::window", "Client minimize result window={id:?} changed={changed}");
        }
    }
    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(surface, Some(false), None, true);
    }
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        self.request_mode(surface, None, Some(true), true);
    }
    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.request_mode(surface, None, Some(false), true);
    }
}
