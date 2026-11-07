use smithay::{
    backend::input::{ButtonState, InputTime},
    input::{Seat, pointer::*},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::wl_seat::WlSeat,
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
    wayland::{
        compositor::{get_parent, with_states},
        shell::xdg::{Configure, SurfaceCachedState, ToplevelSurface},
    },
};

use super::{CursorImage, InputActivity, Resource, State, WindowId, WlSurface};

pub(super) struct Interaction {
    window: WindowId,
    start: Point<f64, Logical>,
    initial: Rectangle<i32, Logical>,
    edges: Option<Edges>,
}

impl super::Window {
    /// A pointer or owner resize still owns its geometry until its final
    /// configure receives an acknowledged surface commit.
    pub fn is_resizing(&self) -> bool {
        self.resize.is_some() || self.owner_resize.is_some()
    }
}

#[derive(Debug)]
pub(super) struct Resize {
    anchor: Rectangle<i32, Logical>,
    edges: Edges,
    first: Serial,
    in_flight: Option<Serial>,
    final_configure: Option<Serial>,
}

#[derive(Debug, Clone, Copy)]
struct Edges(xdg_toplevel::ResizeEdge);

impl Edges {
    fn left(self) -> bool {
        self.0 as u32 & 4 != 0
    }
    fn top(self) -> bool {
        self.0 as u32 & 1 != 0
    }
    fn horizontal(self) -> bool {
        self.0 as u32 & 12 != 0
    }
    fn vertical(self) -> bool {
        self.0 as u32 & 3 != 0
    }
    fn cursor(self) -> CursorIcon {
        use xdg_toplevel::ResizeEdge::*;
        match self.0 {
            Top | Bottom => CursorIcon::NsResize,
            Left | Right => CursorIcon::EwResize,
            TopLeft | BottomRight => CursorIcon::NwseResize,
            TopRight | BottomLeft => CursorIcon::NeswResize,
            _ => unreachable!("resize requires a nonempty protocol edge"),
        }
    }
}

impl State {
    pub(super) fn begin_interaction(
        &mut self,
        native: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) {
        if self.interaction.is_some()
            || self.data_device.drag.is_some()
            || self.popup_grab.is_some()
            || !self.pointer_present
            || self.pointer_activity != InputActivity::Enabled
            || edge == Some(xdg_toplevel::ResizeEdge::None)
        {
            return;
        }
        let pointer = self.pointer.clone();
        if Seat::<Self>::from_resource(&seat)
            .and_then(|seat| seat.get_pointer())
            .as_ref()
            != Some(&pointer)
            || !pointer.has_grab(serial)
        {
            return;
        }
        let start = pointer.grab_start_data().unwrap();
        if !pointer.is_button_pressed(start.button) {
            return;
        }
        let Some((surface, _)) = start.focus.as_ref() else {
            return;
        };
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if root != *native.wl_surface() {
            return;
        }
        let Some(window) = self.windows.get(&root.id()).filter(|window| {
            window.native() == Some(&native)
                && window.mapped
                && window.location.is_some()
                && window.accepts_floating_operation()
        }) else {
            return;
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        let id = window.id.clone();
        let edges = edge.map(Edges);
        // A new operation supersedes anchoring from an earlier unfinished commit.
        let window = self.windows.get_mut(&id.surface).unwrap();
        window.owner_resize = None;
        window.resize = edges.map(|edges| {
            let size = constrain_size(&native, initial.size);
            native.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
                state.size = Some(size);
            });
            let first = native.send_configure();
            Resize {
                anchor: initial,
                edges,
                first,
                in_flight: Some(first),
                final_configure: None,
            }
        });
        self.interaction = Some(Interaction {
            window: id,
            start: pointer.current_location(),
            initial,
            edges,
        });
        pointer.set_grab(self, WindowGrab { start }, serial, Focus::Clear);
        pointer.frame(self);
        self.set_cursor_image(CursorImage::Named(
            edges.map_or(CursorIcon::Grabbing, Edges::cursor),
        ));
    }

    pub(super) fn interaction_valid(&self) -> bool {
        self.interaction.as_ref().is_none_or(|interaction| {
            self.windows
                .get(&interaction.window.surface)
                .is_some_and(|window| {
                    window.id == interaction.window && window.mapped && window.location.is_some()
                })
        })
    }

    pub(super) fn interaction_motion(&mut self, location: Point<f64, Logical>) {
        let Some(interaction) = &self.interaction else {
            return;
        };
        let delta = location - interaction.start;
        let window = self.windows.get_mut(&interaction.window.surface).unwrap();
        let native = window.native().unwrap().clone();
        if let Some(edges) = interaction.edges {
            let mut size = interaction.initial.size;
            if edges.horizontal() {
                size.w = (f64::from(size.w) + if edges.left() { -delta.x } else { delta.x }).round()
                    as i32;
            }
            if edges.vertical() {
                size.h = (f64::from(size.h) + if edges.top() { -delta.y } else { delta.y }).round()
                    as i32;
            }
            let size = constrain_size(&native, size);
            native.with_pending_state(|state| state.size = Some(size));
            let resize = window.resize.as_mut().unwrap();
            if resize.in_flight.is_none() {
                resize.in_flight = native.send_pending_configure();
            }
        } else {
            window.location = Some((interaction.initial.loc.to_f64() + delta).to_i32_round());
            let surface = window.surface().clone();
            let owner = window.id.clone();
            self.refresh_window_popups(&owner);
            self.refresh_input_popup();
            self.refresh_output_tree(&surface);
            self.output_update = true;
        }
    }

    // Called by the grab while the pointer is locked. Do not query the pointer.
    fn finish_interaction(&mut self) {
        let Some(interaction) = self.interaction.take() else {
            return;
        };
        self.placement_update = true;
        if let Some(window) = self.windows.get_mut(&interaction.window.surface)
            && window.id == interaction.window
            && let Some(native) = window.native().cloned()
            && let Some(resize) = &mut window.resize
        {
            if window.mapped && native.wl_surface().is_alive() && native.xdg_toplevel().is_alive() {
                let size = native
                    .with_pending_state(|state| state.size)
                    .map(|size| constrain_size(&native, size));
                native.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Resizing);
                    state.size = size;
                });
                resize.final_configure = Some(native.send_configure());
            } else {
                window.resize = None;
            }
        }
        self.set_cursor_image(CursorImage::Named(CursorIcon::Default));
    }

    pub(super) fn commit_resize(&mut self, surface: &WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let surface = &root;
        let Some(window) = self.windows.get(&surface.id()) else {
            return;
        };
        let Some(resize) = &window.resize else {
            return;
        };
        let serial = window
            .native()
            .unwrap()
            .with_cached_state(|state| state.last_acked.as_ref().map(|c| c.serial));
        let Some(serial) = serial.filter(|serial| *serial >= resize.first) else {
            return;
        };
        let size = window
            .geometry()
            .expect("acknowledged resize window is mapped")
            .size;
        let mut location = window.location.expect("resize window is placed");
        // Widen before subtraction: valid i32 coordinates and dimensions may span i32::MAX.
        let coordinate = |position: i32, initial: i32, actual: i32| {
            (i64::from(position) + i64::from(initial) - i64::from(actual))
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
        };
        if resize.edges.left() {
            location.x = coordinate(resize.anchor.loc.x, resize.anchor.size.w, size.w);
        }
        if resize.edges.top() {
            location.y = coordinate(resize.anchor.loc.y, resize.anchor.size.h, size.h);
        }
        let finished = resize.final_configure.is_some_and(|last| serial >= last);
        let window = self.windows.get_mut(&surface.id()).unwrap();
        window.location = Some(location);
        if finished {
            window.resize = None;
            self.placement_update = true;
        }
    }

    pub(super) fn supersede_interaction(&mut self, id: &WindowId) {
        if self
            .interaction
            .as_ref()
            .is_some_and(|interaction| interaction.window == *id)
        {
            self.pointer.clone().release_buttons(
                self,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
            );
        }
        let window = self.windows.get_mut(&id.surface).unwrap();
        let pointer_resize = window.resize.take().is_some();
        let owner_resize = window.owner_resize.take().is_some();
        if pointer_resize || owner_resize {
            self.placement_update = true;
        }
    }

    pub(super) fn ack_resize(&mut self, surface: &WlSurface, configure: Configure) {
        let Configure::Toplevel(configure) = configure else {
            return;
        };
        if let Some(window) = self.windows.get_mut(&surface.id())
            && let Some(native) = window.native().cloned()
            && let Some(resize) = &mut window.resize
            && resize
                .in_flight
                .is_some_and(|serial| configure.serial >= serial)
        {
            resize.in_flight = None;
            if resize.final_configure.is_none() {
                let size = native
                    .with_pending_state(|state| state.size)
                    .map(|size| constrain_size(&native, size));
                native.with_pending_state(|state| state.size = size);
                resize.in_flight = native.send_pending_configure();
            }
        }
    }
}

pub(super) fn constrain_size(
    native: &ToplevelSurface,
    size: Size<i32, Logical>,
) -> Size<i32, Logical> {
    with_states(native.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        let dimension = |size: i32, min: i32, max: i32| {
            size.clamp(min.max(1), if max == 0 { i32::MAX } else { max })
        };
        (
            dimension(size.w, current.min_size.w, current.max_size.w),
            dimension(size.h, current.min_size.h, current.max_size.h),
        )
            .into()
    })
}

struct WindowGrab {
    start: GrabStartData<State>,
}

impl PointerGrab<State> for WindowGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        data.interaction_motion(event.location);
        handle.motion(data, None, event);
    }
    fn relative_motion(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        _: &RelativeMotionEvent,
    ) {
    }
    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        if event.button == self.start.button && event.state == ButtonState::Released {
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }
    fn axis(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: AxisFrame) {}
    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
    }
    fn start_data(&self) -> &GrabStartData<State> {
        &self.start
    }
    fn unset(&mut self, data: &mut State) {
        data.finish_interaction();
    }
    fn gesture_swipe_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeBeginEvent,
    ) {
    }
    fn gesture_swipe_update(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeUpdateEvent,
    ) {
    }
    fn gesture_swipe_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureSwipeEndEvent,
    ) {
    }
    fn gesture_pinch_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchBeginEvent,
    ) {
    }
    fn gesture_pinch_update(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchUpdateEvent,
    ) {
    }
    fn gesture_pinch_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GesturePinchEndEvent,
    ) {
    }
    fn gesture_hold_begin(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureHoldBeginEvent,
    ) {
    }
    fn gesture_hold_end(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: &GestureHoldEndEvent,
    ) {
    }
}
