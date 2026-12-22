use std::{
    cell::{Cell, RefCell},
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{Arc, Weak},
    time::Duration,
};

use super::{
    InputActivity, State, Window, WindowId, WindowSizeConstraints, WlSurface,
    window::{WindowProtocol, WindowRole},
};
use smithay::{
    reexports::{
        calloop::{EventLoop, channel},
        wayland_server::{Client, DisplayHandle, Resource},
    },
    utils::{Logical, Point, Rectangle, Size},
    wayland::{selection::SelectionTarget, xwayland_shell::{XWaylandShellHandler, XWaylandShellState}},
    xwayland::{
        X11Surface, X11Wm, XwmHandler,
        xwm::{Reorder, WmWindowProperty, XwmId},
    },
};

pub(super) struct Runtime {
    pub event_loop: EventLoop<'static, State>,
    connection: UnixStream,
}
impl Runtime {
    pub fn new(connection: UnixStream, client: Client) -> io::Result<Self> {
        let event_loop = EventLoop::try_new()?;
        let cancellation = connection.try_clone()?;
        let (sender, source) = channel::sync_channel(1);
        event_loop
            .handle()
            .insert_source(source, |event, _, state: &mut State| {
                if let channel::Event::Msg(result) = event {
                    state.xwm_setup = Some(result);
                }
            })
            .map_err(|error| io::Error::other(error.to_string()))?;
        std::thread::Builder::new()
            .name("afar-xwm-start".into())
            .spawn(move || {
                let result = X11Wm::prepare_wm(
                    connection,
                    client,
                    "Afar",
                    Some(&[
                        "_NET_SUPPORTING_WM_CHECK",
                        "_NET_WM_NAME",
                        "_NET_WM_ICON",
                        "_NET_CLIENT_LIST",
                        "_NET_CLIENT_LIST_STACKING",
                        "_NET_ACTIVE_WINDOW",
                        "_NET_WM_STATE",
                        "_NET_WM_STATE_FOCUSED",
                        "_NET_WM_STATE_MAXIMIZED_VERT",
                        "_NET_WM_STATE_MAXIMIZED_HORZ",
                        "_NET_WM_STATE_FULLSCREEN",
                        "_NET_WM_STATE_ABOVE",
                        "_NET_WM_STATE_HIDDEN",
                        "_NET_WM_STATE_MODAL",
                        "_NET_WM_STATE_DEMANDS_ATTENTION",
                        "_NET_WM_MOVERESIZE",
                    ]),
                    true,
                )
                .map_err(|error| error.to_string());
                // Closing the receiver cancels startup. A prepared connection is
                // dropped on this worker if the compositor has already retired it.
                let _ = sender.send(result);
            })?;
        Ok(Self {
            event_loop,
            connection: cancellation,
        })
    }
    pub fn dispatch(&mut self, state: &mut State, display: &DisplayHandle) -> io::Result<bool> {
        self.event_loop.dispatch(Duration::ZERO, state)?;
        if let Some(result) = state.xwm_setup.take() {
            let prepared = result.map_err(|error| io::Error::other(error.to_string()))?;
            let mut wm = prepared
                .register(self.event_loop.handle(), display)
                .map_err(|error| io::Error::other(error.to_string()))?;
            wm.set_keyboard_focus(None)
                .map_err(|error| io::Error::other(error.to_string()))?;
            state.xwm = Some(wm);
            state.sync_compositor_selection_to_xwm();
            state.sync_xwayland_xsettings();
            return Ok(true);
        }
        Ok(false)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(std::net::Shutdown::Both);
    }
}

// Protocol-resource identity and parent intent precede a mapped desktop
// window. Weak generation tokens cannot bind a transient to a recycled XID.
pub(super) struct X11Identity {
    generation: Arc<()>,
    parent: RefCell<Option<Weak<()>>>,
    pub(super) client_positioned: Cell<bool>,
}

pub(super) struct X11OverrideRedirect {
    pub(super) surface: WlSurface,
    pub(super) window: X11Surface,
    pub(super) space: super::SpaceId,
    pub(super) location: Point<i32, Logical>,
    pub(super) mapped: bool,
}

pub(super) fn xwayland_xsettings_dpi(scale: f64) -> (i32, i32, i32) {
    let scale = scale.max(1.0);
    let int_scale = scale.floor().max(1.0) as i32;
    let xft_dpi = (scale * 96.0 * 1024.0).round() as i32;
    let gdk_unscaled_dpi = ((scale / f64::from(int_scale)) * 96.0 * 1024.0).round() as i32;
    (xft_dpi, int_scale, gdk_unscaled_dpi)
}

impl State {
    pub(super) fn desired_xwayland_scale(&self) -> f64 {
        self.outputs
            .iter()
            .map(|output| output.configuration.scale)
            .fold(1.0_f64, f64::max)
            .max(1.0)
    }

    pub(super) fn sync_xwayland_xsettings(&mut self) {
        let scale = self.desired_xwayland_scale();
        let (xft_dpi, int_scale, gdk_unscaled_dpi) = xwayland_xsettings_dpi(scale);
        let Some(xwm) = self.xwm.as_mut() else {
            return;
        };
        use smithay::xwayland::xwm::settings::Value;
        if let Err(error) = xwm.set_xsettings(
            [
                ("Xft/DPI".to_owned(), Value::Integer(xft_dpi)),
                (
                    "Gdk/WindowScalingFactor".to_owned(),
                    Value::Integer(int_scale),
                ),
                (
                    "Gdk/UnscaledDPI".to_owned(),
                    Value::Integer(gdk_unscaled_dpi),
                ),
            ]
            .into_iter(),
        ) {
            log::warn!("Failed to update XWayland XSETTINGS: {error}");
        }
    }

    pub(super) fn sync_xwayland_scale(&mut self) {
        let Some(client) = self.xwayland_client.as_ref() else {
            return;
        };
        let new_scale = self.desired_xwayland_scale();
        let state = super::xwayland::compositor_state(client);
        if (state.client_scale() - new_scale).abs() <= f64::EPSILON {
            return;
        }
        state.set_client_scale(new_scale);
        for output in self.outputs.iter() {
            output.output.change_current_state(None, None, None, None);
        }
        self.sync_xwayland_xsettings();
        let x11_ids: Vec<_> = self
            .windows
            .values()
            .filter(|window| window.x11().is_some() && window.mapped && window.location.is_some())
            .map(|window| window.id.clone())
            .collect();
        for id in x11_ids {
            self.placed_x11(&id);
        }
    }

    fn xwayland_client_scale(&self) -> f64 {
        self.xwayland_client.as_ref().map_or(1.0, |client| {
            super::xwayland::compositor_state(client).client_scale()
        })
    }

    pub(super) fn xwm_result<T, E: std::fmt::Display>(
        &mut self,
        result: Result<T, E>,
    ) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                if self.xwm_error.is_none() {
                    self.xwm_error = Some(error.to_string());
                }
                None
            }
        }
    }
    pub(super) fn sync_x11_stacking(&mut self) {
        if self.xwm.is_none() {
            return;
        }
        let active_space = self.spaces.active();
        let mut visible = Vec::new();
        let mut hidden = Vec::new();
        for window in self.scene_windows(None) {
            let Some(x11) = window.x11() else {
                continue;
            };
            let is_visible = window.space == active_space
                && !window.is_minimized()
                && !self.window_scratchpad_hidden(window);
            if is_visible {
                visible.push(x11.clone());
            } else {
                hidden.push(x11.clone());
            }
        }
        visible.extend(hidden);
        // Smithay's `update_stacking_order_downwards` uses `StackMode::BELOW`
        // (`last_pos < pos`), so it expects top-to-bottom order (its docstring
        // is inverted relative to `StackingDirection::Downwards`).
        if let Some(xwm) = self.xwm.as_mut() {
            let result = xwm.update_stacking_order_downwards(visible.iter());
            self.xwm_result(result);
        }
    }
    pub(super) fn placed_x11(&mut self, id: &WindowId) {
        if let Some(window) = self.windows.get(&id.surface)
            && let Some(x11) = window.x11().cloned()
        {
            let mut geometry = x11.last_configure();
            let content_loc = window.content_geometry().unwrap().loc;
            geometry.loc = window.location.unwrap()
                + smithay::utils::Point::from((0, window.titlebar_height))
                - content_loc;
            self.xwm_result(x11.configure(geometry));
        }
    }
    fn record_x11_window(&mut self, window: &X11Surface) {
        let generation = Arc::new(());
        self.x11_ids
            .insert(window.window_id(), Arc::downgrade(&generation));
        window.user_data().insert_if_missing(|| X11Identity {
            generation,
            parent: RefCell::new(None),
            client_positioned: Cell::new(window.last_configure().loc != (0, 0).into()),
        });
        self.update_x11_parent_intent(window);
    }
    fn update_x11_parent_intent(&mut self, window: &X11Surface) {
        let parent = window
            .is_transient_for()
            .and_then(|xid| self.x11_ids.get(&xid).cloned());
        *window
            .user_data()
            .get::<X11Identity>()
            .expect("X11 CreateNotify precedes properties")
            .parent
            .borrow_mut() = parent;
    }
    pub(super) fn refresh_x11_parents(&mut self) {
        let candidates: Vec<_> = self
            .windows
            .values()
            .filter_map(|window| {
                let x11 = window.x11()?;
                Some((
                    window.id.clone(),
                    x11.user_data()
                        .get::<X11Identity>()
                        .unwrap()
                        .parent
                        .borrow()
                        .clone(),
                ))
            })
            .collect();
        for (id, parent) in candidates {
            let parent = parent.and_then(|generation| {
                self.windows
                    .values()
                    .find(|window| {
                        window.mapped
                            && window.x11().is_some_and(|x11| {
                                Weak::ptr_eq(
                                    &generation,
                                    &Arc::downgrade(
                                        &x11.user_data().get::<X11Identity>().unwrap().generation,
                                    ),
                                )
                            })
                    })
                    .map(|window| window.id.clone())
            });
            let mut ancestor = parent.clone();
            let mut cyclic = false;
            while let Some(current) = ancestor {
                if current == id {
                    cyclic = true;
                    break;
                }
                ancestor = self.windows[&current.surface].parent.clone();
            }
            let parent = parent.filter(|_| !cyclic);
            if self.windows[&id.surface].parent != parent {
                self.placement_update = true;
                self.dialog_focus_dirty = true;
                self.windows.get_mut(&id.surface).unwrap().parent = parent;
                self.inherit_parent_pin(&id);
                if !self.raise_window_branch(&id.surface) {
                    self.sync_x11_stacking();
                }
                self.refresh_minimized_branch(&id.surface);
                self.refresh_managed_toplevel(&id.surface);
            }
        }
    }
    fn find_x11_window(&self, x11: &X11Surface) -> Option<WindowId> {
        self.windows
            .values()
            .find(|record| record.x11() == Some(x11))
            .map(|record| record.id.clone())
    }
    fn request_x11_minimized(&mut self, x11: &X11Surface, minimized: bool) {
        if x11.is_override_redirect() {
            return;
        }
        let Some(id) = self.find_x11_window(x11) else {
            return;
        };
        self.set_window_minimized(&id, minimized);
        let actual = self.windows.get(&id.surface).is_some_and(Window::is_minimized);
        if x11.is_hidden() != actual {
            let result = x11.set_hidden(actual);
            self.xwm_result(result);
        }
    }
    fn request_x11_modal(&mut self, x11: &X11Surface, modal: bool) {
        if x11.is_override_redirect() {
            return;
        }
        let result = x11.set_modal(modal);
        self.xwm_result(result);
        if self.find_x11_window(x11).is_some() {
            self.dialog_focus_dirty = true;
            self.placement_update = true;
        }
    }
    fn request_x11_demands_attention(&mut self, x11: &X11Surface, demands: bool) {
        if x11.is_override_redirect() {
            return;
        }
        let target = self.find_x11_window(x11);
        if demands && target.as_ref() == self.focused_window() {
            let result = x11.set_demands_attention(false);
            self.xwm_result(result);
            return;
        }
        let result = x11.set_demands_attention(demands);
        self.xwm_result(result);
        if demands
            && let Some(id) = target
            && let Some(surface) = self
                .windows
                .get(&id.surface)
                .filter(|window| window.mapped)
                .map(|window| window.surface().clone())
        {
            self.ring_window(&surface);
        }
    }
    fn x11_activation_authorized(
        &self,
        target_id: &WindowId,
        target_x11: &X11Surface,
        currently_active: Option<&X11Surface>,
    ) -> bool {
        let Some(focused_id) = self.focused_window() else {
            return false;
        };
        let Some(focused_x11) = self.windows.get(&focused_id.surface).and_then(Window::x11) else {
            return false;
        };
        currently_active.is_some_and(|active| active == focused_x11)
            || (focused_x11.pid().is_some() && focused_x11.pid() == target_x11.pid())
            || super::scene::window_in_branch(&self.windows, target_id, &focused_id.surface)
            || super::scene::window_in_branch(&self.windows, focused_id, &target_id.surface)
    }
    fn request_x11_above(&mut self, x11: &X11Surface, above: bool) {
        if x11.is_override_redirect() {
            return;
        }
        let id = self
            .windows
            .values()
            .find(|record| record.x11() == Some(x11))
            .map(|record| record.id.clone());
        if let Some(id) = id {
            if self.windows[&id.surface].location.is_none() {
                self.windows.get_mut(&id.surface).unwrap().pending_always_on_top = above;
                if !above && x11.is_above() {
                    let result = x11.set_above(false);
                    self.xwm_result(result);
                }
            } else {
                self.windows.get_mut(&id.surface).unwrap().pending_always_on_top = false;
                let outcome = self.set_always_on_top(&id, Some(above));
                if !matches!(outcome, Ok(super::OperationOutcome::Applied)) {
                    self.sync_always_on_top_window(&id.surface, false);
                }
            }
        } else {
            let result = x11.set_above(above);
            self.xwm_result(result);
        }
    }
    fn clamp_x11_floating_position(
        &self,
        current_output: Option<&smithay::output::Output>,
        requested: Point<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> (Point<i32, Logical>, Option<smithay::output::Output>) {
        if self.outputs.is_empty() {
            return (requested, None);
        }
        let center_x = i128::from(requested.x) + i128::from(size.w) / 2;
        let center_y = i128::from(requested.y) + i128::from(size.h) / 2;
        let mut best: Option<(bool, i128, bool, &super::output::SceneOutput)> = None;
        for output in self.outputs.iter() {
            let area = output.work_area;
            let min_x = i128::from(area.loc.x);
            let max_x = min_x + i128::from(area.size.w);
            let min_y = i128::from(area.loc.y);
            let max_y = min_y + i128::from(area.size.h);
            let contains =
                center_x >= min_x && center_x < max_x && center_y >= min_y && center_y < max_y;
            let dx = if center_x < min_x {
                min_x - center_x
            } else if center_x >= max_x && max_x > min_x {
                center_x - (max_x - 1)
            } else {
                0
            };
            let dy = if center_y < min_y {
                min_y - center_y
            } else if center_y >= max_y && max_y > min_y {
                center_y - (max_y - 1)
            } else {
                0
            };
            let dist = dx * dx + dy * dy;
            let is_current = current_output.is_some_and(|current| *current == output.output);
            let replace = match best {
                None => true,
                Some((best_contains, best_dist, best_current, _)) => {
                    (contains, std::cmp::Reverse(dist), is_current)
                        > (best_contains, std::cmp::Reverse(best_dist), best_current)
                }
            };
            if replace {
                best = Some((contains, dist, is_current, output));
            }
        }
        let target = best.unwrap().3;
        let area = target.work_area;
        let clamp_axis = |minimum: i32, extent: i32, window: i32, wanted: i32| {
            let min = i64::from(minimum);
            let max =
                (min + (i64::from(extent) - i64::from(window)).max(0)).min(i64::from(i32::MAX));
            i64::from(wanted).clamp(min, max) as i32
        };
        let clamped = Point::from((
            clamp_axis(area.loc.x, area.size.w, size.w, requested.x),
            clamp_axis(area.loc.y, area.size.h, size.h, requested.y),
        ));
        (clamped, Some(target.output.clone()))
    }
    pub(super) fn commit_x11_override_redirect(&mut self, surface: &WlSurface) {
        let Some(entry) = self.x11_override_redirect.get_mut(&surface.id()) else {
            return;
        };
        let has_buffer = smithay::backend::renderer::utils::with_renderer_surface_state(
            surface,
            |states| states.buffer().is_some(),
        )
        .unwrap_or(false);
        if entry.mapped != has_buffer {
            entry.mapped = has_buffer;
            self.output_update = true;
        }
    }

    pub(super) fn remove_x11_override_redirect(
        &mut self,
        surface_id: &super::ObjectId,
    ) -> bool {
        if self.x11_override_redirect.remove(surface_id).is_some() {
            self.x11_override_redirect_order.retain(|id| id != surface_id);
            self.output_update = true;
            true
        } else {
            false
        }
    }

    pub(super) fn x11_override_redirect_origin(
        &self,
        surface_id: &super::ObjectId,
    ) -> Option<Point<f64, Logical>> {
        self.x11_override_redirect
            .get(surface_id)
            .filter(|entry| entry.mapped && entry.space == self.spaces.active())
            .map(|entry| entry.location.to_f64())
    }

    fn retire_x11_window(&mut self, window: &X11Surface) {
        let surface = self
            .windows
            .values()
            .find(|record| record.x11_window_id() == Some(window.window_id()))
            .map(|record| record.id.surface.clone());
        if let Some(surface) = surface {
            self.remove_window(&surface);
            self.output_update = true;
            self.refresh_pointer(smithay::backend::input::InputTime::now());
            return;
        }
        let or_surface = self
            .x11_override_redirect
            .values()
            .find(|entry| entry.window.window_id() == window.window_id())
            .map(|entry| entry.surface.id());
        if let Some(surface_id) = or_surface
            && self.remove_x11_override_redirect(&surface_id)
        {
            self.refresh_pointer(smithay::backend::input::InputTime::now());
        }
    }
}
impl XWaylandShellHandler for State {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        self.xwayland_shell
            .as_mut()
            .expect("live XWayland client owns the shell state")
    }
    fn surface_associated(&mut self, _: XwmId, surface: WlSurface, window: X11Surface) {
        if window.is_override_redirect() {
            let space = window
                .is_transient_for()
                .and_then(|xid| {
                    self.windows
                        .values()
                        .find(|record| record.x11_window_id() == Some(xid))
                        .map(|record| record.space)
                })
                .unwrap_or_else(|| self.spaces.active());
            let initial_loc = window.last_configure().loc;
            let surface_id = surface.id();
            self.remove_x11_override_redirect(&surface_id);
            self.x11_override_redirect.insert(
                surface_id.clone(),
                X11OverrideRedirect {
                    surface: surface.clone(),
                    window,
                    space,
                    location: initial_loc,
                    mapped: false,
                },
            );
            self.x11_override_redirect_order.push(surface_id);
            self.commit_x11_override_redirect(&surface);
            self.refresh_output_tree(&surface);
            self.refresh_pointer(smithay::backend::input::InputTime::now());
            self.output_update = true;
            return;
        }
        let initial_above = window.is_above();
        let id = WindowId {
            surface: surface.id(),
            role: WindowRole::X11(window.window_id()),
        };
        self.windows.insert(
            id.surface.clone(),
            Window {
                id,
                protocol: WindowProtocol::X11 {
                    surface: surface.clone(),
                    window: Box::new(window),
                },
                space: self.spaces.active(),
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
                pending_always_on_top: initial_above,
                pending_initial_configure: false,
                block_out_id: smithay::backend::renderer::element::Id::new(),
            },
        );
        // Either channel may arrive first. If this is the X11 notification after
        // the Wayland commit, the buffer is already effective.
        self.refresh_x11_icon(&surface.id());
        let mapping_changed = self.commit_window(&surface);
        self.refresh_window_content_geometry(&surface.id());
        self.refresh_window_decoration(&surface.id(), false);
        self.refresh_x11_parents();
        if mapping_changed {
            self.refresh_foreign_toplevel(&surface.id());
        }
        self.output_update = true;
    }
}
impl XwmHandler for State {
    fn xwm_state(&mut self, id: XwmId) -> &mut X11Wm {
        let wm = self.xwm.as_mut().expect("registered live XWM source");
        assert_eq!(wm.id(), id, "XWM events belong to the current instance");
        wm
    }
    fn keyboard_focus_ready(&mut self, _: XwmId, window: X11Surface) {
        let Some(pending) = self.x11_keys.as_ref() else {
            return;
        };
        if self.focused_window() != Some(&pending.window)
            || self.windows[&pending.window.surface].x11() != Some(&window)
        {
            return;
        }
        let pending = self.x11_keys.take().unwrap();
        let surface = self.windows[&pending.window.surface].surface().clone();
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(
            self,
            Some(surface),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
        for input in pending.events {
            self.apply_keyboard_input(input);
        }
    }
    fn new_window(&mut self, _: XwmId, window: X11Surface) {
        self.record_x11_window(&window);
    }
    fn new_override_redirect_window(&mut self, _: XwmId, window: X11Surface) {
        self.record_x11_window(&window);
    }
    fn map_window_request(&mut self, _: XwmId, window: X11Surface) {
        if window.is_hidden() {
            let result = window.set_hidden(false);
            self.xwm_result(result);
        }
        let mut geometry = window.last_configure();
        geometry.size = WindowSizeConstraints::x11(&window, self.xwayland_client_scale())
            .constrain_content(geometry.size);
        if self.xwm_result(window.configure(geometry)).is_some() {
            self.xwm_result(window.set_mapped(true));
        }
    }
    fn move_request(&mut self, _: XwmId, window: X11Surface, button: u32) {
        self.begin_x11_interaction(&window, button, None);
    }
    fn resize_request(
        &mut self,
        _: XwmId,
        window: X11Surface,
        button: u32,
        resize_edge: smithay::xwayland::xwm::ResizeEdge,
    ) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge as XdgResizeEdge;
        use smithay::xwayland::xwm::ResizeEdge as X11ResizeEdge;
        let edge = match resize_edge {
            X11ResizeEdge::Top => XdgResizeEdge::Top,
            X11ResizeEdge::Bottom => XdgResizeEdge::Bottom,
            X11ResizeEdge::Left => XdgResizeEdge::Left,
            X11ResizeEdge::TopLeft => XdgResizeEdge::TopLeft,
            X11ResizeEdge::BottomLeft => XdgResizeEdge::BottomLeft,
            X11ResizeEdge::Right => XdgResizeEdge::Right,
            X11ResizeEdge::TopRight => XdgResizeEdge::TopRight,
            X11ResizeEdge::BottomRight => XdgResizeEdge::BottomRight,
        };
        self.begin_x11_interaction(&window, button, Some(edge));
    }
    fn mapped_override_redirect_window(&mut self, _: XwmId, _: X11Surface) {}
    fn unmapped_window(&mut self, _: XwmId, window: X11Surface) {
        self.retire_x11_window(&window);
    }
    fn destroyed_window(&mut self, _: XwmId, window: X11Surface) {
        self.retire_x11_window(&window);
        self.x11_ids.remove(&window.window_id());
    }
    fn configure_request(
        &mut self,
        _: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        _: Option<Reorder>,
    ) {
        let mut geometry = window.last_configure();
        let record_info = self
            .windows
            .values()
            .find(|record| record.x11() == Some(&window))
            .map(|record| {
                let content_loc = record.content_geometry().map_or((0, 0).into(), |g| g.loc);
                let placed = record.location.map(|loc| {
                    loc + Point::from((0, record.titlebar_height)) - content_loc
                });
                let constrained_outer = record
                    .mode_constrained_area()
                    .map(|area| area.size)
                    .or_else(|| record.tiled_geometry().map(|tiled| tiled.size));
                let floating_eligible = record.mapped
                    && !record.is_minimized()
                    && record.location.is_some()
                    && record.accepts_floating_operation();
                let parent_offscreen = record
                    .parent
                    .as_ref()
                    .and_then(|parent_id| self.windows.get(&parent_id.surface))
                    .and_then(|parent| {
                        let parent_loc = parent.location?;
                        let parent_size = parent.geometry()?.size;
                        let parent_rect = Rectangle::new(parent_loc, parent_size);
                        let parent_output = parent.output.as_ref()?;
                        let work_area = self.outputs.get(&parent_output.downgrade())?.work_area;
                        Some(parent_rect.intersection(work_area).is_none())
                    })
                    .unwrap_or(false);
                (
                    record.id.clone(),
                    record.location,
                    record.output.clone(),
                    placed,
                    content_loc,
                    record.titlebar_height,
                    constrained_outer,
                    floating_eligible,
                    parent_offscreen,
                )
            });
        let id = record_info.as_ref().map(|info| info.0.clone());
        let titlebar_height = record_info.as_ref().map_or(0, |info| info.5);
        let constrained_outer = record_info.as_ref().and_then(|info| info.6);
        if let Some(outer_size) = constrained_outer {
            geometry.size = Window::content_size_for_outer(outer_size, titlebar_height);
        } else {
            if let Some(width) = width {
                geometry.size.w = width as i32;
            }
            if let Some(height) = height {
                geometry.size.h = height as i32;
            }
        }
        geometry.size = WindowSizeConstraints::x11(&window, self.xwayland_client_scale())
            .constrain_content(geometry.size);

        let can_move = !self.session_lock.active()
            && record_info
                .as_ref()
                .is_some_and(|info| info.7 && !self.window_geometry_busy(&info.0));
        match record_info {
            Some((
                ref record_id,
                previous_location,
                previous_output,
                Some(placed),
                content_loc,
                titlebar_height,
                _,
                _,
                parent_offscreen,
            )) if can_move && (x.is_some() || y.is_some()) => {
                let mut requested_content = placed;
                if let Some(x) = x {
                    requested_content.x = x;
                }
                if let Some(y) = y {
                    requested_content.y = y;
                }
                let requested_outer =
                    requested_content + content_loc - Point::from((0, titlebar_height));
                let outer_size = Size::from((
                    geometry.size.w.max(1),
                    (geometry.size.h + titlebar_height).max(1),
                ));
                let (clamped_outer, target_output) = if parent_offscreen {
                    (requested_outer, previous_output.clone())
                } else {
                    self.clamp_x11_floating_position(
                        previous_output.as_ref(),
                        requested_outer,
                        outer_size,
                    )
                };
                let location_changed = previous_location != Some(clamped_outer);
                let output_changed =
                    target_output.is_some() && previous_output.as_ref() != target_output.as_ref();
                if location_changed || output_changed {
                    let surface = {
                        let win = self.windows.get_mut(&record_id.surface).unwrap();
                        win.place_mode(clamped_outer);
                        win.floating.location = Some(clamped_outer);
                        win.floating.position_recovered = false;
                        win.floating.snap = None;
                        win.settle_motion();
                        if let Some(output) = target_output {
                            win.output = Some(output);
                        }
                        win.surface().clone()
                    };
                    self.refresh_root_popups(&record_id.surface);
                    self.refresh_window_suspension(&self.windows[&record_id.surface]);
                    self.refresh_output_tree(&surface);
                    self.refresh_input_popup();
                    self.refresh_pointer(smithay::backend::input::InputTime::now());
                    self.output_update = true;
                }
                geometry.loc = clamped_outer + Point::from((0, titlebar_height)) - content_loc;
            }
            Some((_, _, _, Some(placed), _, _, _, _, _)) => {
                geometry.loc = placed;
            }
            _ => {
                if (x.is_some() || y.is_some())
                    && let Some(identity) = window.user_data().get::<X11Identity>()
                {
                    identity.client_positioned.set(true);
                }
                if let Some(x) = x {
                    geometry.loc.x = x;
                }
                if let Some(y) = y {
                    geometry.loc.y = y;
                }
            }
        }
        self.xwm_result(window.configure(geometry));
        if let Some(id) = id {
            self.observe_window(&id, super::WindowChange::Geometry);
        }
    }
    fn configure_notify(
        &mut self,
        _: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        above: Option<u32>,
    ) {
        if !window.is_override_redirect() {
            return;
        }
        let Some(surface_id) = self
            .x11_override_redirect
            .iter()
            .find(|(_, entry)| entry.window == window)
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        let surface = {
            let entry = self.x11_override_redirect.get_mut(&surface_id).unwrap();
            entry.location = geometry.loc;
            entry.surface.clone()
        };
        self.x11_override_redirect_order.retain(|id| id != &surface_id);
        match above {
            None => self.x11_override_redirect_order.insert(0, surface_id),
            Some(sibling_xid) => {
                if let Some(pos) = self.x11_override_redirect_order.iter().position(|id| {
                    self.x11_override_redirect.get(id).is_some_and(|entry| {
                        entry.window.window_id() == sibling_xid
                            || entry.window.mapped_window_id() == Some(sibling_xid)
                    })
                }) {
                    self.x11_override_redirect_order.insert(pos + 1, surface_id);
                } else {
                    self.x11_override_redirect_order.push(surface_id);
                }
            }
        }
        self.refresh_output_tree(&surface);
        self.refresh_pointer(smithay::backend::input::InputTime::now());
        self.output_update = true;
    }
    fn property_notify(&mut self, _: XwmId, window: X11Surface, property: WmWindowProperty) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class)
            && let Some(surface) = self
                .windows
                .values()
                .find(|record| record.x11() == Some(&window))
                .map(|record| record.id.surface.clone())
        {
            if let Some(record) = self.windows.get_mut(&surface) {
                record.metadata_generation = record.metadata_generation.wrapping_add(1);
            }
            self.refresh_foreign_toplevel(&surface);
        }
        if matches!(
            property,
            WmWindowProperty::Hints | WmWindowProperty::NormalHints | WmWindowProperty::Protocols
        ) {
            self.placement_update = true;
        }
        if matches!(
            property,
            WmWindowProperty::Hints | WmWindowProperty::Protocols
        ) && window.input_model() == smithay::xwayland::xwm::WmInputModel::None
            && self
                .focused_window()
                .is_some_and(|id| self.windows[&id.surface].x11() == Some(&window))
        {
            self.cancel_keyboard();
        }
        if matches!(
            property,
            WmWindowProperty::MotifHints
                | WmWindowProperty::WindowType
                | WmWindowProperty::Class
                | WmWindowProperty::Title
        ) && let Some(surface) = self
            .windows
            .values()
            .find(|record| record.x11() == Some(&window))
            .map(|record| record.id.surface.clone())
        {
            self.refresh_window_decoration(&surface, false);
            if matches!(property, WmWindowProperty::Class | WmWindowProperty::Title) {
                self.placement_update |= self.windows.get(&surface).is_some_and(Window::is_mapped);
            }
        }
        if property == WmWindowProperty::TransientFor {
            self.update_x11_parent_intent(&window);
            self.refresh_x11_parents();
        }
        if property == WmWindowProperty::Icon
            && let Some(surface) = self
                .windows
                .values()
                .find(|record| record.x11() == Some(&window))
                .map(|record| record.id.surface.clone())
        {
            self.refresh_x11_icon(&surface);
        }
        self.output_update = true;
    }
    fn maximize_request(&mut self, _: XwmId, window: X11Surface) {
        let allowed = self
            .windows
            .values()
            .find(|record| record.x11() == Some(&window))
            .is_none_or(|record| self.client_maximize_allowed(record));
        if !allowed {
            log::info!(
                target: "afar::window",
                "Ignoring client X11 maximize request in tiled layout x11={}",
                window.window_id()
            );
            self.xwm_result(window.set_maximized(false));
            return;
        }
        self.request_x11_mode(&window, Some(true), None);
    }
    fn unmaximize_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_mode(&window, Some(false), None);
    }
    fn fullscreen_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_mode(&window, None, Some(true));
    }
    fn unfullscreen_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_mode(&window, None, Some(false));
    }
    fn modal_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_modal(&window, true);
    }
    fn unmodal_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_modal(&window, false);
    }
    fn minimize_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_minimized(&window, true);
    }
    fn unminimize_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_minimized(&window, false);
    }
    fn above_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_above(&window, true);
    }
    fn unabove_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_above(&window, false);
    }
    fn demands_attention_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_demands_attention(&window, true);
    }
    fn undemands_attention_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_demands_attention(&window, false);
    }
    fn active_window_request(
        &mut self,
        _: XwmId,
        window: X11Surface,
        _: u32,
        currently_active_window: Option<X11Surface>,
    ) {
        if window.is_override_redirect() {
            return;
        }
        let Some(id) = self.find_x11_window(&window) else {
            return;
        };
        if !self.windows[&id.surface].mapped {
            return;
        }
        if self.focused_window() == Some(&id) {
            if window.demands_attention() {
                let result = window.set_demands_attention(false);
                self.xwm_result(result);
            }
            return;
        }
        if self.x11_activation_authorized(&id, &window, currently_active_window.as_ref()) {
            self.queue_x11_activation(id);
        } else {
            self.request_x11_demands_attention(&window, true);
        }
    }
    fn allow_selection_access(&mut self, xwm: XwmId, _: SelectionTarget) -> bool {
        !self.session_lock.active()
            && self.input_activity == InputActivity::Enabled
            && self.xwm.as_ref().is_some_and(|current| current.id() == xwm)
            && self
                .focused_window()
                .is_some_and(|id| self.windows[&id.surface].x11().is_some())
    }
    fn send_selection(
        &mut self,
        xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if !self.allow_selection_access(xwm, selection) {
            return;
        }
        self.send_selection_to_x11(selection, mime_type, fd);
    }
    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        if self.session_lock.active()
            || self.input_activity != InputActivity::Enabled
            || !self.xwm.as_ref().is_some_and(|current| current.id() == xwm)
        {
            return;
        }
        self.set_x11_selection(xwm, selection, mime_types);
    }
    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        if !self.xwm.as_ref().is_some_and(|current| current.id() == xwm) {
            return;
        }
        self.clear_x11_selection(Some(xwm), selection);
    }
    fn disconnected(&mut self, _: XwmId) {
        if self.xwm_error.is_none() {
            self.xwm_error = Some("XWM connection closed".into());
        }
    }
}
