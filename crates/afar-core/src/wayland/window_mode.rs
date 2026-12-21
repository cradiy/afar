use smithay::{
    backend::renderer::element::solid::SolidColorBuffer,
    reexports::wayland_protocols::xdg::shell::server::{xdg_toplevel, xdg_wm_base},
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{get_parent, with_states},
        shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData},
    },
};

use super::{Resource, State, WaylandServer, Window, WindowId, WlSurface, transition::Opening};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    #[default]
    Normal,
    Maximized,
    Fullscreen,
}

/// Latest accepted size/mode intent, distinct from committed window geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPending {
    pub mode: WindowMode,
    pub size: Option<Size<i32, Logical>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowModeAction {
    /// Leave fullscreen for maximized mode, or toggle maximization otherwise.
    ToggleMaximize,
    /// Toggle fullscreen, retaining the maximized state underneath it.
    ToggleFullscreen,
    /// Set maximization, leaving fullscreen when enabling it.
    SetMaximized(bool),
    /// Set fullscreen intent, retaining the maximized state underneath it.
    SetFullscreen(bool),
    /// Clear both fullscreen and maximized intent.
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    mode: WindowMode,
    area: Option<Rectangle<i32, Logical>>,
}

#[derive(Debug)]
struct Transition {
    target: Target,
    first: Option<Serial>,
    restore_move: Option<RestoreMove>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct NormalRestore {
    location: Option<Point<i32, Logical>>,
    size: Option<Size<i32, Logical>>,
}

#[derive(Debug)]
enum RestoreMove {
    Pointer {
        fraction: Point<f64, Logical>,
        cursor: Point<f64, Logical>,
    },
    Keyboard {
        delta: Point<i32, Logical>,
    },
    Cancelled(NormalRestore),
}

#[derive(Debug, Default)]
pub(super) struct ModeState {
    maximized: bool,
    fullscreen: bool,
    applied: WindowMode,
    area: Option<Rectangle<i32, Logical>>,
    normal_location: Option<Point<i32, Logical>>,
    pub(super) normal_size: Option<Size<i32, Logical>>,
    transition: Option<Transition>,
    pub(super) backdrop: Option<SolidColorBuffer>,
}

impl Window {
    pub(super) fn fullscreen_area(
        &self,
        output: Rectangle<f64, Logical>,
    ) -> Option<Rectangle<f64, Logical>> {
        self.mode.backdrop.as_ref()?;
        let mut area = output;
        if let Some(origin) = self.tiled.and_then(|tile| tile.mode_origin) {
            area.loc = origin.to_f64();
        }
        area.loc += self.motion_offset();
        Some(area)
    }

    /// The mode applied by a client buffer commit, independent of pending requests.
    pub fn mode(&self) -> WindowMode {
        self.mode.applied
    }

    pub(super) fn mode_constrained_area(&self) -> Option<Rectangle<i32, Logical>> {
        (self.mode.applied != WindowMode::Normal)
            .then_some(self.mode.area)
            .flatten()
    }

    /// A mode or output-area transition still awaits its acknowledged buffer commit.
    pub fn is_changing_mode(&self) -> bool {
        self.mode.transition.is_some()
    }

    pub(super) fn accepts_floating_operation(&self) -> bool {
        self.tiled.is_none() && self.accepts_normal_operation()
    }

    pub(super) fn accepts_normal_operation(&self) -> bool {
        self.mode.applied == WindowMode::Normal && self.mode.transition.is_none()
    }

    pub(super) fn accepts_maximized_move(&self) -> bool {
        self.mode.applied == WindowMode::Maximized && self.mode.transition.is_none()
    }

    pub(super) fn normal_restore(&self) -> NormalRestore {
        NormalRestore {
            location: self.mode.normal_location,
            size: self.mode.normal_size,
        }
    }

    pub(super) fn normal_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        if let Some(tiled) = self.tiled {
            return Some(tiled.geometry);
        }
        let (location, size) = if self.accepts_normal_operation() {
            (
                self.location?,
                self.owner_resize
                    .as_ref()
                    .map_or_else(|| self.geometry().unwrap().size, |resize| resize.desired),
            )
        } else {
            (
                self.mode.normal_location.or(self.location)?,
                self.mode.normal_size?,
            )
        };
        Some(Rectangle::new(location, size))
    }

    pub(super) fn set_normal_geometry(&mut self, geometry: Rectangle<i32, Logical>) {
        self.mode.normal_location = Some(geometry.loc);
        self.mode.normal_size = Some(geometry.size);
    }

    pub(super) fn clear_normal_geometry(&mut self) {
        self.mode.normal_location = None;
        self.mode.normal_size = None;
    }

    pub(super) fn place_mode(&mut self, location: Point<i32, Logical>) {
        self.mode.normal_location = Some(location);
        self.location = Some(location);
        self.position_mode(self.geometry().unwrap().size);
    }

    /// Resolves a proposed placement through the currently applied window mode.
    /// The requested normal-mode restore position is retained separately on apply.
    pub fn location_for_placement(
        &self,
        location: Point<i32, Logical>,
    ) -> Option<Point<i32, Logical>> {
        self.geometry()
            .map(|geometry| self.mode_location(location, geometry.size))
    }

    fn mode_location(
        &self,
        normal: Point<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> Point<i32, Logical> {
        self.mode_location_for(normal, size, self.tiled.and_then(|tile| tile.mode_origin))
    }

    pub(super) fn mode_location_for(
        &self,
        normal: Point<i32, Logical>,
        size: Size<i32, Logical>,
        origin: Option<Point<i32, Logical>>,
    ) -> Point<i32, Logical> {
        match self.mode.applied {
            WindowMode::Normal => normal,
            WindowMode::Maximized => origin.unwrap_or(self.mode.area.unwrap().loc),
            WindowMode::Fullscreen => {
                let area = self.mode.area.unwrap();
                origin.unwrap_or(area.loc)
                    + Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2))
            }
        }
    }

    fn position_mode(&mut self, size: Size<i32, Logical>) {
        if let Some(location) = self.location {
            self.location =
                Some(self.mode_location(self.mode.normal_location.unwrap_or(location), size));
        }
    }

    fn remember_normal(&mut self, size: Size<i32, Logical>) {
        if let Some(tiled) = &self.tiled {
            self.mode.normal_location = Some(tiled.geometry.loc);
            self.mode.normal_size = Some(tiled.geometry.size);
        } else {
            self.mode.normal_location = self.location.or(self.mode.normal_location);
            self.mode.normal_size = Some(size);
        }
    }
}

impl WaylandServer {
    pub fn window_pending(&self, id: &WindowId) -> Option<WindowPending> {
        let window = self.window(id).filter(|window| window.mapped)?;
        let positive = |size: Size<i32, Logical>| size.w > 0 && size.h > 0;
        if let Some(x11) = window.x11() {
            let mut size = x11.last_configure().size;
            size.h = size.h.saturating_add(window.titlebar_height);
            return (size != window.geometry()?.size).then_some(WindowPending {
                mode: window.mode(),
                size: Some(size),
            });
        }
        let native = window.native().unwrap();
        if window.mode.transition.is_some() {
            let target = self.state.mode_target(window);
            let target_h = self.state.resolved_titlebar_height(window, target.mode);
            let size = target.area.map(|area| area.size).or_else(|| {
                window.mode.normal_size.map(|size| {
                    window
                        .size_constraints()
                        .with_titlebar_height(target_h)
                        .constrain(size)
                })
            });
            return Some(WindowPending {
                mode: target.mode,
                size: size.filter(|size| positive(*size)),
            });
        }
        if let Some(resize) = &window.owner_resize {
            return Some(WindowPending {
                mode: window.mode(),
                size: Some(resize.desired),
            });
        }
        let desired = with_states(window.surface(), |states| {
            let data = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            data.server_pending
                .clone()
                .unwrap_or_else(|| data.current_server_state())
                .size
        });
        let committed = native.with_committed_state(|state| state.and_then(|state| state.size));
        (window.resize.is_some() || desired != committed).then_some(WindowPending {
            mode: window.mode(),
            size: desired.filter(|size| positive(*size)),
        })
    }

    /// Changes mode intent for a placed native window on its assigned output.
    /// Toggles use desired state, including uncommitted changes, and coalesce
    /// behind the active mode configure. Scene geometry changes only on commit.
    /// Grabs owning this window and stale, unplaced or X11 targets are rejected. Returns
    /// whether intent changed; neither focus nor stacking is changed.
    pub fn change_window_mode(&mut self, id: &WindowId, action: WindowModeAction) -> bool {
        self.state.change_window_mode(id, action)
    }

    /// Control whether client-initiated maximize requests (`xdg_toplevel::set_maximized`
    /// and X11 maximize requests) are honored for managed non-floating windows.
    /// Compositor-initiated mode changes, fullscreen requests, floating windows,
    /// and Agent Spaces remain unaffected.
    pub fn set_client_maximize_requests(&mut self, enabled: bool) {
        self.state.client_maximize_requests = enabled;
    }
}

impl State {
    pub(super) fn client_maximize_allowed(&self, window: &Window) -> bool {
        self.client_maximize_requests
            || self.spaces.is_agent(window.space)
            || window.has_floating_override()
            || window.is_constraint_floating()
    }
    pub(super) fn change_window_mode(&mut self, id: &WindowId, action: WindowModeAction) -> bool {
        if self.session_lock.active() {
            return false;
        }
        if self.window_geometry_busy(id) {
            return false;
        }
        let Some(window) = self
            .window(id)
            .filter(|window| window.location.is_some() && window.accepts_tab_collection())
        else {
            return false;
        };
        if self.outputs.is_empty() && !self.agent_spaces.contains(window.space) {
            return false;
        }
        let old = (window.mode.maximized, window.mode.fullscreen);
        let desired = match action {
            WindowModeAction::ToggleMaximize => (!old.0 || old.1, false),
            WindowModeAction::ToggleFullscreen => (old.0, !old.1),
            WindowModeAction::SetMaximized(value) => (value, old.1 && !value),
            WindowModeAction::SetFullscreen(value) => (old.0, value),
            WindowModeAction::Restore => (false, false),
        };
        if desired == old {
            return false;
        }
        if let Some(native) = window.native().cloned() {
            self.request_mode(native, Some(desired.0), Some(desired.1), false);
            return true;
        }
        if let Some(x11) = window.x11().cloned() {
            self.request_x11_mode(&x11, Some(desired.0), Some(desired.1));
            return true;
        }
        false
    }

    pub(super) fn request_x11_mode(
        &mut self,
        x11: &smithay::xwayland::X11Surface,
        maximized: Option<bool>,
        fullscreen: Option<bool>,
    ) {
        let Some(id) = self
            .windows
            .values()
            .find(|window| window.x11() == Some(x11) && window.accepts_tab_collection())
            .map(|window| window.id.clone())
        else {
            return;
        };
        let window = &self.windows[&id.surface];
        let normal = window.normal_geometry();
        self.supersede_interaction(&id);
        let window = self.windows.get_mut(&id.surface).unwrap();
        if let Some(value) = maximized {
            window.mode.maximized = value && !self.outputs.is_empty();
        }
        if let Some(value) = fullscreen {
            window.mode.fullscreen = value && !self.outputs.is_empty();
        }
        if window.mapped && window.location.is_some() {
            self.apply_x11_mode(&id.surface, normal);
        }
    }

    pub(super) fn apply_x11_mode(
        &mut self,
        id: &super::ObjectId,
        normal: Option<Rectangle<i32, Logical>>,
    ) {
        self.observe_surface(id, super::WindowChange::Geometry);
        let animate = self.animate_placements();
        let window = &self.windows[id];
        let Some(x11) = window.x11().cloned() else {
            return;
        };
        let from = window.mode.applied;
        let previous_rect = window
            .location
            .zip(window.geometry())
            .map(|(loc, geom)| Rectangle::new(loc, geom.size));
        let previous_opacity = window.visual.opacity();
        let target = self.mode_target(window);
        let target_h = self.resolved_titlebar_height(window, target.mode);
        let output_bounds = self
            .window_output(window)
            .map(|output| output.configuration.bounds().size.to_i32_ceil());

        let window = self.windows.get_mut(id).unwrap();
        if window.mode.applied == WindowMode::Normal && window.mapped {
            if let Some(normal) = normal {
                window.mode.normal_location = Some(normal.loc);
                window.mode.normal_size = Some(normal.size);
            } else if let Some(outer) = window.geometry() {
                window.remember_normal(outer.size);
            }
        }
        let outer_size = match target.area {
            Some(area) => window
                .size_constraints()
                .with_titlebar_height(target_h)
                .constrain(area.size),
            None => window
                .mode
                .normal_size
                .map(|size| {
                    window
                        .size_constraints()
                        .with_titlebar_height(target_h)
                        .constrain(size)
                })
                .or_else(|| window.geometry().map(|geom| geom.size))
                .unwrap_or_else(|| (1, 1).into()),
        };
        window.mode.applied = target.mode;
        window.mode.area = target.area;
        window.titlebar_height = target_h;
        window.refresh_decoration_effective_for_mode(target.mode);
        if target.mode == WindowMode::Fullscreen {
            if let Some(bounds) = output_bounds {
                window
                    .mode
                    .backdrop
                    .get_or_insert_with(|| SolidColorBuffer::new(bounds, [0., 0., 0., 1.]));
            }
        } else {
            window.mode.backdrop = None;
        }
        window.position_mode(outer_size);
        let target_loc = window.location.unwrap_or_default();
        if animate
            && matches!(
                (from, target.mode),
                (WindowMode::Normal, WindowMode::Maximized)
                    | (WindowMode::Maximized, WindowMode::Normal)
                    | (WindowMode::Maximized, WindowMode::Maximized)
            )
            && !window.is_minimized()
            && let Some(prev) = previous_rect
        {
            let prev_visual = window.visual_geometry_before_commit(prev.size).unwrap_or(prev.to_f64());
            let next_visual = Rectangle::new(target_loc, outer_size).to_f64();
            window.motion = None;
            window.visual.opening = (prev_visual != next_visual || previous_opacity < 1.)
                .then(|| Opening::from_geometry(prev_visual, previous_opacity));
        }

        let content_loc = window.content_geometry().map_or((0, 0).into(), |g| g.loc);
        let content_size = Window::content_size_for_outer(outer_size, target_h);
        let configure_rect = Rectangle::new(
            target_loc + Point::from((0, target_h)) - content_loc,
            content_size,
        );
        self.xwm_result(x11.set_maximized(target.mode == WindowMode::Maximized));
        self.xwm_result(x11.set_fullscreen(target.mode == WindowMode::Fullscreen));
        self.xwm_result(x11.configure(configure_rect));

        let id_clone = self.windows[id].id.clone();
        self.placement_update = true;
        self.output_update = true;
        self.refresh_root_popups(id);
        self.refresh_input_popup();
        self.refresh_managed_toplevel(id);
        if self.has_stacking_priority() {
            self.refresh_stacking_order();
        }
        let surface = self.windows[&id_clone.surface].surface().clone();
        self.refresh_output_tree(&surface);
    }

    pub(super) fn request_mode(
        &mut self,
        native: ToplevelSurface,
        maximized: Option<bool>,
        fullscreen: Option<bool>,
        reply: bool,
    ) {
        let id = native.wl_surface().id();
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let has_output = !self.outputs.is_empty() || self.agent_spaces.contains(window.space);
        log::info!(target: "afar::window", "Mode request window={:?} mapping={:?} app_id={:?} maximized={maximized:?} fullscreen={fullscreen:?} current={:?} output={} locked={}", window.id, window.mapping_order(), window.app_id(), window.mode(), has_output, self.session_lock.active());
        let normal = window.normal_geometry();
        let window_id = window.id.clone();
        self.supersede_interaction(&window_id);
        let window = self.windows.get_mut(&id).unwrap();
        if let Some(value) = maximized {
            window.mode.maximized = value && has_output;
        }
        if let Some(value) = fullscreen {
            window.mode.fullscreen = value && has_output;
        }
        self.configure_mode(&id, reply, normal);
    }

    fn mode_target(&self, window: &Window) -> Target {
        let output = self.window_output(window);
        let area = output
            .map(|output| {
                let configuration = output.configuration;
                Rectangle::new(
                    configuration.location,
                    configuration
                        .size
                        .to_f64()
                        .to_logical(configuration.scale)
                        .to_i32_round(),
                )
            })
            .or_else(|| {
                self.agent_spaces.configuration(window.space).map(|config| {
                    Rectangle::new(
                        (0, 0).into(),
                        config.bounds().size.to_i32_round(),
                    )
                })
            });
        let area = if window.mode.maximized && !window.mode.fullscreen {
            output.map(|output| output.work_area).or(area)
        } else {
            area
        };
        let mode = if window.mode.fullscreen {
            WindowMode::Fullscreen
        } else if window.mode.maximized {
            WindowMode::Maximized
        } else {
            WindowMode::Normal
        };
        Target {
            mode,
            area: if mode == WindowMode::Normal {
                None
            } else {
                area
            },
        }
    }

    pub(super) fn force_reconfigure_mode(&mut self, id: &super::ObjectId) {
        self.configure_mode_inner(id, false, None, true);
    }

    pub(super) fn configure_mode(
        &mut self,
        id: &super::ObjectId,
        reply: bool,
        normal: Option<Rectangle<i32, Logical>>,
    ) {
        self.configure_mode_inner(id, reply, normal, false);
    }

    fn configure_mode_inner(
        &mut self,
        id: &super::ObjectId,
        reply: bool,
        normal: Option<Rectangle<i32, Logical>>,
        force_size: bool,
    ) {
        self.observe_surface(id, super::WindowChange::Geometry);
        let window = &self.windows[id];
        let target = self.mode_target(window);
        let mode = target.mode;
        let target_h = self.resolved_titlebar_height(window, mode);
        let Some(native) = window.native().cloned() else {
            return;
        };
        let suspension_changed = self.prepare_toplevel_suspension(
            &native,
            window.is_minimized() || self.scrolling_window_offscreen(window),
        );
        let hints_changed = self.prepare_toplevel_bounds(&native) || suspension_changed;
        let window = self.windows.get_mut(id).unwrap();
        // One geometry transition is in flight. Later intent coalesces until a
        // commit applies it; activation and repeated replies carry the same plan.
        if window
            .mode
            .transition
            .as_ref()
            .is_some_and(|transition| transition.first.is_some())
        {
            if (reply || hints_changed) && native.is_initial_configure_sent() {
                native.send_configure();
            }
            return;
        }
        let applied = Target {
            mode: window.mode.applied,
            area: window.mode.area,
        };
        if target != applied || window.mode.transition.is_some() || force_size {
            if window.mode.applied == WindowMode::Normal
                && window.mode.transition.is_none()
                && window.mapped
            {
                if let Some(normal) = normal {
                    window.mode.normal_location = Some(normal.loc);
                    window.mode.normal_size = Some(normal.size);
                } else {
                    window.remember_normal(window.geometry().unwrap().size);
                }
            }
            let outer_size = match target.area {
                Some(area) => area.size,
                None => window
                    .mode
                    .normal_size
                    .map(|size| {
                        window
                            .size_constraints()
                            .with_titlebar_height(target_h)
                            .constrain(size)
                    })
                    .unwrap_or_else(|| (0, 0).into()),
            };
            let content_size = Window::content_size_for_outer(outer_size, target_h);
            native.with_pending_state(|state| {
                super::layout::set_tiled_states(
                    state,
                    mode == WindowMode::Normal && window.tiled.is_some(),
                );
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.states.unset(xdg_toplevel::State::Resizing);
                match mode {
                    WindowMode::Maximized => state.states.set(xdg_toplevel::State::Maximized),
                    WindowMode::Fullscreen => state.states.set(xdg_toplevel::State::Fullscreen),
                    WindowMode::Normal => false,
                };
                state.fullscreen_output = None;
                state.size = Some(content_size);
            });
            let first = native
                .is_initial_configure_sent()
                .then(|| native.send_configure());
            window.mode.transition = Some(Transition {
                target,
                first,
                restore_move: None,
            });
        } else if (reply || hints_changed) && native.is_initial_configure_sent() {
            native.send_configure();
        }
    }

    pub(super) fn initial_mode_configure(&mut self, surface: &WlSurface, serial: Serial) {
        if let Some(transition) = self
            .windows
            .get_mut(&surface.id())
            .unwrap()
            .mode
            .transition
            .as_mut()
        {
            transition.first = Some(serial);
        }
    }

    pub(super) fn commit_mode(&mut self, surface: &WlSurface) {
        let animate = self.animate_placements();
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let Some((serial, configured_size, maximized, fullscreen, tiled, next_titlebar_height)) =
            (|| {
                let window = self
                    .windows
                    .get(&root.id())
                    .filter(|window| window.mapped && window.native().is_some())?;
                let (serial, configured_size, maximized, fullscreen, tiled) =
                    window.native().unwrap().with_cached_state(|state| {
                        let configure = state
                            .last_acked
                            .as_ref()
                            .expect("mapped windows have a committed configure");
                        (
                            configure.serial,
                            configure.state.size,
                            configure
                                .state
                                .states
                                .contains(xdg_toplevel::State::Maximized),
                            configure
                                .state
                                .states
                                .contains(xdg_toplevel::State::Fullscreen),
                            configure
                                .state
                                .states
                                .contains(xdg_toplevel::State::TiledLeft),
                        )
                    });
                let next_titlebar_height = window
                    .mode
                    .transition
                    .as_ref()
                    .filter(|transition| transition.first.is_some_and(|first| serial >= first))
                    .map(|transition| self.resolved_titlebar_height(window, transition.target.mode));
                Some((
                    serial,
                    configured_size,
                    maximized,
                    fullscreen,
                    tiled,
                    next_titlebar_height,
                ))
            })()
        else {
            return;
        };
        let mut restore_move = None;
        let mut visual_from = None;
        let window = self.windows.get_mut(&root.id()).unwrap();
        let content_geometry = window.content_geometry().unwrap();
        let prospective_outer_h = next_titlebar_height.unwrap_or(window.titlebar_height);
        let prospective_outer_size: Size<i32, Logical> = (
            content_geometry.size.w,
            content_geometry.size.h.saturating_add(prospective_outer_h),
        )
            .into();
        let previous_size = window
            .floating
            .committed_size
            .replace(prospective_outer_size);
        if window.floating_override
            && window.mode.applied == WindowMode::Normal
            && previous_size != Some(prospective_outer_size)
        {
            self.placement_update = true;
        }
        if !tiled
            && !maximized
            && !fullscreen
            && window.tiled.is_none()
            && window.mode.applied == WindowMode::Normal
            && configured_size.is_none_or(|size| size.w == 0 && size.h == 0)
        {
            window.floating.natural_size = Some(prospective_outer_size);
        }
        if let Some(size) = configured_size
            && ((maximized && content_geometry.size != size)
                || (fullscreen
                    && (content_geometry.size.w > size.w || content_geometry.size.h > size.h)))
        {
            window.native().unwrap().client().xdg_wm_base().post_error(
                xdg_wm_base::Error::InvalidSurfaceState,
                "window geometry does not obey its committed maximized/fullscreen configure",
            );
            return;
        }
        if window.mode.applied == WindowMode::Normal
            && tiled == window.tiled.is_some()
            && !maximized
            && !fullscreen
        {
            window.remember_normal(prospective_outer_size);
        }
        let applies = next_titlebar_height.is_some();
        if applies {
            log::info!(target: "afar::window", "Mode commit window={:?} serial={serial:?} geometry={content_geometry:?} maximized={maximized} fullscreen={fullscreen}", window.id);
            self.placement_update = true;
            let transition = window.mode.transition.take().unwrap();
            let from = window.mode.applied;
            let to = transition.target.mode;
            if animate
                && transition.restore_move.is_none()
                && !(from == WindowMode::Normal && to == WindowMode::Normal)
                && !window.is_minimized()
                && let Some(previous_size) = previous_size
                && let Some(geometry) = window.visual_geometry_before_commit(previous_size)
            {
                visual_from = Some((geometry, window.visual.opacity()));
            }
            restore_move = transition.restore_move;
            window.mode.applied = transition.target.mode;
            window.mode.area = transition.target.area;
            window.titlebar_height = next_titlebar_height.unwrap();
            window.refresh_decoration_effective_for_mode(transition.target.mode);
            if window.mode.applied == WindowMode::Fullscreen {
                let size = window
                    .output
                    .as_ref()
                    .and_then(|output| self.outputs.get(&output.downgrade()))
                    .map(|output| output.configuration)
                    .or_else(|| self.agent_spaces.configuration(window.space))
                    .expect("fullscreen window has a registered output or agent space")
                    .bounds()
                    .size
                    .to_i32_ceil();
                window
                    .mode
                    .backdrop
                    .get_or_insert_with(|| SolidColorBuffer::new(size, [0., 0., 0., 1.]));
            } else {
                window.mode.backdrop = None;
            }
        }
        let geometry = window.geometry().unwrap();
        // Normal client redraws must not snap a dragged tile back to its slot.
        if !(window.tiled.is_some()
            && self
                .interaction
                .as_ref()
                .is_some_and(|interaction| interaction.window == window.id))
        {
            window.position_mode(geometry.size);
        }
        if let Some((previous, opacity)) = visual_from {
            let target = Rectangle::new(window.location.unwrap(), geometry.size).to_f64();
            window.motion = None;
            window.visual.opening = (previous != target || opacity < 1.)
                .then(|| Opening::from_geometry(previous, opacity));
        }
        let placement = match restore_move.as_ref() {
            Some(RestoreMove::Pointer { fraction, cursor }) => {
                let offset: Point<f64, Logical> = (
                    fraction.x * f64::from(geometry.size.w),
                    fraction.y * f64::from(geometry.size.h),
                )
                    .into();
                let requested = (*cursor - offset).to_i32_round();
                Some((
                    window.floating_move_location(&self.outputs, requested),
                    *cursor,
                ))
            }
            Some(RestoreMove::Keyboard { delta }) => {
                let origin = window.location.unwrap();
                Some((
                    (
                        origin.x.saturating_add(delta.x),
                        origin.y.saturating_add(delta.y),
                    )
                        .into(),
                    (0., 0.).into(),
                ))
            }
            _ => None,
        };
        if let Some((location, start)) = placement {
            window.place_mode(location);
            let id = window.id.clone();
            self.commit_restored_move(&id, Rectangle::new(location, geometry.size), start);
        }
        if applies {
            self.refresh_window_decoration(&root.id(), false);
            self.configure_mode(&root.id(), false, None);
            if let Some(RestoreMove::Cancelled(original)) = restore_move {
                self.restore_normal_record(&root.id(), original);
            }
            self.refresh_managed_toplevel(&root.id());
            if self.has_stacking_priority() {
                self.refresh_stacking_order();
            }
            self.refresh_dmabuf_scanout_feedback();
        }
    }

    pub(super) fn start_restore_move(
        &mut self,
        id: &WindowId,
        initial: Rectangle<i32, Logical>,
        start: Point<f64, Logical>,
        cursor: Point<f64, Logical>,
    ) {
        let fraction: Point<f64, Logical> = (
            ((start.x - f64::from(initial.loc.x)) / f64::from(initial.size.w.max(1))).clamp(0., 1.),
            ((start.y - f64::from(initial.loc.y)) / f64::from(initial.size.h.max(1))).clamp(0., 1.),
        )
            .into();
        if self.window(id).is_some_and(|window| window.x11().is_some()) {
            {
                let window = self.windows.get_mut(&id.surface).unwrap();
                window.mode.maximized = false;
                window.mode.fullscreen = false;
            }
            self.apply_x11_mode(&id.surface, None);
            let outer_size = self
                .window(id)
                .and_then(|window| window.mode.normal_size.or_else(|| window.geometry().map(|g| g.size)))
                .unwrap_or(initial.size);
            let offset: Point<f64, Logical> = (
                fraction.x * f64::from(outer_size.w),
                fraction.y * f64::from(outer_size.h),
            )
                .into();
            let requested = (cursor - offset).to_i32_round();
            let location = self
                .window(id)
                .unwrap()
                .floating_move_location(&self.outputs, requested);
            {
                let window = self.windows.get_mut(&id.surface).unwrap();
                window.place_mode(location);
            }
            self.placed_x11(id);
            self.commit_restored_move(id, Rectangle::new(location, outer_size), cursor);
            return;
        }
        self.begin_move_restore(id).restore_move = Some(RestoreMove::Pointer { fraction, cursor });
    }

    fn begin_move_restore(&mut self, id: &WindowId) -> &mut Transition {
        let window = self.windows.get_mut(&id.surface).unwrap();
        window.mode.maximized = false;
        window.mode.fullscreen = false;
        // Continue the admitted operation without superseding it. Pointer motion
        // also enters here while its grab holds the pointer lock.
        self.configure_mode(&id.surface, false, None);
        self.windows
            .get_mut(&id.surface)
            .unwrap()
            .mode
            .transition
            .as_mut()
            .unwrap()
    }

    pub(super) fn step_keyboard_restore_move(
        &mut self,
        id: &WindowId,
        step: Point<i32, Logical>,
    ) -> Option<bool> {
        if self.window(id).unwrap().accepts_maximized_move() {
            if self.window(id).is_some_and(|window| window.x11().is_some()) {
                {
                    let window = self.windows.get_mut(&id.surface).unwrap();
                    window.mode.maximized = false;
                    window.mode.fullscreen = false;
                }
                self.apply_x11_mode(&id.surface, None);
                let origin = self.window(id).unwrap().location.unwrap();
                let next = (
                    origin.x.saturating_add(step.x),
                    origin.y.saturating_add(step.y),
                )
                    .into();
                self.windows.get_mut(&id.surface).unwrap().place_mode(next);
                self.placed_x11(id);
                let outer_size = self
                    .window(id)
                    .and_then(|window| window.geometry().map(|g| g.size))
                    .unwrap_or((1, 1).into());
                self.commit_restored_move(id, Rectangle::new(next, outer_size), (0., 0.).into());
                return Some(true);
            }
            self.begin_move_restore(id).restore_move = Some(RestoreMove::Keyboard { delta: step });
            return Some(true);
        }
        let transition = self
            .windows
            .get_mut(&id.surface)
            .unwrap()
            .mode
            .transition
            .as_mut()?;
        let Some(RestoreMove::Keyboard { delta }) = &mut transition.restore_move else {
            return None;
        };
        let next = (
            delta.x.saturating_add(step.x),
            delta.y.saturating_add(step.y),
        )
            .into();
        let changed = *delta != next;
        *delta = next;
        Some(changed)
    }

    pub(super) fn update_restore_move(
        &mut self,
        id: &WindowId,
        location: Point<f64, Logical>,
    ) -> bool {
        if let Some(RestoreMove::Pointer { cursor, .. }) = self
            .windows
            .get_mut(&id.surface)
            .unwrap()
            .mode
            .transition
            .as_mut()
            .and_then(|transition| transition.restore_move.as_mut())
        {
            *cursor = location;
            true
        } else {
            false
        }
    }

    pub(super) fn retire_restore_move(&mut self, id: &WindowId) {
        if let Some(transition) = self
            .windows
            .get_mut(&id.surface)
            .unwrap()
            .mode
            .transition
            .as_mut()
            && matches!(
                transition.restore_move,
                Some(RestoreMove::Pointer { .. } | RestoreMove::Keyboard { .. })
            )
        {
            transition.restore_move = None;
        }
    }

    fn restore_normal_record(&mut self, id: &super::ObjectId, original: NormalRestore) {
        let window = self.windows.get_mut(id).unwrap();
        window.mode.normal_location = original.location;
        window.mode.normal_size = original.size;
    }

    pub(super) fn cancel_restored_move(&mut self, id: &WindowId, original: NormalRestore) {
        let window = self.window(id).unwrap();
        if let Some(native) = window.native().cloned() {
            self.request_mode(native, Some(true), Some(false), false);
            if let Some(transition) = self
                .windows
                .get_mut(&id.surface)
                .unwrap()
                .mode
                .transition
                .as_mut()
                && transition.target.mode == WindowMode::Normal
            {
                // The already-sent restore configure still needs a commit. Preserve
                // the original normal-mode record after queuing the maximized reply.
                transition.restore_move = Some(RestoreMove::Cancelled(original));
            } else {
                self.restore_normal_record(&id.surface, original);
            }
        } else if let Some(x11) = window.x11().cloned() {
            self.request_x11_mode(&x11, Some(true), Some(false));
            self.restore_normal_record(&id.surface, original);
        }
    }

    pub(super) fn reconfigure_window_modes(&mut self) {
        let ids: Vec<_> = self.windows.keys().cloned().collect();
        for id in ids {
            let window = self.windows.get_mut(&id).unwrap();
            let backdrop_size = window
                .output
                .as_ref()
                .and_then(|output| self.outputs.get(&output.downgrade()))
                .map(|output| output.configuration.bounds().size.to_i32_ceil())
                .or_else(|| {
                    self.agent_spaces
                        .configuration(window.space)
                        .map(|config| config.bounds().size.to_i32_ceil())
                });
            if let (Some(size), Some(backdrop)) = (backdrop_size, &mut window.mode.backdrop) {
                backdrop.resize(size);
            }
            if window.x11().is_some() {
                if window.mode() != WindowMode::Normal {
                    self.apply_x11_mode(&id, None);
                }
            } else {
                self.configure_mode(&id, false, None);
            }
        }
    }

    pub(super) fn remove_window_modes_output(&mut self, identity: &smithay::output::WeakOutput) {
        let ids: Vec<_> = self
            .windows
            .iter()
            .filter(|(_, window)| {
                window
                    .output
                    .as_ref()
                    .is_some_and(|output| output == identity)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let window = self.windows.get_mut(&id).unwrap();
            let is_x11 = window.x11().is_some();
            let mode = &mut window.mode;
            if mode.applied == WindowMode::Normal && mode.transition.is_none() {
                if !is_x11 {
                    self.configure_mode(&id, false, None);
                }
                continue;
            }
            mode.maximized = false;
            mode.fullscreen = false;
            mode.applied = WindowMode::Normal;
            mode.area = None;
            mode.backdrop = None;
            if is_x11 {
                if window.location.is_some() {
                    window.location = mode.normal_location.or(window.location);
                }
                self.apply_x11_mode(&id, None);
                continue;
            }
            // A fresh normal configure is a barrier against old output plans.
            mode.transition = Some(Transition {
                target: Target {
                    mode: WindowMode::Normal,
                    area: None,
                },
                first: None,
                restore_move: None,
            });
            if window.location.is_some() {
                window.location = window.mode.normal_location.or(window.location);
            }
            self.configure_mode(&id, false, None);
        }
    }
}
