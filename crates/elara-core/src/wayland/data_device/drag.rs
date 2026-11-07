use super::super::{CursorImage, ObjectId, Resource, State, WlSurface};
use smithay::{
    backend::input::InputTime,
    input::{
        Seat,
        dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source},
        pointer::{Focus, MotionEvent},
    },
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
    wayland::{
        compositor::{SurfaceAttributes, get_role, with_states},
        selection::data_device::{DND_ICON_ROLE, WaylandDndGrabHandler},
    },
};
use std::sync::Arc;

pub(in super::super) struct Drag {
    origin: WlSurface,
    source: Arc<dyn Source>,
    icon: Option<(WlSurface, Point<f64, Logical>)>,
    target: Option<(WlSurface, Point<f64, Logical>)>,
    generation: u64,
}

impl State {
    pub(in super::super) fn drag_icon(&self) -> Option<(&WlSurface, Point<f64, Logical>, u64)> {
        let drag = self.data_device.drag.as_ref()?;
        let (surface, offset) = drag.icon.as_ref()?;
        surface.is_alive().then(|| {
            (
                surface,
                self.pointer.current_location() + *offset,
                drag.generation,
            )
        })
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
        if let Some(drag) = self.data_device.drag.take() {
            self.placement_update = true;
            if let Some((icon, _)) = drag.icon {
                self.clear_output_tree(&icon.id());
            }
            self.set_cursor_image(CursorImage::Named(
                smithay::input::pointer::CursorIcon::Default,
            ));
            self.output_update = true;
        }
    }

    pub(in super::super) fn cancel_drag(&mut self) {
        if self.data_device.drag.is_none() {
            return;
        }
        let pointer = self.pointer.clone();
        let time = InputTime::now();
        // Clear the pending destination before restoring the default grab, so
        // synthetic releases cannot reach a client that never received a press.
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
        pointer.release_buttons(self, SERIAL_COUNTER.next_serial(), time);
    }

    pub(in super::super) fn refresh_drag(&mut self) {
        if self.data_device.drag.as_ref().is_some_and(|drag| {
            !drag.source.alive()
                || self.surface_origin(&drag.origin).is_none()
                || drag
                    .target
                    .as_ref()
                    .is_some_and(|(surface, _)| self.surface_origin(surface).is_none())
        }) {
            self.cancel_drag();
        }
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
    }

    pub(in super::super) fn drag_motion(
        &mut self,
        location: Point<f64, Logical>,
        time: InputTime,
        moved: bool,
    ) {
        let focus = self
            .window_under(location)
            .filter(|hit| self.windows[&hit.window.surface].native().is_some())
            .map(|hit| (self.surfaces[&hit.surface].clone(), location - hit.position));
        let previous = &self.data_device.drag.as_ref().unwrap().target;
        if moved || previous != &focus {
            self.data_device.drag.as_mut().unwrap().target = focus.clone();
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
        self.refresh_drag_icon_output();
        if moved && self.drag_icon().is_some() {
            self.output_update = true;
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
        let delta = with_states(surface, |states| {
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer_delta
                .take()
        });
        if let Some(delta) = delta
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
        assert_eq!(kind, GrabType::Pointer);
        let pointer = self.pointer.clone();
        let start = pointer
            .grab_start_data()
            .expect("authorized implicit pointer grab");
        let origin = start.focus.as_ref().unwrap().0.clone();
        let grab = DnDGrab::new_pointer(&self.data_device.display, start, source, seat);
        self.data_device.next_drag += 1;
        self.data_device.drag = Some(Drag {
            origin,
            source: grab.source(),
            icon: icon.map(|surface| (surface, (0.0, 0.0).into())),
            target: None,
            generation: self.data_device.next_drag,
        });
        pointer.set_grab(self, grab, serial, Focus::Clear);
        self.set_cursor_image(CursorImage::Named(
            smithay::input::pointer::CursorIcon::Grabbing,
        ));
        self.drag_motion(pointer.current_location(), InputTime::now(), false);
        self.output_update = true;
    }
}

impl DndGrabHandler for State {
    fn dropped(
        &mut self,
        _: Option<DndTarget<'_, Self>>,
        _: bool,
        _: Seat<Self>,
        _: Point<f64, Logical>,
    ) {
        self.end_drag();
    }
    fn cancelled(&mut self, _: Seat<Self>, _: Point<f64, Logical>) {
        self.end_drag();
    }
}
