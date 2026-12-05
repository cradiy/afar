use smithay::{
    backend::input::{ButtonState, InputTime, TouchSlot},
    input::{Seat, pointer::*},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::wl_seat::WlSeat,
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
    wayland::{
        compositor::get_parent,
        shell::xdg::{Configure, ToplevelSurface},
    },
};

use super::{
    CursorImage, InputActivity, Resource, State, WindowId, WindowSizeConstraints, WlSurface,
};

mod keyboard;
mod layout_resize;
mod move_preview;
pub use keyboard::KeyboardWindowOperation;
pub use layout_resize::WindowLayoutResize;
pub(super) use move_preview::MovePreview;

#[derive(Clone, Copy)]
enum Input {
    Keyboard,
    Pointer,
    Touch(TouchSlot),
    Dnd(u64),
}

/// A sample of an authenticated pointer move. Live samples and the single-use
/// release proposal share the same mapping lifetime and physical press origin.
/// Keyboard operations, data drags and resize do not produce these samples.
#[derive(Debug)]
pub struct WindowMove {
    pub window: WindowId,
    pub serial: Serial,
    /// Desktop logical position of the initiating physical button press.
    pub start: Point<f64, Logical>,
    /// Latest desktop logical pointer position, or its position at release.
    pub location: Point<f64, Logical>,
    mapping: u64,
}

impl WindowMove {
    pub fn mapping(&self) -> super::WindowMapping {
        super::WindowMapping {
            id: self.window.clone(),
            sequence: self.mapping,
        }
    }
}

#[derive(Clone, Copy)]
enum UnsnapMove {
    Armed(super::layout::FloatingSnap),
    Restoring {
        original: super::layout::FloatingSnap,
        fraction_x: f64,
        grab_y: f64,
    },
}

pub(super) struct Interaction {
    input: Input,
    serial: Serial,
    pub(super) window: WindowId,
    start: Point<f64, Logical>,
    initial: Rectangle<i32, Logical>,
    edges: Option<Edges>,
    restore: Option<super::window_mode::NormalRestore>,
    unsnap: Option<UnsnapMove>,
    layout_resize: Option<WindowLayoutResize>,
    last_motion: Option<Point<f64, Logical>>,
}

impl super::Window {
    /// An interactive or owner resize still owns its geometry until its final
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
    fn cursor(self) -> &'static CursorImage {
        use xdg_toplevel::ResizeEdge::*;
        match self.0 {
            Top | Bottom => &CursorImage::Named(CursorIcon::NsResize),
            Left | Right => &CursorImage::Named(CursorIcon::EwResize),
            TopLeft | BottomRight => &CursorImage::Named(CursorIcon::NwseResize),
            TopRight | BottomLeft => &CursorImage::Named(CursorIcon::NeswResize),
            _ => unreachable!("resize requires a nonempty protocol edge"),
        }
    }
}

impl super::WaylandServer {
    /// Whether a keyboard, pointer or touch operation currently owns geometry.
    /// Owner policies should defer ordinary placement and mode changes until it ends.
    pub fn window_interacting(&self) -> bool {
        self.state.interaction.is_some()
    }

    pub fn window_pointer_move(&self) -> Option<WindowMove> {
        let interaction = self.state.interaction.as_ref()?;
        if !matches!(interaction.input, Input::Pointer) || interaction.edges.is_some() {
            return None;
        }
        let window = self.state.window(&interaction.window)?;
        let start = self.state.pointer.grab_start_data()?;
        window.mapped.then(|| WindowMove {
            window: window.id.clone(),
            serial: interaction.serial,
            mapping: window.mapping_order,
            start: start.location,
            location: interaction.last_motion.unwrap_or(start.location),
        })
    }

    /// Take the latest completed pointer move before applying the owner's next
    /// placement decision. Only the original mapped lifetime can receive it.
    pub fn take_window_move_drop(&mut self) -> Option<WindowMove> {
        self.state.move_drop.take().filter(|drop| {
            self.state.window(&drop.window).is_some_and(|window| {
                window.mapped && !window.is_minimized() && window.mapping_order == drop.mapping
            })
        })
    }

    /// Consume an owner-handled physical press and begin moving or resizing its
    /// hit native window. The initiating press and release stay out of clients.
    /// Existing grabs, pointer constraints, exclusive shell focus and ineligible
    /// targets reject the operation without consuming the press.
    pub fn begin_pointer_window_interaction(
        &mut self,
        target: &WindowId,
        button: u32,
        time: InputTime,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) -> bool {
        if let Err(reason) = self
            .state
            .begin_owner_interaction(target, button, time, edge)
        {
            log::warn!(target: "afar::interaction", "Owner operation rejected target={target:?} edge={edge:?}: {reason}");
            return false;
        }
        self.pointer_button(button, ButtonState::Pressed, time);
        true
    }
}

impl State {
    pub(super) fn record_window_move_drop(
        &mut self,
        start: Point<f64, Logical>,
        location: Point<f64, Logical>,
    ) {
        let interaction = self.interaction.as_ref().unwrap();
        if interaction.edges.is_some() {
            return;
        }
        let window = self.window(&interaction.window).unwrap();
        self.move_drop = Some(WindowMove {
            window: window.id.clone(),
            serial: interaction.serial,
            start,
            location,
            mapping: window.mapping_order,
        });
    }

    pub(super) fn record_dnd_tiled_move_drop(&mut self, location: Point<f64, Logical>) {
        let Some(interaction) = self.interaction.as_ref() else {
            return;
        };
        if matches!(interaction.input, Input::Dnd(_))
            && interaction.edges.is_none()
            && self
                .window(&interaction.window)
                .is_some_and(|window| window.tiled.is_some())
        {
            self.record_window_move_drop(interaction.start, location);
        }
    }

    pub(super) fn interaction_cursor(&self) -> Option<&'static CursorImage> {
        let interaction = self.interaction.as_ref()?;
        matches!(interaction.input, Input::Keyboard).then(|| {
            interaction
                .edges
                .map_or(&CursorImage::Named(CursorIcon::Move), Edges::cursor)
        })
    }

    fn interaction_allowed(&self, edge: Option<xdg_toplevel::ResizeEdge>) -> bool {
        self.interaction.is_none()
            && self.data_device.drag.is_none()
            && self.popup_grab.is_none()
            && !self.session_lock.active()
            && self.input_activity == InputActivity::Enabled
            && edge != Some(xdg_toplevel::ResizeEdge::None)
    }

    fn begin_owner_interaction(
        &mut self,
        target: &WindowId,
        button: u32,
        time: InputTime,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) -> Result<(), &'static str> {
        if !self.interaction_allowed(edge)
            || !self.pointer_present
            || self.pointer_grabbed()
            || self.touch_grabbed()
            || self.pointer_constraints.is_active()
            || self.exclusive_layer().is_some()
        {
            return Err("input disabled, grab, constraint, lock or exclusive layer owns input");
        }
        let pointer = self.pointer.clone();
        let location = pointer.current_location();
        let Some(hit) = self.surface_under(location).filter(|hit| {
            hit.window.as_ref() == Some(target)
                && pointer.current_focus().as_ref() == Some(&hit.surface)
        }) else {
            return Err("pointer hit or focus does not belong to target");
        };
        let mut root = hit.surface;
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if root.id() != target.surface {
            return Err("hit surface tree does not belong to target");
        }
        let Some(window) = self.window(target).filter(|window| {
            (window.native().is_some() || window.x11().is_some())
                && ((window.accepts_normal_operation() && edge.is_some())
                    || window.accepts_floating_operation()
                    || (edge.is_none()
                        && (window.accepts_maximized_move() || window.accepts_normal_operation())))
        }) else {
            return Err("window lifecycle or mode does not allow this operation");
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        let interaction = Interaction {
            input: Input::Pointer,
            serial: SERIAL_COUNTER.next_serial(),
            window: target.clone(),
            start: location,
            initial,
            edges: edge.map(Edges),
            restore: None,
            unsnap: None,
            layout_resize: None,
            last_motion: None,
        };
        self.cancel_gesture(time);
        self.start_interaction(
            interaction,
            Some(GrabStartData {
                focus: None,
                button,
                location,
            }),
        );
        Ok(())
    }

    pub(super) fn begin_titlebar_interaction(
        &mut self,
        target: &WindowId,
        button: u32,
        location: Point<f64, Logical>,
        time: InputTime,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) -> Result<(), &'static str> {
        if !self.interaction_allowed(edge)
            || !self.pointer_present
            || self.pointer_grabbed()
            || self.touch_grabbed()
            || self.pointer_constraints.is_active()
            || self.exclusive_layer().is_some()
        {
            return Err("input disabled, grab, constraint, lock or exclusive layer owns input");
        }
        let Some(window) = self.window(target).filter(|window| {
            (window.native().is_some() || window.x11().is_some())
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && ((window.accepts_normal_operation() && edge.is_some())
                    || window.accepts_floating_operation()
                    || (edge.is_none()
                        && (window.accepts_maximized_move() || window.accepts_normal_operation())))
        }) else {
            return Err("window lifecycle or mode does not allow this operation");
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        let interaction = Interaction {
            input: Input::Pointer,
            serial: SERIAL_COUNTER.next_serial(),
            window: target.clone(),
            start: location,
            initial,
            edges: edge.map(Edges),
            restore: None,
            unsnap: None,
            layout_resize: None,
            last_motion: None,
        };
        self.cancel_gesture(time);
        self.start_interaction(
            interaction,
            Some(GrabStartData {
                focus: None,
                button,
                location,
            }),
        );
        Ok(())
    }

    pub(super) fn begin_interaction(
        &mut self,
        native: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) {
        log::info!(target: "afar::interaction", "Client operation request surface={:?} serial={serial:?} edge={edge:?}", native.wl_surface().id());
        let Some(seat_handle) = Seat::<Self>::from_resource(&seat) else {
            log::warn!(target: "afar::interaction", "Client operation rejected: unknown seat");
            return;
        };
        if let Some(space) = self.agent_spaces.space_for_seat(&seat_handle) {
            self.begin_agent_interaction(space, native, serial, edge);
            return;
        }
        if !self.interaction_allowed(edge) {
            log::warn!(target: "afar::interaction", "Client operation rejected: interaction, drag, popup, lock, seat activity or invalid resize edge");
            return;
        }
        if seat_handle != self.seat {
            log::warn!(target: "afar::interaction", "Client operation rejected: foreign seat");
            return;
        }
        if self.keyboard_trigger.as_ref().is_some_and(|trigger| {
            trigger.serial == serial
                && self.keyboard.current_focus().is_some_and(|surface| {
                    surface.id() == trigger.surface && surface == *native.wl_surface()
                })
        }) {
            if let Some(window) = self.windows.get(&native.wl_surface().id())
                && window.native() == Some(&native)
            {
                let id = window.id.clone();
                self.begin_keyboard_interaction(&id, edge, serial);
            }
            return;
        }
        let pointer = self.pointer.clone();
        let pointer_start = (self.pointer_present && pointer.has_grab(serial))
            .then(|| pointer.grab_start_data())
            .flatten()
            .filter(|start| pointer.is_button_pressed(start.button) && start.focus.is_some());
        let (surface, location, input) = if let Some(start) = &pointer_start {
            (
                start.focus.as_ref().unwrap().0.clone(),
                pointer.current_location(),
                Input::Pointer,
            )
        } else if let Some((slot, location, surface)) = self.touch_action(serial) {
            (surface, location, Input::Touch(slot))
        } else {
            log::warn!(target: "afar::interaction", "Client operation rejected: serial has no held pointer/touch press with a focused surface");
            return;
        };
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if root != *native.wl_surface() {
            log::warn!(target: "afar::interaction", "Client operation rejected: press belongs to another surface tree");
            return;
        }
        let Some(window) = self.windows.get(&root.id()).filter(|window| {
            window.native() == Some(&native)
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && ((window.accepts_normal_operation() && edge.is_some())
                    || window.accepts_floating_operation()
                    || (edge.is_none()
                        && matches!(input, Input::Pointer)
                        && (window.accepts_maximized_move() || window.accepts_normal_operation())))
        }) else {
            log::warn!(target: "afar::interaction", "Client operation rejected: target is unmapped, minimized, unplaced or in an unsupported mode transition");
            return;
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        let id = window.id.clone();
        let edges = edge.map(Edges);
        self.start_interaction(
            Interaction {
                input,
                serial,
                window: id,
                start: location,
                initial,
                edges,
                restore: None,
                unsnap: None,
                layout_resize: None,
                last_motion: None,
            },
            pointer_start,
        );
    }

    pub(super) fn begin_x11_interaction(
        &mut self,
        target: &smithay::xwayland::X11Surface,
        x11_button: u32,
        edge: Option<xdg_toplevel::ResizeEdge>,
    ) {
        log::info!(
            target: "afar::interaction",
            "X11 client operation request window={} button={x11_button} edge={edge:?}",
            target.window_id()
        );
        if !self.interaction_allowed(edge)
            || !self.pointer_present
            || self.pointer_constraints.is_active()
            || self.exclusive_layer().is_some()
            || self.touch_grabbed()
        {
            log::warn!(
                target: "afar::interaction",
                "X11 client operation rejected: interaction, drag, popup, lock, constraint, exclusive layer, touch or invalid resize edge"
            );
            return;
        }
        let expected_button = match x11_button {
            0 => None,
            1 => Some(0x110),
            2 => Some(0x112),
            3 => Some(0x111),
            _ => {
                log::warn!(
                    target: "afar::interaction",
                    "X11 client operation rejected: unsupported X11 button {x11_button}"
                );
                return;
            }
        };
        let pointer = self.pointer.clone();
        let Some(start) = pointer.grab_start_data().filter(|start| {
            pointer.is_button_pressed(start.button)
                && start.focus.is_some()
                && expected_button.is_none_or(|button| start.button == button)
        }) else {
            log::warn!(
                target: "afar::interaction",
                "X11 client operation rejected: no matching held pointer press with a focused surface"
            );
            return;
        };
        let location = pointer.current_location();
        let mut root = start.focus.as_ref().unwrap().0.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let Some(window) = self.windows.get(&root.id()).filter(|window| {
            window.x11() == Some(target)
                && window.mapped
                && !window.is_minimized()
                && window.location.is_some()
                && ((window.accepts_normal_operation() && edge.is_some())
                    || window.accepts_floating_operation()
                    || (edge.is_none()
                        && (window.accepts_maximized_move() || window.accepts_normal_operation())))
        }) else {
            log::warn!(
                target: "afar::interaction",
                "X11 client operation rejected: press does not belong to an eligible target window"
            );
            return;
        };
        let initial = Rectangle::new(window.location.unwrap(), window.geometry().unwrap().size);
        let id = window.id.clone();
        let edges = edge.map(Edges);
        self.start_interaction(
            Interaction {
                input: Input::Pointer,
                serial: SERIAL_COUNTER.next_serial(),
                window: id,
                start: location,
                initial,
                edges,
                restore: None,
                unsnap: None,
                layout_resize: None,
                last_motion: None,
            },
            Some(start),
        );
    }

    fn setup_interaction_state(&mut self, interaction: &mut Interaction) {
        let window = self.windows.get_mut(&interaction.window.surface).unwrap();
        let visual = window.visual_location().to_i32_round();
        let opening = window.visual.opening.take().is_some();
        window.stop_size_motion();
        if interaction.edges.is_some() && window.tiled.is_some() {
            if let Some(motion) = &mut window.motion {
                motion.hold();
            }
        } else if window.motion.is_some() || opening {
            let location = if opening {
                visual
            } else {
                window.visual_location().to_i32_round()
            };
            window.motion = None;
            if window.mode() == super::WindowMode::Normal {
                window.place_mode(location);
            } else {
                window.location = Some(location);
            }
            interaction.initial.loc = location;
        }
        let serial = interaction.serial;
        self.move_drop = None;
        self.clear_move_preview();
        let id = interaction.window.clone();
        let edges = interaction.edges;
        let initial = interaction.initial;
        log::info!(target: "afar::interaction", "Operation started target={id:?} pointer={} edges={:?} initial={initial:?}", matches!(interaction.input, Input::Pointer), edges.map(|edge| edge.0));
        self.observe_window(&id, super::WindowChange::Geometry);
        let native = self.windows[&id.surface].native().cloned();
        let titlebar_height = self.windows[&id.surface].titlebar_height;
        // A new operation supersedes anchoring from an earlier unfinished commit.
        let window = self.windows.get_mut(&id.surface).unwrap();
        if window.accepts_maximized_move() {
            interaction.restore = Some(window.normal_restore());
        } else if edges.is_none() && window.tiled.is_none() {
            interaction.unsnap = window.floating.snap.map(UnsnapMove::Armed);
        } else if edges.is_some() && window.tiled.is_none() {
            window.floating.snap = None;
        }
        if window.tiled.is_none() {
            window.owner_resize = None;
        }
        interaction.layout_resize = window.tiled.zip(edges).map(|(tiled, edges)| {
            if let Some(native) = &native {
                native.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                });
                native.send_configure();
            }
            WindowLayoutResize::new(window.mapping().unwrap(), serial, tiled.geometry, edges.0)
        });
        let constraints = window.size_constraints();
        window.resize = edges.filter(|_| window.tiled.is_none()).map(|edges| {
            if let Some(native) = &native {
                let outer = constraints.constrain(initial.size);
                let content = super::Window::content_size_for_outer(outer, titlebar_height);
                native.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(content);
                });
                let first = native.send_configure();
                Resize {
                    anchor: initial,
                    edges,
                    first,
                    in_flight: Some(first),
                    final_configure: None,
                }
            } else {
                Resize {
                    anchor: initial,
                    edges,
                    first: serial,
                    in_flight: None,
                    final_configure: None,
                }
            }
        });
    }

    fn start_interaction(
        &mut self,
        mut interaction: Interaction,
        pointer_start: Option<GrabStartData<Self>>,
    ) {
        self.setup_interaction_state(&mut interaction);
        let input = interaction.input;
        let serial = interaction.serial;
        let edges = interaction.edges;
        self.key_filter.cancel_press();
        self.interaction = Some(interaction);
        match input {
            Input::Pointer => {
                let pointer = self.pointer.clone();
                pointer.set_grab(
                    self,
                    WindowGrab {
                        start: pointer_start.unwrap(),
                    },
                    serial,
                    Focus::Clear,
                );
                pointer.frame(self);
                self.set_cursor_image(
                    edges.map_or(CursorImage::Named(CursorIcon::Grabbing), |edges| {
                        edges.cursor().clone()
                    }),
                );
            }
            Input::Touch(_) => self.cancel_touch_delivery(),
            Input::Dnd(_) => (),
            Input::Keyboard => {
                self.cursor_output_dirty = true;
                self.output_update = true;
                self.refresh_cursor_output();
                self.keyboard_trigger = None;
                self.prepare_input_focus_change();
                self.selection_focus(&self.seat.clone(), None);
                self.keyboard
                    .clone()
                    .set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
    }

    pub(super) fn pointer_interacting(&self) -> bool {
        matches!(
            self.interaction
                .as_ref()
                .map(|interaction| interaction.input),
            Some(Input::Pointer)
        )
    }

    pub(super) fn interaction_touch_slot(&self) -> Option<TouchSlot> {
        match self.interaction.as_ref()?.input {
            Input::Touch(slot) => Some(slot),
            Input::Pointer | Input::Keyboard | Input::Dnd(_) => None,
        }
    }

    pub(super) fn dnd_interaction(&self) -> Option<(&WindowId, u64)> {
        let interaction = self.interaction.as_ref()?;
        match interaction.input {
            Input::Dnd(sequence) => Some((&interaction.window, sequence)),
            _ => None,
        }
    }

    pub(super) fn begin_dnd_interaction(
        &mut self,
        id: &WindowId,
        sequence: u64,
        location: Point<f64, Logical>,
        offset: Point<i32, Logical>,
    ) -> bool {
        if self.interaction.is_some() {
            return false;
        }
        let Some(window) = self.window(id).filter(|window| {
            window.mapped
                && !window.is_minimized()
                && (window.accepts_normal_operation() || window.accepts_maximized_move())
        }) else {
            return false;
        };
        let inserted = window.location.is_none();
        if inserted
            && let Some(output) = self
                .outputs
                .iter()
                .find(|output| output.configuration.bounds().contains(location))
                .map(|output| output.output.clone())
        {
            let window = self.windows.get_mut(&id.surface).unwrap();
            if window.output.as_ref() != Some(&output) {
                window.output = Some(output);
            }
        }
        let window = self.window(id).unwrap();
        let size = window.geometry().unwrap().size;
        let content_size = window.content_geometry().unwrap().size;
        let titlebar_height = window.titlebar_height;
        // Only newly mapped windows use the hint. Existing windows retain the
        // current grab point, just like an ordinary xdg_toplevel.move.
        let position = window.location.unwrap_or_else(|| {
            let offset = Point::from((
                offset.x.clamp(0, content_size.w),
                offset.y.clamp(0, content_size.h),
            ));
            let requested =
                (location - offset.to_f64() - Point::from((0., f64::from(titlebar_height))))
                    .to_i32_round();
            window.floating_move_location(&self.outputs, requested)
        });
        if inserted {
            self.windows
                .get_mut(&id.surface)
                .unwrap()
                .place_mode(position);
            self.stacking.insert(0, id.clone());
            self.observe_order();
            self.dialog_focus_dirty = true;
            self.placement_update = true;
        }
        self.start_interaction(
            Interaction {
                input: Input::Dnd(sequence),
                serial: SERIAL_COUNTER.next_serial(),
                window: id.clone(),
                start: location,
                initial: Rectangle::new(position, size),
                edges: None,
                restore: None,
                unsnap: None,
                layout_resize: None,
                last_motion: None,
            },
            None,
        );
        self.raise_window_branch(&id.surface);
        self.refresh_root_popups(&id.surface);
        let surface = self.windows[&id.surface].surface().clone();
        if inserted {
            self.refresh_surface_tree_preferences(&surface);
        }
        self.refresh_output_tree(&surface);
        self.output_update = true;
        true
    }

    pub(super) fn interaction_valid(&self) -> bool {
        self.interaction.as_ref().is_none_or(|interaction| {
            self.windows
                .get(&interaction.window.surface)
                .is_some_and(|window| {
                    window.id == interaction.window
                        && window.mapped
                        && !window.is_minimized()
                        && window.location.is_some()
                })
        })
    }

    pub(super) fn interaction_motion(&mut self, location: Point<f64, Logical>) {
        if let Some(interaction) = &mut self.interaction {
            if interaction.last_motion.is_none() {
                log::info!(target: "afar::interaction", "Operation first motion target={:?} start={:?} location={location:?}", interaction.window, interaction.start);
            }
            interaction.last_motion = Some(location);
        }
        if let Some(interaction) = &mut self.interaction
            && let Some(resize) = &mut interaction.layout_resize
        {
            resize.delta = location - interaction.start;
            return;
        }
        let Some(interaction) = &self.interaction else {
            return;
        };
        let owner = interaction.window.clone();
        self.observe_window(&owner, super::WindowChange::Geometry);
        let interaction = self.interaction.as_ref().unwrap();
        if interaction.restore.is_some() {
            let id = interaction.window.clone();
            if self.window(&id).unwrap().accepts_maximized_move() {
                if location == interaction.start {
                    return;
                }
                self.start_restore_move(&id, interaction.initial, interaction.start, location);
            }
            if self.update_restore_move(&id, location) {
                return;
            }
        }
        if let Some(UnsnapMove::Armed(snap)) = self.interaction.as_ref().and_then(|i| i.unsnap) {
            let start = self.interaction.as_ref().unwrap().start;
            let delta = location - start;
            if delta.x.abs().max(delta.y.abs()) < 6.0 {
                return;
            }
            self.trigger_unsnap_move(snap, location);
            return;
        }
        let interaction = self.interaction.as_ref().unwrap();
        let id = interaction.window.clone();
        let input = interaction.input;
        let initial = interaction.initial;
        let edges = interaction.edges;
        let delta = location - interaction.start;
        let (titlebar_height, is_floating_snap, current_outer_size) = {
            let window = &self.windows[&id.surface];
            (
                window.titlebar_height,
                matches!(input, Input::Pointer | Input::Touch(_))
                    && window.tiled.is_none()
                    && window.mode() == super::WindowMode::Normal,
                window.geometry().map_or(initial.size, |geom| geom.size),
            )
        };
        if let Some(edges) = edges {
            let mut size = initial.size;
            if edges.horizontal() {
                size.w = (f64::from(size.w) + if edges.left() { -delta.x } else { delta.x }).round()
                    as i32;
            }
            if edges.vertical() {
                size.h = (f64::from(size.h) + if edges.top() { -delta.y } else { delta.y }).round()
                    as i32;
            }
            if is_floating_snap {
                size = self.snap_floating_resize(&id, initial, edges, size);
            }
            let window = self.windows.get_mut(&id.surface).unwrap();
            let outer = window.size_constraints().constrain(size);
            let content = super::Window::content_size_for_outer(outer, titlebar_height);
            if let Some(native) = window.native().cloned() {
                native.with_pending_state(|state| state.size = Some(content));
                let resize = window.resize.as_mut().unwrap();
                if resize.in_flight.is_none() {
                    resize.in_flight = native.send_pending_configure();
                }
            } else if let Some(x11) = window.x11().cloned() {
                let mut loc = initial.loc;
                if edges.left() {
                    loc.x = initial.loc.x.saturating_add(initial.size.w).saturating_sub(outer.w);
                }
                if edges.top() {
                    loc.y = initial.loc.y.saturating_add(initial.size.h).saturating_sub(outer.h);
                }
                let content_loc = window.content_geometry().map_or((0, 0).into(), |g| g.loc);
                window.location = Some(loc);
                let mut rect = x11.last_configure();
                rect.loc = loc + Point::from((0, titlebar_height)) - content_loc;
                rect.size = content;
                let res = x11.configure(rect);
                let owner = window.id.clone();
                let surface = window.surface().clone();
                self.xwm_result(res);
                self.refresh_root_popups(&owner.surface);
                self.refresh_input_popup();
                self.refresh_output_tree(&surface);
                self.output_update = true;
            }
        } else {
            let mut requested = (initial.loc.to_f64() + delta).to_i32_round();
            if is_floating_snap {
                requested = self.snap_floating_move(&id, requested, current_outer_size);
            }
            let window = self.windows.get_mut(&id.surface).unwrap();
            window.location = Some(window.floating_move_location(&self.outputs, requested));
            let is_x11 = window.x11().is_some();
            let surface = window.surface().clone();
            let owner = window.id.clone();
            if is_x11 {
                self.placed_x11(&owner);
            }
            self.refresh_root_popups(&owner.surface);
            self.refresh_input_popup();
            self.refresh_output_tree(&surface);
            self.output_update = true;
        }
    }

    pub(super) fn cancel_output_interaction(&mut self, identity: &smithay::output::WeakOutput) {
        let belongs = |id: &WindowId| {
            self.window(id)
                .and_then(|window| window.output.as_ref())
                .is_some_and(|output| output == identity)
        };
        let active = self
            .interaction
            .as_ref()
            .is_some_and(|interaction| belongs(&interaction.window));
        if self
            .move_drop
            .as_ref()
            .is_some_and(|drop| belongs(&drop.window))
        {
            self.move_drop = None;
        }
        if active {
            self.cancel_window_interaction(InputTime::now());
        }
    }

    pub(super) fn cancel_window_interaction(&mut self, time: InputTime) {
        if let Some(interaction) = &mut self.interaction
            && let Some(resize) = &mut interaction.layout_resize
        {
            resize.cancelled = true;
        }
        let Some(interaction) = &self.interaction else {
            return;
        };
        let input = interaction.input;
        let restore = interaction
            .restore
            .map(|original| (interaction.window.clone(), original));
        let unsnap_cancel = match interaction.unsnap {
            Some(UnsnapMove::Restoring { original, .. }) => {
                Some((interaction.window.clone(), original))
            }
            _ => None,
        };
        // A restored move cancels through its mode transition below.
        if restore.is_none() && unsnap_cancel.is_none() && interaction.layout_resize.is_none() {
            if interaction.edges.is_some() {
                let window = &self.windows[&interaction.window.surface];
                let outer = window.size_constraints().constrain(interaction.initial.size);
                let content =
                    super::Window::content_size_for_outer(outer, window.titlebar_height);
                if let Some(native) = window.native() {
                    native.with_pending_state(|state| state.size = Some(content));
                } else if let Some(x11) = window.x11().cloned() {
                    let initial_loc = interaction.initial.loc;
                    let content_loc = window.content_geometry().map_or((0, 0).into(), |g| g.loc);
                    let titlebar_height = window.titlebar_height;
                    let mut rect = x11.last_configure();
                    rect.loc = initial_loc + Point::from((0, titlebar_height)) - content_loc;
                    rect.size = content;
                    self.windows.get_mut(&interaction.window.surface).unwrap().location =
                        Some(initial_loc);
                    self.xwm_result(x11.configure(rect));
                    self.output_update = true;
                }
            } else {
                self.interaction_motion(interaction.start);
            }
        }
        match input {
            Input::Pointer => self.release_pointer_buttons(time),
            // These contacts already received cancel. Keep suppressing them
            // until the full physical sequence ends.
            Input::Touch(_) => self.finish_interaction(),
            Input::Keyboard | Input::Dnd(_) => self.finish_interaction(),
        }
        if let Some((id, original)) = restore {
            self.cancel_restored_move(&id, original);
        }
        if let Some((id, original)) = unsnap_cancel {
            self.cancel_unsnapped_move(&id, original);
        }
    }

    pub(super) fn unsnap_moving(&self, id: &WindowId) -> bool {
        self.interaction
            .as_ref()
            .is_some_and(|interaction| &interaction.window == id && interaction.unsnap.is_some())
    }

    fn trigger_unsnap_move(
        &mut self,
        snap: super::layout::FloatingSnap,
        cursor: Point<f64, Logical>,
    ) {
        let (id, start) = {
            let interaction = self.interaction.as_ref().unwrap();
            (interaction.window.clone(), interaction.start)
        };
        let fraction_x = ((start.x - f64::from(snap.slot.loc.x))
            / f64::from(snap.slot.size.w.max(1)))
        .clamp(0.0, 1.0);
        let desired = self
            .window(&id)
            .unwrap()
            .size_constraints()
            .constrain(snap.restore.size);
        let raw_y = (start.y - f64::from(snap.slot.loc.y)).max(0.0);
        let grab_y = if raw_y <= 48.0 && f64::from(desired.h) >= raw_y {
            raw_y
        } else {
            ((raw_y / f64::from(snap.slot.size.h.max(1))).clamp(0.0, 1.0)) * f64::from(desired.h)
        };

        {
            let window = self.windows.get_mut(&id.surface).unwrap();
            window.floating.snap = None;
            window.floating.last_unsnap_restore = Some(snap.restore);
        }
        let current_size = self.window(&id).unwrap().geometry().unwrap().size;
        let offset = Point::<f64, Logical>::from((
            fraction_x * f64::from(current_size.w),
            grab_y.min(f64::from(current_size.h)),
        ));
        let requested = (cursor - offset).to_i32_round();
        let anchored = self
            .window(&id)
            .unwrap()
            .floating_move_location(&self.outputs, requested);
        {
            let window = self.windows.get_mut(&id.surface).unwrap();
            window.location = Some(anchored);
            window.set_normal_geometry(Rectangle::new(anchored, desired));
        }
        if let Some(interaction) = &mut self.interaction {
            interaction.unsnap = Some(UnsnapMove::Restoring {
                original: snap,
                fraction_x,
                grab_y,
            });
            interaction.initial = Rectangle::new(anchored, current_size);
            interaction.start = cursor;
        }

        let titlebar_height = self.window(&id).unwrap().titlebar_height;
        let content_desired = super::Window::content_size_for_outer(desired, titlebar_height);
        if let Some(native) = self.window(&id).and_then(super::Window::native).cloned() {
            native.with_pending_state(|state| {
                super::layout::set_tiled_states(state, false);
                state.size = Some(content_desired);
            });
            if native.is_initial_configure_sent() {
                let serial = native.send_configure();
                self.windows.get_mut(&id.surface).unwrap().owner_resize = Some(
                    super::owner_resize::OwnerResize::new_floating(serial, desired),
                );
            }
        } else if let Some(x11) = self.window(&id).and_then(super::Window::x11).cloned() {
            let content_loc = self
                .window(&id)
                .and_then(|w| w.content_geometry())
                .map_or((0, 0).into(), |g| g.loc);
            let mut rect = x11.last_configure();
            rect.loc = anchored + Point::from((0, titlebar_height)) - content_loc;
            rect.size = content_desired;
            let res = x11.configure(rect);
            self.xwm_result(res);
        }

        let surface = self.windows[&id.surface].surface().clone();
        self.refresh_root_popups(&id.surface);
        self.refresh_input_popup();
        self.refresh_output_tree(&surface);
        self.output_update = true;
    }

    pub(super) fn reanchor_unsnap_commit(&mut self, surface_id: &super::ObjectId) {
        let Some((id, cursor, fraction_x, grab_y)) =
            self.interaction.as_ref().and_then(|interaction| {
                if &interaction.window.surface != surface_id {
                    return None;
                }
                let UnsnapMove::Restoring {
                    fraction_x, grab_y, ..
                } = interaction.unsnap?
                else {
                    return None;
                };
                Some((
                    interaction.window.clone(),
                    interaction.last_motion.unwrap_or(interaction.start),
                    fraction_x,
                    grab_y,
                ))
            })
        else {
            return;
        };
        let Some(size) = self.window(&id).and_then(|w| w.geometry()).map(|g| g.size) else {
            return;
        };
        let offset = Point::<f64, Logical>::from((
            fraction_x * f64::from(size.w),
            grab_y.min(f64::from(size.h)),
        ));
        let requested = (cursor - offset).to_i32_round();
        let anchored = self
            .window(&id)
            .unwrap()
            .floating_move_location(&self.outputs, requested);
        if let Some(window) = self.windows.get_mut(&id.surface) {
            window.place_mode(anchored);
        }
        if let Some(interaction) = &mut self.interaction {
            interaction.initial = Rectangle::new(anchored, size);
            interaction.start = cursor;
        }
        let surface = self.windows[&id.surface].surface().clone();
        self.refresh_root_popups(&id.surface);
        self.refresh_input_popup();
        self.refresh_output_tree(&surface);
        self.output_update = true;
    }

    fn cancel_unsnapped_move(&mut self, id: &WindowId, original: super::layout::FloatingSnap) {
        let Some(window) = self.windows.get_mut(&id.surface) else {
            return;
        };
        window.floating.snap = Some(original);
        window.floating.location = Some(original.slot.loc);
        window.place_mode(original.slot.loc);
        window.set_normal_geometry(original.slot);
        let titlebar_height = window.titlebar_height;
        let content_slot = super::Window::content_size_for_outer(original.slot.size, titlebar_height);
        if let Some(native) = window.native().cloned() {
            native.with_pending_state(|state| {
                super::layout::set_tiled_states(state, false);
                state.size = Some(content_slot);
            });
            if native.is_initial_configure_sent() {
                let serial = native.send_configure();
                self.windows.get_mut(&id.surface).unwrap().owner_resize = Some(
                    super::owner_resize::OwnerResize::new_floating(serial, original.slot.size),
                );
            }
        }
        let surface = self.windows[&id.surface].surface().clone();
        self.refresh_root_popups(&id.surface);
        self.refresh_input_popup();
        self.refresh_output_tree(&surface);
        self.output_update = true;
    }

    pub(super) fn commit_restored_move(
        &mut self,
        id: &WindowId,
        geometry: Rectangle<i32, Logical>,
        start: Point<f64, Logical>,
    ) {
        if let Some(interaction) = &mut self.interaction
            && interaction.window == *id
            && interaction.restore.is_some()
        {
            interaction.initial = geometry;
            interaction.start = start;
        }
    }

    // Pointer grabs call this while locked. Do not query the pointer here.
    pub(super) fn finish_interaction(&mut self) {
        let Some(interaction) = self.interaction.take() else {
            return;
        };
        if let Some(window) = self.windows.get_mut(&interaction.window.surface)
            && let Some(motion) = &mut window.motion
        {
            motion.release();
        }
        if interaction.edges.is_none()
            && let Some(window) = self.windows.get_mut(&interaction.window.surface)
            && window.location != Some(interaction.initial.loc)
        {
            window.floating.position_recovered = false;
        }
        self.clear_move_preview();
        log::info!(target: "afar::interaction", "Operation finished target={:?} last_motion={:?}", interaction.window, interaction.last_motion);
        if let Some(mut resize) = interaction.layout_resize {
            resize.finished = true;
            self.layout_resize_finished = Some(resize);
            if let Some(window) = self.window(&interaction.window)
                && window.mapped
                && window.surface().is_alive()
                && let Some(native) = window
                    .native()
                    .filter(|native| native.xdg_toplevel().is_alive())
            {
                native.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Resizing);
                });
                native.send_configure();
            }
        }
        self.observe_window(&interaction.window, super::WindowChange::Geometry);
        self.placement_update = true;
        if let Some(window) = self.windows.get_mut(&interaction.window.surface)
            && window.id == interaction.window
        {
            if let Some(native) = window.native().cloned()
                && let Some(resize) = &mut window.resize
            {
                if window.mapped
                    && native.wl_surface().is_alive()
                    && native.xdg_toplevel().is_alive()
                {
                    let size = native
                        .with_pending_state(|state| state.size)
                        .map(|size| WindowSizeConstraints::native(&native).constrain_content(size));
                    native.with_pending_state(|state| {
                        state.states.unset(xdg_toplevel::State::Resizing);
                        state.size = size;
                    });
                    resize.final_configure = Some(native.send_configure());
                } else {
                    window.resize = None;
                }
            } else if window.x11().is_some()
                && window.resize.take().is_some()
                && let Some(size) = window.geometry().map(|g| g.size)
                && size != interaction.initial.size
            {
                window.floating.user_size = Some(size);
                window.floating.position_recovered = false;
            }
        }
        if matches!(interaction.input, Input::Pointer) {
            self.set_cursor_image(CursorImage::Named(CursorIcon::Default));
        } else if matches!(interaction.input, Input::Keyboard) {
            self.cursor_output_dirty = true;
            self.output_update = true;
            self.restore_interaction_keyboard(&interaction.window);
        }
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
        if window.native().is_none() {
            return;
        }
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
        let size_changed = size != resize.anchor.size;
        let window = self.windows.get_mut(&surface.id()).unwrap();
        window.location = Some(location);
        if finished {
            if size_changed {
                window.floating.user_size = Some(size);
                window.floating.position_recovered = false;
            }
            window.resize = None;
            self.placement_update = true;
        }
    }

    pub(super) fn begin_native_resize(
        &mut self,
        id: &WindowId,
        initial: Rectangle<i32, Logical>,
        edge: xdg_toplevel::ResizeEdge,
    ) -> bool {
        let Some(window) = self
            .windows
            .get_mut(&id.surface)
            .filter(|window| window.id == *id)
        else {
            return false;
        };
        let Some(native) = window.native().cloned() else {
            return false;
        };
        let outer = window.size_constraints().constrain(initial.size);
        let content = super::Window::content_size_for_outer(outer, window.titlebar_height);
        native.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
            state.size = Some(content);
        });
        let first = native.send_configure();
        window.resize = Some(Resize {
            anchor: initial,
            edges: Edges(edge),
            first,
            in_flight: Some(first),
            final_configure: None,
        });
        true
    }

    pub(super) fn update_native_resize(&mut self, id: &WindowId, size: Size<i32, Logical>) {
        let Some(window) = self
            .windows
            .get_mut(&id.surface)
            .filter(|window| window.id == *id)
        else {
            return;
        };
        let outer = window.size_constraints().constrain(size);
        let content = super::Window::content_size_for_outer(outer, window.titlebar_height);
        let Some(native) = window.native().cloned() else {
            return;
        };
        native.with_pending_state(|state| state.size = Some(content));
        if let Some(resize) = window.resize.as_mut()
            && resize.in_flight.is_none()
        {
            resize.in_flight = native.send_pending_configure();
        }
    }

    pub(super) fn finish_native_resize(&mut self, id: &WindowId) {
        let Some(window) = self
            .windows
            .get_mut(&id.surface)
            .filter(|window| window.id == *id)
        else {
            return;
        };
        let mapped = window.mapped;
        let Some(native) = window.native().cloned() else {
            window.resize = None;
            return;
        };
        let Some(resize) = &mut window.resize else {
            return;
        };
        if mapped && native.wl_surface().is_alive() && native.xdg_toplevel().is_alive() {
            let size = native
                .with_pending_state(|state| state.size)
                .map(|size| WindowSizeConstraints::native(&native).constrain_content(size));
            native.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Resizing);
                state.size = size;
            });
            resize.final_configure = Some(native.send_configure());
        } else {
            window.resize = None;
        }
    }

    pub(super) fn supersede_interaction(&mut self, id: &WindowId) {
        self.observe_window(id, super::WindowChange::Geometry);
        if let Some(space) = self.window(id).map(|window| window.space)
            && self.spaces.is_agent(space)
        {
            self.clear_agent_interaction_only(space, id);
        }
        if self
            .move_drop
            .as_ref()
            .is_some_and(|drop| drop.window == *id)
        {
            self.move_drop = None;
        }
        self.retire_restore_move(id);
        if let Some(interaction) = &mut self.interaction
            && interaction.window == *id
            && let Some(resize) = &mut interaction.layout_resize
        {
            resize.cancelled = true;
        }
        if self
            .interaction
            .as_ref()
            .is_some_and(|interaction| interaction.window == *id)
        {
            if !self.pointer_interacting() {
                self.finish_interaction();
            } else {
                self.release_pointer_buttons(InputTime::now());
            }
        }
        let window = self.windows.get_mut(&id.surface).unwrap();
        let pointer_resize = window.resize.take().is_some();
        let owner_resize = window.owner_resize.take().is_some();
        if pointer_resize || owner_resize {
            self.placement_update = true;
        }
    }

    pub(super) fn ack_resize(&mut self, surface: &WlSurface, configure: Configure) {
        self.observe_committed_geometry(surface);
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
                    .map(|size| WindowSizeConstraints::native(&native).constrain_content(size));
                native.with_pending_state(|state| state.size = size);
                resize.in_flight = native.send_pending_configure();
            }
        }
    }
}

impl super::Window {
    pub(super) fn floating_move_location(
        &self,
        outputs: &super::output::Outputs,
        mut location: Point<i32, Logical>,
    ) -> Point<i32, Logical> {
        let Some(output) = self
            .output
            .as_ref()
            .filter(|_| self.tiled.is_none())
            .and_then(|output| outputs.get(&output.downgrade()))
        else {
            return location;
        };
        let bounds = output.configuration.bounds().to_i32_round();
        let area = output.work_area;
        let far = area.loc + area.size.to_point();
        let bounds_far = bounds.loc + bounds.size.to_point();
        let right_reserved = far.x < bounds_far.x;
        let bottom_reserved = far.y < bounds_far.y;
        if right_reserved || bottom_reserved {
            let size = self.geometry().unwrap().size;
            if right_reserved {
                location.x = location.x.min(far.x.saturating_sub(size.w));
            }
            if bottom_reserved {
                location.y = location.y.min(far.y.saturating_sub(size.h));
            }
        }
        // Keep the titlebar reachable when both sides reserve space and
        // the window is already larger than the work area.
        if area.loc.x > bounds.loc.x {
            location.x = location.x.max(area.loc.x);
        }
        if area.loc.y > bounds.loc.y {
            location.y = location.y.max(area.loc.y);
        }
        location
    }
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

fn consider_snap(best: &mut Option<i32>, delta: i32, threshold: i32) {
    if delta.abs() <= threshold && best.is_none_or(|current| delta.abs() < current.abs()) {
        *best = Some(delta);
    }
}

#[allow(clippy::too_many_arguments)]
fn snap_resize_extent(
    min_side: bool,
    prop_min: i32,
    prop_max: i32,
    cross_min: i32,
    cross_max: i32,
    work_span: Option<(i32, i32)>,
    neighbors: impl Iterator<Item = (i32, i32, i32, i32)>,
    threshold: i32,
) -> i32 {
    let mut best = None;
    let target = if min_side { prop_min } else { prop_max };
    if let Some((wa_min, wa_max)) = work_span {
        consider_snap(
            &mut best,
            if min_side { wa_min } else { wa_max }.saturating_sub(target),
            threshold,
        );
    }
    for (n_min, n_max, n_cross_min, n_cross_max) in neighbors {
        if cross_min <= n_cross_max.saturating_add(threshold)
            && cross_max >= n_cross_min.saturating_sub(threshold)
        {
            consider_snap(&mut best, n_min.saturating_sub(target), threshold);
            consider_snap(&mut best, n_max.saturating_sub(target), threshold);
        }
    }
    let snapped = target.saturating_add(best.unwrap_or(0));
    if min_side {
        prop_max.saturating_sub(snapped).max(1)
    } else {
        snapped.saturating_sub(prop_min).max(1)
    }
}

struct SnapTargets {
    work_area: Option<Rectangle<i32, Logical>>,
    neighbors: Vec<Rectangle<i32, Logical>>,
}

impl State {
    fn magnetic_snap_active(&self) -> bool {
        self.magnetic_snap_distance > 0 && !self.keyboard.modifier_state().shift
    }

    fn magnetic_snap_targets(&self, subject: &WindowId) -> SnapTargets {
        let output = self
            .windows
            .get(&subject.surface)
            .and_then(|window| window.output.as_ref());
        let work_area = output
            .and_then(|output| self.outputs.get(&output.downgrade()))
            .map(|entry| entry.work_area);
        let neighbors = self
            .windows
            .values()
            .filter(|window| {
                window.id != *subject
                    && window.mapped
                    && !window.is_minimized()
                    && window.mode() == super::WindowMode::Normal
                    && !window
                        .x11()
                        .is_some_and(|surface| surface.is_override_redirect())
                    && window.output.as_ref() == output
            })
            .filter_map(|window| {
                Some(Rectangle::new(
                    window.location?,
                    window.geometry()?.size,
                ))
            })
            .collect();
        SnapTargets {
            work_area,
            neighbors,
        }
    }

    fn snap_floating_move(
        &self,
        moving: &WindowId,
        requested: Point<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> Point<i32, Logical> {
        if !self.magnetic_snap_active() {
            return requested;
        }
        let threshold = self.magnetic_snap_distance;
        let SnapTargets {
            work_area,
            neighbors,
        } = self.magnetic_snap_targets(moving);
        let mut best_dx = None;
        let mut best_dy = None;

        let req_left = requested.x;
        let req_right = requested.x.saturating_add(size.w);
        let req_top = requested.y;
        let req_bottom = requested.y.saturating_add(size.h);

        if let Some(area) = work_area {
            let wa_left = area.loc.x;
            let wa_right = area.loc.x.saturating_add(area.size.w);
            let wa_top = area.loc.y;
            let wa_bottom = area.loc.y.saturating_add(area.size.h);
            consider_snap(&mut best_dx, wa_left.saturating_sub(req_left), threshold);
            consider_snap(&mut best_dx, wa_right.saturating_sub(req_right), threshold);
            consider_snap(&mut best_dy, wa_top.saturating_sub(req_top), threshold);
            consider_snap(&mut best_dy, wa_bottom.saturating_sub(req_bottom), threshold);
        }

        for neighbor in neighbors {
            let n_left = neighbor.loc.x;
            let n_right = neighbor.loc.x.saturating_add(neighbor.size.w);
            let n_top = neighbor.loc.y;
            let n_bottom = neighbor.loc.y.saturating_add(neighbor.size.h);
            if req_top <= n_bottom.saturating_add(threshold)
                && req_bottom >= n_top.saturating_sub(threshold)
            {
                consider_snap(&mut best_dx, n_right.saturating_sub(req_left), threshold);
                consider_snap(&mut best_dx, n_left.saturating_sub(req_right), threshold);
                consider_snap(&mut best_dx, n_left.saturating_sub(req_left), threshold);
                consider_snap(&mut best_dx, n_right.saturating_sub(req_right), threshold);
            }
            if req_left <= n_right.saturating_add(threshold)
                && req_right >= n_left.saturating_sub(threshold)
            {
                consider_snap(&mut best_dy, n_bottom.saturating_sub(req_top), threshold);
                consider_snap(&mut best_dy, n_top.saturating_sub(req_bottom), threshold);
                consider_snap(&mut best_dy, n_top.saturating_sub(req_top), threshold);
                consider_snap(&mut best_dy, n_bottom.saturating_sub(req_bottom), threshold);
            }
        }

        (
            requested.x.saturating_add(best_dx.unwrap_or(0)),
            requested.y.saturating_add(best_dy.unwrap_or(0)),
        )
            .into()
    }

    fn snap_floating_resize(
        &self,
        resizing: &WindowId,
        initial: Rectangle<i32, Logical>,
        edges: Edges,
        mut size: Size<i32, Logical>,
    ) -> Size<i32, Logical> {
        if !self.magnetic_snap_active() {
            return size;
        }
        let threshold = self.magnetic_snap_distance;
        let SnapTargets {
            work_area,
            neighbors,
        } = self.magnetic_snap_targets(resizing);
        let init_left = initial.loc.x;
        let init_right = initial.loc.x.saturating_add(initial.size.w);
        let init_top = initial.loc.y;
        let init_bottom = initial.loc.y.saturating_add(initial.size.h);

        let prop_left = if edges.left() {
            init_right.saturating_sub(size.w)
        } else {
            init_left
        };
        let prop_right = if edges.horizontal() && !edges.left() {
            init_left.saturating_add(size.w)
        } else {
            init_right
        };
        let prop_top = if edges.top() {
            init_bottom.saturating_sub(size.h)
        } else {
            init_top
        };
        let prop_bottom = if edges.vertical() && !edges.top() {
            init_top.saturating_add(size.h)
        } else {
            init_bottom
        };

        if edges.horizontal() {
            size.w = snap_resize_extent(
                edges.left(),
                prop_left,
                prop_right,
                prop_top,
                prop_bottom,
                work_area.map(|a| (a.loc.x, a.loc.x.saturating_add(a.size.w))),
                neighbors.iter().map(|n| {
                    (
                        n.loc.x,
                        n.loc.x.saturating_add(n.size.w),
                        n.loc.y,
                        n.loc.y.saturating_add(n.size.h),
                    )
                }),
                threshold,
            );
        }
        if edges.vertical() {
            size.h = snap_resize_extent(
                edges.top(),
                prop_top,
                prop_bottom,
                prop_left,
                prop_right,
                work_area.map(|a| (a.loc.y, a.loc.y.saturating_add(a.size.h))),
                neighbors.iter().map(|n| {
                    (
                        n.loc.y,
                        n.loc.y.saturating_add(n.size.h),
                        n.loc.x,
                        n.loc.x.saturating_add(n.size.w),
                    )
                }),
                threshold,
            );
        }

        size
    }
}
