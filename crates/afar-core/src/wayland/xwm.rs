use std::{
    cell::RefCell,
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
    utils::{Logical, Rectangle},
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
                        "_NET_CLIENT_LIST",
                        "_NET_CLIENT_LIST_STACKING",
                        "_NET_ACTIVE_WINDOW",
                        "_NET_WM_STATE",
                        "_NET_WM_STATE_FOCUSED",
                        "_NET_WM_STATE_MAXIMIZED_VERT",
                        "_NET_WM_STATE_MAXIMIZED_HORZ",
                        "_NET_WM_STATE_FULLSCREEN",
                        "_NET_WM_STATE_ABOVE",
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
struct X11Identity {
    generation: Arc<()>,
    parent: RefCell<Option<Weak<()>>>,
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
        let windows: Vec<_> = self
            .scene_windows(None)
            .rev()
            .filter_map(|window| window.x11().cloned())
            .collect();
        if let Some(xwm) = self.xwm.as_mut() {
            let result = xwm.update_stacking_order_downwards(windows.iter());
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
                self.windows.get_mut(&id.surface).unwrap().parent = parent;
                self.inherit_parent_pin(&id);
                self.raise_window_branch(&id.surface);
                self.refresh_minimized_branch(&id.surface);
                self.refresh_managed_toplevel(&id.surface);
            }
        }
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
            },
        );
        // Either channel may arrive first. If this is the X11 notification after
        // the Wayland commit, the buffer is already effective.
        let mapping_changed = self.commit_window(&surface);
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
        let mut geometry = window.last_configure();
        geometry.size = WindowSizeConstraints::x11(&window).constrain_content(geometry.size);
        if self.xwm_result(window.configure(geometry)).is_some() {
            self.xwm_result(window.set_mapped(true));
        }
    }
    fn move_request(&mut self, _: XwmId, _: X11Surface, _: u32) {}
    fn resize_request(
        &mut self,
        _: XwmId,
        _: X11Surface,
        _: u32,
        _: smithay::xwayland::xwm::ResizeEdge,
    ) {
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
        let record = self
            .windows
            .values()
            .find(|record| record.x11() == Some(&window));
        let placed = record.and_then(|record| {
            let loc = record.location?;
            let content_loc = record.content_geometry().map_or((0, 0).into(), |g| g.loc);
            Some(loc + smithay::utils::Point::from((0, record.titlebar_height)) - content_loc)
        });
        let titlebar_height = record.map_or(0, |record| record.titlebar_height);
        let constrained_outer = record.and_then(|record| {
            record
                .mode_constrained_area()
                .map(|area| area.size)
                .or_else(|| record.tiled_geometry().map(|tiled| tiled.size))
        });
        if let Some(loc) = placed {
            geometry.loc = loc;
        } else {
            if let Some(x) = x {
                geometry.loc.x = x;
            }
            if let Some(y) = y {
                geometry.loc.y = y;
            }
        }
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
        geometry.size = WindowSizeConstraints::x11(&window).constrain_content(geometry.size);
        self.xwm_result(window.configure(geometry));
        if let Some(id) = self
            .windows
            .values()
            .find(|record| record.x11() == Some(&window))
            .map(|record| record.id.clone())
        {
            self.observe_window(&id, super::WindowChange::Geometry);
        }
    }
    fn configure_notify(
        &mut self,
        _: XwmId,
        _: X11Surface,
        _: Rectangle<i32, Logical>,
        _: Option<u32>,
    ) {
    }
    fn property_notify(&mut self, _: XwmId, window: X11Surface, property: WmWindowProperty) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class)
            && let Some(surface) = self
                .windows
                .values()
                .find(|record| record.x11() == Some(&window))
                .map(|record| record.id.surface.clone())
        {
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
        self.output_update = true;
    }
    fn maximize_request(&mut self, _: XwmId, window: X11Surface) {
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
    fn above_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_above(&window, true);
    }
    fn unabove_request(&mut self, _: XwmId, window: X11Surface) {
        self.request_x11_above(&window, false);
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
