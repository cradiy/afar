use std::collections::HashMap;

use smithay::{
    backend::input::{InputTime, TouchSlot},
    input::touch::{DownEvent, MotionEvent, TouchHandle, UpEvent},
    reexports::input::Device,
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
};

use super::{InputActivity, Resource, State, WaylandServer, WlSurface};

pub(super) struct Contact {
    pub device: Option<Device>,
    serial: Serial,
    location: Point<f64, Logical>,
}

struct Target {
    surface: WlSurface,
    transform: super::scene::SurfaceTransform,
}

#[derive(Default)]
pub(super) struct Touch {
    handle: Option<TouchHandle<State>>,
    pub devices: Vec<Device>,
    pub contacts: HashMap<TouchSlot, Contact>,
    target: Option<Target>,
    pending: bool,
}

impl WaylandServer {
    /// Whether a client touch sequence or compositor window/data grab owns input.
    /// Consumed contacts remain suppressed after their grab ends.
    pub fn touch_grabbed(&self) -> bool {
        self.state.touch_grabbed()
    }
}

impl State {
    pub(super) fn cancel_output_touch(&mut self, identity: &smithay::output::WeakOutput) {
        let delivered = self
            .touch
            .target
            .as_ref()
            .and_then(|target| self.surface_owner(&target.surface))
            .and_then(|owner| self.scene_owner_output(&owner))
            .is_some_and(|output| output.output == *identity);
        let operation = self.interaction_touch_slot().is_some()
            && self
                .interaction
                .as_ref()
                .and_then(|interaction| self.window(&interaction.window))
                .and_then(|window| self.window_output(window))
                .is_some_and(|output| output.output == *identity);
        let drag = self.touch_drag_slot().is_some() && self.drag_belongs_to_output(identity);
        if delivered || operation || drag {
            self.cancel_touch();
        }
    }

    pub(super) fn touch_window_grabbed(&self, id: &super::WindowId) -> bool {
        !self.touch.contacts.is_empty()
            && self
                .touch
                .target
                .as_ref()
                .and_then(|target| self.surface_owner(&target.surface))
                .is_some_and(|owner| owner.window() == Some(id))
    }

    pub(super) fn touch_grabbed(&self) -> bool {
        (self.touch.target.is_some() && !self.touch.contacts.is_empty())
            || self.interaction_touch_slot().is_some()
            || self.touch_drag_slot().is_some()
    }

    pub(super) fn touch_handle(&self) -> Option<TouchHandle<Self>> {
        self.touch.handle.clone()
    }

    pub(super) fn set_touch_available(&mut self, available: bool) {
        if available == self.touch.handle.is_some() {
            return;
        }
        if available {
            self.touch.handle = Some(self.seat.add_touch());
        } else {
            self.cancel_touch();
            self.touch.handle = None;
            self.seat.remove_touch();
        }
    }

    pub(super) fn touch_focus(
        &self,
        location: Point<f64, Logical>,
    ) -> Option<super::scene::SurfaceHit> {
        self.outputs.focused()?;
        self.surface_under(location)
            .filter(|hit| self.popup_pointer_allowed(&hit.surface.id()))
    }

    pub(super) fn touch_down(
        &mut self,
        slot: TouchSlot,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.notify_activity();
        self.refresh_touch();
        let Some(touch) = self.touch.handle.clone() else {
            return;
        };
        if self.touch.contacts.is_empty() {
            if let Some(hit) = self.touch_focus(location) {
                self.focus_layer_input(&hit.surface);
            }
            self.touch.target = self.touch_focus(location).map(|hit| Target {
                transform: hit.transform(),
                surface: hit.surface,
            });
            if self.touch.target.is_none()
                && (self.popup_grab.is_some() || self.focus_grab_active())
            {
                self.dismiss_popup_grab();
                self.clear_focus_grab(true);
                self.refresh_pointer(time);
            }
        }
        let focus = self.touch.target.as_ref().map(|target| {
            (
                target.surface.clone(),
                target.transform.input_origin(location),
            )
        });
        let serial = SERIAL_COUNTER.next_serial();
        self.touch.contacts.insert(
            slot,
            Contact {
                device: None,
                serial,
                location,
            },
        );
        let Some((surface, _)) = &focus else {
            return;
        };
        self.input_serials.record(4, serial, surface.id());
        self.touch.pending = true;
        touch.down(
            self,
            focus,
            &DownEvent {
                slot,
                location,
                time,
                serial,
            },
        );
    }

    pub(super) fn touch_motion(
        &mut self,
        slot: TouchSlot,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.notify_activity();
        self.refresh_drag();
        self.refresh_touch();
        let Some(contact) = self.touch.contacts.get_mut(&slot) else {
            return;
        };
        contact.location = location;
        if self.touch_drag_slot() == Some(slot) {
            self.drag_motion(location, time, true);
            return;
        }
        if self.interaction_touch_slot() == Some(slot) {
            self.interaction_motion(location);
            self.refresh_pointer(time);
            return;
        }
        if self.touch.target.is_none() {
            return;
        }
        let transform = self.touch.target.as_ref().unwrap().transform;
        self.touch
            .handle
            .as_ref()
            .unwrap()
            .update_focus_origin(slot, transform.input_origin(location));
        self.touch.pending = true;
        self.touch.handle.clone().unwrap().motion(
            self,
            None,
            &MotionEvent {
                slot,
                location,
                time,
            },
        );
    }

    pub(super) fn touch_up(&mut self, slot: TouchSlot, time: InputTime) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.notify_activity();
        self.refresh_drag();
        self.refresh_touch();
        let grabbed = self.touch_grabbed();
        if self.touch.contacts.remove(&slot).is_none() {
            return;
        }
        if self.touch.contacts.is_empty() {
            self.placement_update |= grabbed;
        }
        if self.touch_drag_slot() == Some(slot) {
            self.touch_handle().unwrap().up(
                self,
                &UpEvent {
                    slot,
                    time,
                    serial: SERIAL_COUNTER.next_serial(),
                },
            );
            return;
        }
        if self.interaction_touch_slot() == Some(slot) {
            self.finish_interaction();
        }
        let Some(target) = &self.touch.target else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        self.input_serials.record(5, serial, target.surface.id());
        self.touch.pending = true;
        self.touch
            .handle
            .clone()
            .unwrap()
            .up(self, &UpEvent { slot, time, serial });
    }

    pub(super) fn touch_frame(&mut self) {
        if !std::mem::take(&mut self.touch.pending) {
            return;
        }
        self.touch.handle.clone().unwrap().frame(self);
        if self.touch.contacts.is_empty() {
            self.touch.target = None;
        }
    }

    pub(super) fn touch_action(
        &self,
        serial: Serial,
    ) -> Option<(TouchSlot, Point<f64, Logical>, WlSurface)> {
        let target = &self.touch.target.as_ref()?.surface;
        self.touch.contacts.iter().find_map(|(slot, contact)| {
            (contact.serial == serial).then(|| (*slot, contact.location, target.clone()))
        })
    }

    pub(super) fn refresh_touch(&mut self) {
        if self.interaction_touch_slot().is_some()
            && (!self.interaction_valid() || self.outputs.is_empty())
        {
            self.finish_interaction();
        }
        let Some(target) = &self.touch.target else {
            return;
        };
        let transform = self.surface_transform(&target.surface).filter(|_| {
            !self.outputs.is_empty() && self.popup_pointer_allowed(&target.surface.id())
        });
        let Some(transform) = transform else {
            self.cancel_touch();
            return;
        };
        if target.transform == transform {
            return;
        }
        self.touch.target.as_mut().unwrap().transform = transform;
        for (slot, contact) in &self.touch.contacts {
            self.touch
                .handle
                .as_ref()
                .unwrap()
                .update_focus_origin(*slot, transform.input_origin(contact.location));
        }
    }

    pub(super) fn cancel_touch_delivery(&mut self) {
        if self.touch.target.take().is_some() {
            self.touch.handle.clone().unwrap().cancel(self);
        }
        self.touch.pending = false;
    }

    pub(super) fn cancel_touch(&mut self) {
        let grabbed = self.touch_grabbed();
        if self.touch_drag_slot().is_some() {
            self.cancel_drag();
        }
        if self.interaction_touch_slot().is_some() {
            self.finish_interaction();
        }
        self.cancel_touch_delivery();
        self.touch.contacts.clear();
        self.placement_update |= grabbed;
    }
}
