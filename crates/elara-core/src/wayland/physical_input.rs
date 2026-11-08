use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, ButtonState, Event, GestureBeginEvent, GestureEndEvent,
            GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputEvent, InputTime, KeyState,
            KeyboardKeyEvent, PointerButtonEvent, PointerMotionEvent,
        },
        libinput::LibinputInputBackend,
    },
    input::pointer::RelativeMotionEvent,
    utils::{Logical, Physical, Point},
};

use super::{InputActivity, WaylandServer, pointer::axis_frame, pointer_gestures::Kind};

impl WaylandServer {
    /// Route authorized physical input through the same keyboard, pointer and
    /// grab paths as nested input. Seat-wide counts merge duplicate physical
    /// presses, so removing one held device cannot release another's input.
    /// The owner supplies click-focus policy, invoked before the first button
    /// press, and drains its queued keyboard commands after this call.
    pub fn handle_libinput_event<F>(
        &mut self,
        event: &InputEvent<LibinputInputBackend>,
        before_press: F,
    ) where
        F: FnOnce(&mut Self),
    {
        if self.state.input_activity != InputActivity::Enabled {
            return;
        }
        if matches!(
            event,
            InputEvent::Keyboard { .. }
                | InputEvent::PointerMotion { .. }
                | InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerButton { .. }
                | InputEvent::PointerAxis { .. }
                | InputEvent::GestureSwipeBegin { .. }
                | InputEvent::GestureSwipeUpdate { .. }
                | InputEvent::GestureSwipeEnd { .. }
                | InputEvent::GesturePinchBegin { .. }
                | InputEvent::GesturePinchUpdate { .. }
                | InputEvent::GesturePinchEnd { .. }
                | InputEvent::GestureHoldBegin { .. }
                | InputEvent::GestureHoldEnd { .. }
        ) {
            self.state.notify_activity();
        }
        match event {
            InputEvent::DeviceRemoved { device } => {
                if self.state.pointer_gestures.device.as_ref() == Some(device) {
                    self.state.cancel_gesture(InputTime::now());
                }
            }
            InputEvent::Keyboard { event } => {
                if matches!(
                    (event.state(), event.count()),
                    (KeyState::Pressed, 1) | (KeyState::Released, 0)
                ) {
                    self.keyboard_key(event.key_code(), event.state(), event.time());
                }
            }
            InputEvent::PointerMotion { event } => {
                let delta = event.delta();
                self.physical_pointer_motion(
                    self.state.pointer.current_location() + delta,
                    event.time(),
                );
                self.pointer_relative_motion(RelativeMotionEvent {
                    delta,
                    delta_unaccel: event.delta_unaccel(),
                    time: event.time(),
                });
            }
            InputEvent::PointerMotionAbsolute { event } => {
                if let Some(output) = self.output_configuration() {
                    let position = Point::<f64, Physical>::from((
                        event.x_transformed(output.size.w),
                        event.y_transformed(output.size.h),
                    ))
                    .to_logical(output.scale)
                        + output.location.to_f64();
                    self.physical_pointer_motion(position, event.time());
                }
            }
            InputEvent::PointerButton { event } => {
                if matches!(
                    (event.state(), event.seat_button_count()),
                    (ButtonState::Pressed, 1) | (ButtonState::Released, 0)
                ) {
                    if !self.state.pointer_present {
                        self.physical_pointer_motion(
                            self.state.pointer.current_location(),
                            event.time(),
                        );
                    }
                    if event.state() == ButtonState::Pressed && self.state.pointer_present {
                        before_press(self);
                    }
                    self.pointer_button(event.button_code(), event.state(), event.time());
                }
            }
            InputEvent::PointerAxis { event } => {
                if !self.state.pointer_present {
                    self.physical_pointer_motion(
                        self.state.pointer.current_location(),
                        event.time(),
                    );
                }
                self.pointer_axis(axis_frame::<LibinputInputBackend>(event))
            }
            InputEvent::GestureSwipeBegin { event } => {
                if self
                    .state
                    .gesture_begin(Kind::Swipe, event.fingers(), event.time())
                {
                    self.state.pointer_gestures.device = Some(event.device());
                }
            }
            InputEvent::GesturePinchBegin { event } => {
                if self
                    .state
                    .gesture_begin(Kind::Pinch, event.fingers(), event.time())
                {
                    self.state.pointer_gestures.device = Some(event.device());
                }
            }
            InputEvent::GestureHoldBegin { event } => {
                if self
                    .state
                    .gesture_begin(Kind::Hold, event.fingers(), event.time())
                {
                    self.state.pointer_gestures.device = Some(event.device());
                }
            }
            InputEvent::GestureSwipeUpdate { event }
                if self.state.pointer_gestures.device.as_ref() == Some(&event.device()) =>
            {
                self.state.gesture_swipe_update(event.delta(), event.time());
            }
            InputEvent::GesturePinchUpdate { event }
                if self.state.pointer_gestures.device.as_ref() == Some(&event.device()) =>
            {
                self.state.gesture_pinch_update(
                    event.delta(),
                    event.scale(),
                    event.rotation(),
                    event.time(),
                );
            }
            InputEvent::GestureSwipeEnd { event }
                if self.state.pointer_gestures.device.as_ref() == Some(&event.device()) =>
            {
                self.state
                    .gesture_end(Kind::Swipe, event.cancelled(), event.time());
            }
            InputEvent::GesturePinchEnd { event }
                if self.state.pointer_gestures.device.as_ref() == Some(&event.device()) =>
            {
                self.state
                    .gesture_end(Kind::Pinch, event.cancelled(), event.time());
            }
            InputEvent::GestureHoldEnd { event }
                if self.state.pointer_gestures.device.as_ref() == Some(&event.device()) =>
            {
                self.state
                    .gesture_end(Kind::Hold, event.cancelled(), event.time());
            }
            _ => {}
        }
    }

    /// Re-enter the current physical pointer position after seat activation.
    pub fn refresh_physical_pointer(&mut self, time: InputTime) {
        self.physical_pointer_motion(self.state.pointer.current_location(), time);
    }

    fn physical_pointer_motion(&mut self, location: Point<f64, Logical>, time: InputTime) {
        let Some(output) = self.output_configuration() else {
            return;
        };
        let bounds = output.bounds();
        // Logical output bounds are half-open, including fractional scaling.
        let right = (bounds.loc.x + bounds.size.w).next_down();
        let bottom = (bounds.loc.y + bounds.size.h).next_down();
        self.pointer_motion(
            (
                location.x.clamp(bounds.loc.x, right),
                location.y.clamp(bounds.loc.y, bottom),
            )
                .into(),
            time,
        );
    }
}
