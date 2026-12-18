use super::super::{CursorImage, ObjectId, Resource, State, WlSurface};
use smithay::wayland::xdg_toplevel_drag::ToplevelDrag;
use smithay::{
    backend::input::{InputTime, TouchSlot},
    input::{
        Seat,
        dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source},
        pointer::{Focus, MotionEvent},
        touch::{GrabStartData as TouchStart, MotionEvent as TouchMotion},
    },
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
    wayland::{
        compositor::{SurfaceAttributes, get_role, with_states},
        selection::data_device::{DND_ICON_ROLE, WaylandDndGrabHandler},
    },
};
use std::{any::Any, sync::Arc};

#[derive(Clone, Copy)]
enum Input {
    Pointer,
    Touch(TouchSlot),
}

pub(in super::super) struct Drag {
    input: Input,
    position: Point<f64, Logical>,
    origin: WlSurface,
    source: Arc<dyn Source>,
    icon: Option<(WlSurface, Point<f64, Logical>)>,
    icon_output: Option<smithay::output::WeakOutput>,
    target: Option<(WlSurface, Point<f64, Logical>)>,
    generation: u64,
    toplevel: Option<ToplevelDrag>,
    attached: Option<u64>,
}

fn take_buffer_delta(surface: &WlSurface) -> Option<Point<i32, Logical>> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer_delta
            .take()
    })
}

impl super::super::WaylandServer {
    /// Active pointer data-drag state when no window move/resize interaction is active:
    /// current logical pointer position and drag generation.
    pub fn pointer_data_drag(&self) -> Option<(Point<f64, Logical>, u64)> {
        let drag = self.state.data_device.drag.as_ref()?;
        (matches!(drag.input, Input::Pointer) && self.state.interaction.is_none())
            .then_some((drag.position, drag.generation))
    }
}

impl State {
    pub(in super::super) fn drag_window_grabbed(&self, id: &super::super::WindowId) -> bool {
        self.data_device
            .drag
            .as_ref()
            .and_then(|drag| self.surface_owner(&drag.origin))
            .is_some_and(|owner| owner.window() == Some(id))
    }

    pub(in super::super) fn drag_icon(&self) -> Option<(&WlSurface, Point<f64, Logical>, u64)> {
        let drag = self.data_device.drag.as_ref()?;
        let (surface, offset) = drag.icon.as_ref()?;
        surface
            .is_alive()
            .then(|| (surface, drag.position + *offset, drag.generation))
    }

    pub(in super::super) fn drag_icon_origin(
        &self,
        surface: &ObjectId,
    ) -> Option<Point<f64, Logical>> {
        self.drag_icon()
            .filter(|(icon, _, _)| icon.id() == *surface)
            .map(|(_, origin, _)| origin)
    }

    fn end_drag(&mut self) {
        if self.dnd_interaction().is_some() {
            self.finish_interaction();
        }
        if let Some(drag) = self.data_device.drag.take() {
            self.placement_update = true;
            if let Some((icon, _)) = drag.icon {
                self.clear_output_tree(&icon.id());
            }
            if matches!(drag.input, Input::Pointer) {
                self.set_cursor_image(CursorImage::Named(
                    smithay::input::pointer::CursorIcon::Default,
                ));
            }
            self.output_update = true;
        }
    }

    pub(in super::super) fn pointer_drag_active(&self) -> bool {
        matches!(
            self.data_device.drag.as_ref().map(|drag| drag.input),
            Some(Input::Pointer)
        )
    }

    pub(in super::super) fn touch_drag_slot(&self) -> Option<TouchSlot> {
        match self.data_device.drag.as_ref()?.input {
            Input::Touch(slot) => Some(slot),
            Input::Pointer => None,
        }
    }

    pub(in super::super) fn drag_belongs_to_output(
        &self,
        identity: &smithay::output::WeakOutput,
    ) -> bool {
        let Some(drag) = self.data_device.drag.as_ref() else {
            return false;
        };
        let output = self
            .surface_owner(&drag.origin)
            .and_then(|owner| self.scene_owner_output(&owner))
            .or_else(|| {
                self.outputs
                    .iter()
                    .find(|output| output.configuration.bounds().contains(drag.position))
                    .or_else(|| self.outputs.focused())
            });
        output.is_some_and(|output| output.output == *identity)
    }

    pub(in super::super) fn cancel_output_drag(&mut self, identity: &smithay::output::WeakOutput) {
        if self.drag_belongs_to_output(identity) {
            self.cancel_drag();
        }
    }

    pub(in super::super) fn cancel_drag(&mut self) {
        let Some(drag) = &self.data_device.drag else {
            return;
        };
        if matches!(drag.input, Input::Touch(_)) {
            self.touch_handle().unwrap().unset_grab(self);
            return;
        }
        let pointer = self.pointer.clone();
        let time = InputTime::now();
        // Retire the destination before releasing held input.
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location: pointer.current_location(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        self.release_pointer_buttons(time);
    }

    pub(in super::super) fn refresh_drag(&mut self) {
        if self.data_device.drag.is_none() && self.data_device.toplevel_drag.is_none() {
            return;
        }
        if self
            .data_device
            .drag
            .as_ref()
            .is_some_and(|drag| !drag.source.alive())
        {
            self.cancel_drag();
        }
        self.refresh_toplevel_drag();
        if self
            .data_device
            .drag
            .as_ref()
            .and_then(|drag| drag.icon.as_ref())
            .is_some_and(|(surface, _)| !surface.is_alive())
        {
            let (surface, _) = self.data_device.drag.as_mut().unwrap().icon.take().unwrap();
            self.clear_output_tree(&surface.id());
            self.output_update = true;
        }
        if let Some(drag) = &self.data_device.drag
            && matches!(drag.input, Input::Touch(_))
        {
            self.drag_motion(drag.position, InputTime::now(), false);
        }
    }

    pub(in super::super) fn drag_motion(
        &mut self,
        location: Point<f64, Logical>,
        time: InputTime,
        moved: bool,
    ) {
        self.data_device.drag.as_mut().unwrap().position = location;
        self.refresh_toplevel_drag();
        if self.dnd_interaction().is_some() {
            self.interaction_motion(location);
        }
        let attachment = self
            .data_device
            .drag
            .as_ref()
            .unwrap()
            .toplevel
            .as_ref()
            .and_then(ToplevelDrag::attachment);
        let excluded = attachment.as_ref().and_then(|attachment| {
            self.windows
                .get(&attachment.toplevel.wl_surface().id())
                .map(|window| &window.id)
        });
        let focus = self
            .surface_under_excluding(location, excluded)
            .filter(|hit| {
                self.surface_owner(&hit.surface)
                    .is_some_and(|owner| match owner {
                        super::super::scene::SceneOwner::Window(window) => {
                            self.windows[&window.surface].native().is_some()
                        }
                        super::super::scene::SceneOwner::Layer(_) => true,
                    })
            })
            .map(|hit| {
                let origin = hit.transform().input_origin(location);
                (hit.surface, origin)
            });
        let previous = &self.data_device.drag.as_ref().unwrap().target;
        if moved || previous != &focus {
            self.data_device.drag.as_mut().unwrap().target = focus.clone();
            let drag = self.data_device.drag.as_mut().unwrap();
            drag.position = location;
            match drag.input {
                Input::Pointer => {
                    let pointer = self.pointer.clone();
                    pointer.motion(
                        self,
                        focus,
                        &MotionEvent {
                            location,
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    pointer.frame(self);
                }
                Input::Touch(slot) => {
                    let touch = self.touch_handle().unwrap();
                    touch.motion(
                        self,
                        focus,
                        &TouchMotion {
                            slot,
                            location,
                            time,
                        },
                    );
                    touch.frame(self);
                }
            }
        }
        self.refresh_drag_icon_output();
        self.refresh_drag_icon_preferences(false);
        if moved && self.drag_icon().is_some() {
            self.output_update = true;
        }
        if moved && self.touch_drag_slot().is_some() && self.dnd_interaction().is_some() {
            self.refresh_pointer(time);
        }
    }

    pub(super) fn refresh_toplevel_drag(&mut self) {
        let attachment = self
            .data_device
            .drag
            .as_ref()
            .and_then(|drag| drag.toplevel.as_ref())
            .and_then(ToplevelDrag::attachment);
        if let Some((window, sequence)) = self.dnd_interaction()
            && (!self.interaction_valid()
                || attachment.as_ref().is_none_or(|a| {
                    a.sequence != sequence || a.toplevel.wl_surface().id() != window.surface
                }))
        {
            self.finish_interaction();
        }
        let Some(attachment) = attachment else {
            return;
        };
        let Some(window) = self
            .windows
            .get(&attachment.toplevel.wl_surface().id())
            .filter(|window| window.mapped && window.native() == Some(&attachment.toplevel))
        else {
            return;
        };
        if window.is_changing_mode() {
            return;
        }
        let id = window.id.clone();
        let drag = self.data_device.drag.as_mut().unwrap();
        if drag.attached == Some(attachment.sequence) {
            return;
        }
        drag.attached = Some(attachment.sequence);
        let location = drag.position;
        self.begin_dnd_interaction(&id, attachment.sequence, location, attachment.offset);
    }

    pub(in super::super) fn is_drag_icon_tree(&self, surface: &WlSurface) -> bool {
        let Some((icon, _, _)) = self.drag_icon() else {
            return false;
        };
        super::root_surface(surface) == *icon
    }

    pub(in super::super) fn drag_icon_output(&self) -> Option<&super::super::output::SceneOutput> {
        let drag = self.data_device.drag.as_ref()?;
        self.outputs
            .iter()
            .find(|output| output.configuration.bounds().contains(drag.position))
            .or_else(|| self.outputs.focused())
    }

    pub(in super::super) fn drag_attached_toplevel_output(
        &self,
        surface_id: &ObjectId,
    ) -> Option<smithay::output::Output> {
        let drag = self.data_device.drag.as_ref()?;
        let attachment = drag.toplevel.as_ref().and_then(ToplevelDrag::attachment)?;
        (attachment.toplevel.wl_surface().id() == *surface_id)
            .then(|| {
                self.outputs
                    .iter()
                    .find(|output| output.configuration.bounds().contains(drag.position))
                    .map(|output| output.output.clone())
            })
            .flatten()
    }

    fn refresh_drag_icon_preferences(&mut self, force: bool) {
        let Some((surface, _, _)) = self.drag_icon() else {
            return;
        };
        let surface = surface.clone();
        let current = self
            .drag_icon_output()
            .map(|output| output.output.downgrade());
        let previous = &self.data_device.drag.as_ref().unwrap().icon_output;
        if force || previous != &current {
            self.data_device.drag.as_mut().unwrap().icon_output = current;
            self.refresh_surface_tree_preferences(&surface);
        }
    }

    pub(in super::super) fn refresh_drag_icon_output(&mut self) {
        if let Some((surface, _, _)) = self.drag_icon() {
            let surface = surface.clone();
            self.refresh_output_tree(&surface);
        }
    }

    pub(in super::super) fn drag_icon_commit(&mut self, surface: &WlSurface) {
        if get_role(surface) != Some(DND_ICON_ROLE) {
            return;
        }
        if let Some(delta) = take_buffer_delta(surface)
            && let Some(drag) = &mut self.data_device.drag
            && let Some((icon, offset)) = &mut drag.icon
            && icon == surface
        {
            *offset += delta.to_f64();
        }
    }
}

impl WaylandDndGrabHandler for State {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        kind: GrabType,
    ) {
        let toplevel = (&source as &dyn Any)
            .downcast_ref::<smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource>()
            .and_then(ToplevelDrag::from_source);
        let (input, location, origin, grab) = match kind {
            GrabType::Pointer => {
                let mut start = self
                    .pointer
                    .grab_start_data()
                    .expect("authorized pointer drag");
                let origin = super::root_surface(&start.focus.as_ref().unwrap().0);
                start.focus = if toplevel.is_some() {
                    None
                } else {
                    Some((origin.clone(), self.surface_origin(&origin).unwrap()))
                };
                let grab = DnDGrab::new_pointer(&self.data_device.display, start, source, seat);
                (
                    Input::Pointer,
                    self.pointer.current_location(),
                    origin,
                    grab,
                )
            }
            GrabType::Touch => {
                let (slot, location, touch_surface) =
                    self.touch_action(serial).expect("authorized touch drag");
                let origin = super::root_surface(&touch_surface);
                let start = TouchStart {
                    focus: toplevel
                        .is_none()
                        .then(|| (origin.clone(), self.surface_origin(&origin).unwrap())),
                    slot,
                    location,
                };
                let grab = DnDGrab::new_touch(&self.data_device.display, start, source, seat);
                self.cancel_touch_delivery();
                (Input::Touch(slot), location, origin, grab)
            }
        };
        self.move_drop = None;
        self.key_filter.cancel_press();
        self.data_device.next_drag += 1;
        self.data_device.drag = Some(Drag {
            input,
            position: location,
            origin,
            source: grab.source(),
            icon: icon.map(|surface| {
                let offset =
                    take_buffer_delta(&surface).map_or_else(|| (0., 0.).into(), |delta| delta.to_f64());
                (surface, offset)
            }),
            icon_output: None,
            target: None,
            generation: self.data_device.next_drag,
            toplevel,
            attached: None,
        });
        self.refresh_drag_icon_preferences(true);
        match input {
            Input::Pointer => {
                self.pointer
                    .clone()
                    .set_grab(self, grab, serial, Focus::Clear);
                self.set_cursor_image(CursorImage::Named(
                    smithay::input::pointer::CursorIcon::Grabbing,
                ));
            }
            Input::Touch(_) => self.touch_handle().unwrap().set_grab(self, grab, serial),
        }
        self.drag_motion(location, InputTime::now(), false);
        self.output_update = true;
    }
}

impl DndGrabHandler for State {
    fn allow_unaccepted_drop(&mut self, _: &Seat<Self>, _: Point<f64, Logical>) -> bool {
        self.dnd_interaction().is_some() && self.interaction_valid()
    }

    fn dropped(
        &mut self,
        _: Option<DndTarget<'_, Self>>,
        validated: bool,
        _: Seat<Self>,
        location: Point<f64, Logical>,
    ) {
        if !validated && self.pointer_drag_active() {
            self.record_dnd_tiled_move_drop(location);
        }
        self.end_drag();
    }
    fn cancelled(&mut self, _: Seat<Self>, _: Point<f64, Logical>) {
        if self.dnd_interaction().is_some() && self.interaction_valid() {
            self.cancel_window_interaction(InputTime::now());
        }
        self.end_drag();
    }
}
