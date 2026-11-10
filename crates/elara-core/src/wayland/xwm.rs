use std::{
    cell::RefCell,
    io,
    os::unix::net::UnixStream,
    sync::{Arc, Weak},
    time::Duration,
};

use super::{
    State, Window, WindowId, WlSurface,
    window::{WindowProtocol, WindowRole},
};
use smithay::{
    reexports::{
        calloop::{EventLoop, channel},
        wayland_server::{Client, DisplayHandle, Resource},
    },
    utils::{Logical, Rectangle, Size},
    wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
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
            .name("elara-xwm-start".into())
            .spawn(move || {
                let result = X11Wm::prepare_wm(
                    connection,
                    client,
                    "Elara",
                    Some(&[
                        "_NET_SUPPORTING_WM_CHECK",
                        "_NET_WM_NAME",
                        "_NET_CLIENT_LIST",
                        "_NET_CLIENT_LIST_STACKING",
                        "_NET_ACTIVE_WINDOW",
                        "_NET_WM_STATE",
                        "_NET_WM_STATE_FOCUSED",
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

#[derive(Clone, Copy)]
struct SizeAxis {
    first: i64,
    last: i64,
    step: i64,
}
impl SizeAxis {
    fn new(minimum: i32, maximum: i32, base: i32, increment: i32) -> Self {
        let minimum = i64::from(minimum.clamp(1, u16::MAX.into()));
        let maximum = i64::from(maximum.clamp(minimum as i32, u16::MAX.into()));
        let base = i64::from(base.clamp(0, u16::MAX.into()));
        let step = i64::from(increment.clamp(1, u16::MAX.into()));
        let first = base + ((minimum - base).max(0) + step - 1) / step * step;
        let last = base + (maximum - base).div_euclid(step) * step;
        if first > last {
            // Contradictory increments cannot override the client's size bounds.
            Self {
                first: minimum,
                last: maximum,
                step: 1,
            }
        } else {
            Self { first, last, step }
        }
    }
    fn nearest(self, requested: i64, lower: i64, upper: i64) -> Option<i64> {
        let lower = self.first.max(lower);
        let upper = self.last.min(upper);
        if lower > upper {
            return None;
        }
        let first = self.first + (lower - self.first + self.step - 1) / self.step * self.step;
        let last = self.first + (upper - self.first).div_euclid(self.step) * self.step;
        if first > last {
            return None;
        }
        Some(
            (self.first + (requested - self.first).div_euclid(self.step) * self.step)
                .clamp(first, last),
        )
    }
    fn count(self) -> i64 {
        (self.last - self.first) / self.step + 1
    }
}

pub(super) fn constrain_size(
    window: &X11Surface,
    requested: Size<i32, Logical>,
) -> Size<i32, Logical> {
    let hints = window.size_hints().unwrap_or_default();
    let base = hints.base_size.or(hints.min_size).unwrap_or((0, 0));
    let minimum = hints.min_size.or(hints.base_size).unwrap_or((1, 1));
    let maximum = hints.max_size.unwrap_or((u16::MAX.into(), u16::MAX.into()));
    let increment = hints.size_increment.unwrap_or((1, 1));
    let width = SizeAxis::new(minimum.0, maximum.0, base.0, increment.0);
    let height = SizeAxis::new(minimum.1, maximum.1, base.1, increment.1);
    let requested = (i64::from(requested.w), i64::from(requested.h));
    let unconstrained = (
        width.nearest(requested.0, width.first, width.last).unwrap(),
        height
            .nearest(requested.1, height.first, height.last)
            .unwrap(),
    );
    if let Some((min, max)) = hints.aspect
        && min.numerator > 0
        && min.denominator > 0
        && max.numerator > 0
        && max.denominator > 0
        && i64::from(min.numerator) * i64::from(max.denominator)
            <= i64::from(max.numerator) * i64::from(min.denominator)
    {
        // ICCCM subtracts an explicitly supplied base for the aspect check;
        // the minimum-size fallback applies only to resize increments.
        let base = hints.base_size.unwrap_or((0, 0));
        let base = (
            i64::from(base.0.clamp(0, u16::MAX.into())),
            i64::from(base.1.clamp(0, u16::MAX.into())),
        );
        let (
            axis,
            other,
            target,
            base_axis,
            base_other,
            low_num,
            low_den,
            high_num,
            high_den,
            swapped,
        ) = if width.count() <= height.count() {
            (
                width,
                height,
                requested.0,
                base.0,
                base.1,
                i64::from(max.denominator),
                i64::from(max.numerator),
                i64::from(min.denominator),
                i64::from(min.numerator),
                false,
            )
        } else {
            (
                height,
                width,
                requested.1,
                base.1,
                base.0,
                i64::from(min.numerator),
                i64::from(min.denominator),
                i64::from(max.numerator),
                i64::from(max.denominator),
                true,
            )
        };
        let center = ((target - axis.first).div_euclid(axis.step)).clamp(0, axis.count() - 1);
        // Search the smaller legal grid, nearest the requested axis first.
        // X11 CARD16 dimensions bound even incompatible or narrow aspect hints.
        for distance in 0..axis.count() {
            for index in [center + distance, center - distance] {
                if index < 0 || index >= axis.count() {
                    continue;
                }
                let value = axis.first + index * axis.step;
                let content = value - base_axis;
                if content <= 0 {
                    continue;
                }
                let lower = base_other + ((content * low_num + low_den - 1) / low_den).max(1);
                let upper = base_other + content * high_num / high_den;
                if let Some(other) = other.nearest(
                    if swapped { requested.0 } else { requested.1 },
                    lower,
                    upper,
                ) {
                    return if swapped {
                        (other as i32, value as i32).into()
                    } else {
                        (value as i32, other as i32).into()
                    };
                }
            }
        }
    }
    (unconstrained.0 as i32, unconstrained.1 as i32).into()
}

// Protocol-resource identity and parent intent precede a mapped desktop
// window. Weak generation tokens cannot bind a transient to a recycled XID.
struct X11Identity {
    generation: Arc<()>,
    parent: RefCell<Option<Weak<()>>>,
}

impl State {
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
            .stacking
            .iter()
            .filter_map(|id| self.windows[&id.surface].x11().cloned())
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
            geometry.loc = window.location.unwrap() - window.geometry().unwrap().loc;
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
                self.windows.get_mut(&id.surface).unwrap().parent = parent;
                self.raise_window_branch(&id.surface);
                self.refresh_minimized_branch(&id.surface);
                self.refresh_managed_toplevel(&id.surface);
            }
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
                mapped: false,
                mapping_order: 0,
                parent: None,
                location: None,
                resize: None,
                owner_resize: None,
                mode: Default::default(),
                foreign: None,
                management: None,
                visibility: Default::default(),
            },
        );
        // Either channel may arrive first. If this is the X11 notification after
        // the Wayland commit, the buffer is already effective.
        let mapping_changed = self.commit_window(&surface);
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
        for (key, state, time) in pending.events {
            self.apply_keyboard_key(key, state, time);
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
        geometry.size = constrain_size(&window, geometry.size);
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
        let placed = self.windows.values().any(|record| {
            record.x11_window_id() == Some(window.window_id()) && record.location.is_some()
        });
        if !placed {
            if let Some(x) = x {
                geometry.loc.x = x;
            }
            if let Some(y) = y {
                geometry.loc.y = y;
            }
        }
        if let Some(width) = width {
            geometry.size.w = width as i32;
        }
        if let Some(height) = height {
            geometry.size.h = height as i32;
        }
        geometry.size = constrain_size(&window, geometry.size);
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
            WmWindowProperty::Hints | WmWindowProperty::Protocols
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
        if property == WmWindowProperty::TransientFor {
            self.update_x11_parent_intent(&window);
            self.refresh_x11_parents();
        }
        self.output_update = true;
    }
    fn disconnected(&mut self, _: XwmId) {
        if self.xwm_error.is_none() {
            self.xwm_error = Some("XWM connection closed".into());
        }
    }
}
