use smithay::{
    backend::input::InputTime,
    input::pointer::{
        GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
        GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent,
    },
    reexports::input::Device,
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::pointer_gestures::PointerGesturesState,
};

use super::{InputActivity, State, WaylandServer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Default)]
pub(super) struct Gestures {
    manager: Option<PointerGesturesState>,
    active: Option<Kind>,
    pub device: Option<Device>,
}

impl WaylandServer {
    /// Publish standard pointer-gestures v3 only on a backend that supplies
    /// swipe, pinch and hold events. No additional seat capability is required.
    pub fn enable_pointer_gestures(&mut self) {
        assert!(self.state.pointer_gestures.manager.is_none());
        self.state.pointer_gestures.manager =
            Some(PointerGesturesState::new::<State>(&self.display.handle()));
    }
}

impl State {
    pub(super) fn gesture_begin(&mut self, kind: Kind, fingers: u32, time: InputTime) -> bool {
        if self.input_activity != InputActivity::Enabled {
            return false;
        }
        self.notify_activity();
        self.refresh_pointer(time);
        self.cancel_gesture(time);
        if self.pointer_gestures.manager.is_none()
            || !self.pointer_present
            || self.pointer.current_focus().is_none()
        {
            return false;
        }
        self.pointer_gestures.active = Some(kind);
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        match kind {
            Kind::Swipe => pointer.gesture_swipe_begin(
                self,
                &GestureSwipeBeginEvent {
                    serial,
                    time,
                    fingers,
                },
            ),
            Kind::Pinch => pointer.gesture_pinch_begin(
                self,
                &GesturePinchBeginEvent {
                    serial,
                    time,
                    fingers,
                },
            ),
            Kind::Hold => pointer.gesture_hold_begin(
                self,
                &GestureHoldBeginEvent {
                    serial,
                    time,
                    fingers,
                },
            ),
        }
        true
    }

    pub(super) fn gesture_swipe_update(&mut self, delta: Point<f64, Logical>, time: InputTime) {
        if self.input_activity != InputActivity::Enabled
            || self.pointer_gestures.active != Some(Kind::Swipe)
        {
            return;
        }
        self.notify_activity();
        let pointer = self.pointer.clone();
        pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta });
    }

    pub(super) fn gesture_pinch_update(
        &mut self,
        delta: Point<f64, Logical>,
        scale: f64,
        rotation: f64,
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled
            || self.pointer_gestures.active != Some(Kind::Pinch)
        {
            return;
        }
        self.notify_activity();
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_update(
            self,
            &GesturePinchUpdateEvent {
                time,
                delta,
                scale,
                rotation,
            },
        );
    }

    pub(super) fn gesture_end(&mut self, kind: Kind, cancelled: bool, time: InputTime) {
        if self.input_activity != InputActivity::Enabled
            || self.pointer_gestures.active != Some(kind)
        {
            return;
        }
        self.notify_activity();
        self.finish_gesture(cancelled, time);
    }

    pub(super) fn cancel_gesture(&mut self, time: InputTime) {
        self.finish_gesture(true, time);
    }

    fn finish_gesture(&mut self, cancelled: bool, time: InputTime) {
        self.pointer_gestures.device = None;
        let Some(kind) = self.pointer_gestures.active.take() else {
            return;
        };
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        match kind {
            Kind::Swipe => pointer.gesture_swipe_end(
                self,
                &GestureSwipeEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            ),
            Kind::Pinch => pointer.gesture_pinch_end(
                self,
                &GesturePinchEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            ),
            Kind::Hold => pointer.gesture_hold_end(
                self,
                &GestureHoldEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            ),
        }
    }
}
