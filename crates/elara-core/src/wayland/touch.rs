use std::collections::HashMap;

use smithay::{
    backend::input::{InputTime, TouchSlot},
    desktop::{WindowSurfaceType, utils::under_from_surface_tree},
    input::touch::{DownEvent, MotionEvent, TouchHandle, UpEvent},
    reexports::input::Device,
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
};

use super::{InputActivity, Resource, State, WlSurface};

pub(super) struct Contact {
    pub device: Option<Device>,
    serial: Serial,
}

struct Target {
    surface: WlSurface,
    origin: Point<f64, Logical>,
}

#[derive(Default)]
pub(super) struct Touch {
    handle: Option<TouchHandle<State>>,
    pub devices: Vec<Device>,
    pub contacts: HashMap<TouchSlot, Contact>,
    target: Option<Target>,
    pending: bool,
}

impl State {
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

    pub(super) fn touch_focus(&self, location: Point<f64, Logical>) -> Option<WlSurface> {
        self.output.as_ref()?;
        let surface = if self.session_lock.active() {
            let output = &self.output.as_ref().unwrap().configuration;
            under_from_surface_tree(
                self.lock_surface()?.wl_surface(),
                location - output.location.to_f64(),
                (0, 0),
                WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
            )
            .map(|(surface, _)| surface)
        } else {
            self.window_under(location)
                .map(|hit| self.surfaces[&hit.surface].clone())
        }?;
        self.popup_pointer_allowed(&surface.id()).then_some(surface)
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
            self.touch.target = self.touch_focus(location).map(|surface| Target {
                origin: self.surface_origin(&surface).unwrap(),
                surface,
            });
            if self.touch.target.is_none() && self.popup_grab.is_some() {
                self.dismiss_popup_grab();
                self.refresh_pointer(time);
            }
        }
        let focus = self
            .touch
            .target
            .as_ref()
            .map(|target| (target.surface.clone(), target.origin));
        let serial = SERIAL_COUNTER.next_serial();
        self.touch.contacts.insert(
            slot,
            Contact {
                device: None,
                serial,
            },
        );
        self.touch.pending = true;
        if let Some((surface, _)) = &focus {
            self.input_serials.record(4, serial, surface.id());
        }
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
        self.refresh_touch();
        if !self.touch.contacts.contains_key(&slot) {
            return;
        }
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
        self.refresh_touch();
        if self.touch.contacts.remove(&slot).is_none() {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(target) = &self.touch.target {
            self.input_serials.record(5, serial, target.surface.id());
        }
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

    pub(super) fn touch_surface_for_serial(&self, serial: Serial) -> Option<&WlSurface> {
        self.touch
            .contacts
            .values()
            .any(|contact| contact.serial == serial)
            .then_some(self.touch.target.as_ref().map(|target| &target.surface))
            .flatten()
    }

    pub(super) fn refresh_touch(&mut self) {
        let Some(target) = &self.touch.target else {
            return;
        };
        let origin = self
            .surface_origin(&target.surface)
            .filter(|_| self.output.is_some() && self.popup_pointer_allowed(&target.surface.id()));
        let Some(origin) = origin else {
            self.cancel_touch();
            return;
        };
        if target.origin == origin {
            return;
        }
        self.touch.target.as_mut().unwrap().origin = origin;
        for slot in self.touch.contacts.keys() {
            self.touch
                .handle
                .as_ref()
                .unwrap()
                .update_focus_origin(*slot, origin);
        }
    }

    pub(super) fn cancel_touch(&mut self) {
        if self.touch.contacts.is_empty() && !self.touch.pending {
            return;
        }
        self.touch.handle.clone().unwrap().cancel(self);
        self.touch.contacts.clear();
        self.touch.target = None;
        self.touch.pending = false;
    }
}
