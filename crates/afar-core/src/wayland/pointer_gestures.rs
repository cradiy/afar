use std::collections::VecDeque;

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

const SWIPE_AXIS_LOCK_DISTANCE: f64 = 16.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchpadGestureConfig {
    pub enabled: bool,
    pub swipe_fingers: u32,
    pub swipe_threshold: u32,
    pub natural: bool,
}

impl Default for TouchpadGestureConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            swipe_fingers: 3,
            swipe_threshold: 120,
            natural: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwipeAxis {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompositorGestureEvent {
    SwipeBegin {
        fingers: u32,
    },
    SwipeUpdate {
        dx: f64,
        dy: f64,
        total_dx: f64,
        total_dy: f64,
        axis: Option<SwipeAxis>,
    },
    SwipeEnd {
        cancelled: bool,
        total_dx: f64,
        total_dy: f64,
        axis: Option<SwipeAxis>,
    },
}

#[derive(Default)]
struct CompositorSwipe {
    total_dx: f64,
    total_dy: f64,
    axis: Option<SwipeAxis>,
}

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
    config: TouchpadGestureConfig,
    compositor_swipe: Option<CompositorSwipe>,
    events: VecDeque<CompositorGestureEvent>,
}

impl WaylandServer {
    /// Publish standard pointer-gestures v3 only on a backend that supplies
    /// swipe, pinch and hold events. No additional seat capability is required.
    pub fn enable_pointer_gestures(&mut self) {
        assert!(self.state.pointer_gestures.manager.is_none());
        self.state.pointer_gestures.manager =
            Some(PointerGesturesState::new::<State>(&self.display.handle()));
    }

    pub fn set_touchpad_gestures(&mut self, config: TouchpadGestureConfig) {
        let cancel_swipe = self.state.pointer_gestures.compositor_swipe.is_some()
            && (!config.enabled
                || config.swipe_fingers != self.state.pointer_gestures.config.swipe_fingers);
        self.state.pointer_gestures.config = config;
        if cancel_swipe {
            self.state.cancel_gesture(InputTime::now());
        }
    }

    pub fn touchpad_gestures(&self) -> TouchpadGestureConfig {
        self.state.pointer_gestures.config
    }

    pub fn take_compositor_gestures(&mut self) -> Vec<CompositorGestureEvent> {
        self.state.pointer_gestures.events.drain(..).collect()
    }

    pub fn gesture_swipe_begin(&mut self, fingers: u32, time: InputTime) -> bool {
        self.state.gesture_begin(Kind::Swipe, fingers, time)
    }

    pub fn gesture_swipe_update(&mut self, delta: Point<f64, Logical>, time: InputTime) {
        self.state.gesture_swipe_update(delta, time);
    }

    pub fn gesture_swipe_end(&mut self, cancelled: bool, time: InputTime) {
        self.state.gesture_end(Kind::Swipe, cancelled, time);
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
        let focus = self.keyboard.current_focus();
        if kind == Kind::Swipe
            && self.pointer_gestures.config.enabled
            && fingers == self.pointer_gestures.config.swipe_fingers
            && !self.session_lock.active()
            && !self.shortcuts_inhibited(focus.as_ref())
            && self.interaction.is_none()
            && !self.pointer.is_grabbed()
        {
            self.pointer_gestures.compositor_swipe = Some(CompositorSwipe::default());
            self.pointer_gestures
                .events
                .push_back(CompositorGestureEvent::SwipeBegin { fingers });
            return true;
        }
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
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        if self.pointer_gestures.compositor_swipe.is_some() {
            self.notify_activity();
            let swipe = self.pointer_gestures.compositor_swipe.as_mut().unwrap();
            swipe.total_dx += delta.x;
            swipe.total_dy += delta.y;
            if swipe.axis.is_none()
                && swipe.total_dx.hypot(swipe.total_dy) >= SWIPE_AXIS_LOCK_DISTANCE
            {
                swipe.axis = Some(if swipe.total_dx.abs() >= swipe.total_dy.abs() {
                    SwipeAxis::Horizontal
                } else {
                    SwipeAxis::Vertical
                });
            }
            let event = CompositorGestureEvent::SwipeUpdate {
                dx: delta.x,
                dy: delta.y,
                total_dx: swipe.total_dx,
                total_dy: swipe.total_dy,
                axis: swipe.axis,
            };
            self.pointer_gestures.events.push_back(event);
            return;
        }
        if self.pointer_gestures.active != Some(Kind::Swipe) {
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
            || (self.pointer_gestures.active != Some(kind)
                && !(kind == Kind::Swipe && self.pointer_gestures.compositor_swipe.is_some()))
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
        if let Some(swipe) = self.pointer_gestures.compositor_swipe.take() {
            self.pointer_gestures
                .events
                .push_back(CompositorGestureEvent::SwipeEnd {
                    cancelled,
                    total_dx: swipe.total_dx,
                    total_dy: swipe.total_dy,
                    axis: swipe.axis,
                });
            return;
        }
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
