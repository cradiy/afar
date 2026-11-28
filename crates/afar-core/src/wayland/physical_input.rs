use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, ButtonState, Event, GestureBeginEvent, GestureEndEvent,
            GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputEvent, InputTime, KeyState,
            KeyboardKeyEvent, PointerButtonEvent, PointerMotionEvent, ProximityState,
            TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent,
            TabletToolTipState,
        },
        libinput::LibinputInputBackend,
    },
    input::{pointer::RelativeMotionEvent, tablet::tool::AxisFrame},
    reexports::input::{DeviceCapability, event::touch::TouchEventSlot},
    utils::{Logical, Point},
};

use super::{InputActivity, WaylandServer, pointer::axis_frame_scaled, pointer_gestures::Kind};

impl WaylandServer {
    /// Route authorized physical input through the same keyboard, pointer and
    /// grab paths as nested input. Seat-wide counts merge duplicate physical
    /// presses, so removing one held device cannot release another's input.
    /// The owner supplies click-focus policy, invoked before the first button
    /// press. Return true when the owner consumed that press through its window
    /// interaction API. Touch-focus policy runs before the first contact of a sequence.
    /// The owner drains queued keyboard commands after this call.
    pub fn handle_libinput_event<F, T>(
        &mut self,
        event: &InputEvent<LibinputInputBackend>,
        before_press: F,
        before_touch: T,
    ) where
        F: FnOnce(&mut Self, u32, InputTime) -> bool,
        T: FnOnce(&mut Self, Point<f64, Logical>),
    {
        match event {
            InputEvent::DeviceAdded { device } => {
                if device.has_capability(DeviceCapability::Touch) {
                    self.state.touch.devices.push(device.clone());
                    self.state.set_touch_available(true);
                }
                if device.has_capability(DeviceCapability::Pointer) {
                    let touchpad = crate::backend::is_touchpad_device(device);
                    if let Some((_, existing)) = self
                        .state
                        .pointer_touchpads
                        .iter_mut()
                        .find(|(known, _)| known == device)
                    {
                        *existing = touchpad;
                    } else {
                        self.state.pointer_touchpads.push((device.clone(), touchpad));
                    }
                }
            }
            InputEvent::DeviceRemoved { device } => {
                self.state
                    .pointer_touchpads
                    .retain(|(known, _)| known != device);
                if self
                    .state
                    .touch
                    .contacts
                    .values()
                    .any(|source| source.device.as_ref() == Some(device))
                {
                    self.state.cancel_touch();
                }
                self.state.touch.devices.retain(|source| source != device);
                if self.state.touch.devices.is_empty() {
                    self.state.set_touch_available(false);
                }
            }
            _ => (),
        }
        match event {
            InputEvent::DeviceAdded { device } => {
                if let Err(error) = self.state.tablet_device_added(device) {
                    log::error!("Cannot publish tablet pad {:?}: {error}", device.name());
                }
            }
            InputEvent::DeviceRemoved { device } => self.state.tablet_device_removed(device),
            _ => (),
        }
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
                | InputEvent::Special(_)
                | InputEvent::TabletToolAxis { .. }
                | InputEvent::TabletToolProximity { .. }
                | InputEvent::TabletToolTip { .. }
                | InputEvent::TabletToolButton { .. }
                | InputEvent::TouchDown { .. }
                | InputEvent::TouchMotion { .. }
                | InputEvent::TouchUp { .. }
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
                    let position = output.absolute_location(
                        (
                            event.x_transformed(output.size.w),
                            event.y_transformed(output.size.h),
                        )
                            .into(),
                    );
                    self.pointer_motion(position, event.time());
                }
            }
            InputEvent::PointerButton { event } => {
                log::info!(target: "afar::interaction", "Physical pointer device={:?} button={:#x} state={:?} seat_button_count={}", event.device().name(), event.button_code(), event.state(), event.seat_button_count());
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
                    if event.state() == ButtonState::Pressed
                        && self.state.pointer_present
                        && before_press(self, event.button_code(), event.time())
                    {
                        return;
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
                let device = event.device();
                let touchpad = if let Some((_, cached)) = self
                    .state
                    .pointer_touchpads
                    .iter()
                    .find(|(known, _)| known == &device)
                {
                    *cached
                } else {
                    let cached = crate::backend::is_touchpad_device(&device);
                    self.state.pointer_touchpads.push((device.clone(), cached));
                    cached
                };
                let factor = self
                    .state
                    .input_configuration
                    .scroll_factor_for(device.name().as_ref(), touchpad);
                self.pointer_axis(axis_frame_scaled::<LibinputInputBackend>(event, factor))
            }
            InputEvent::Special(event) => self.state.pad_event(event),
            InputEvent::TabletToolProximity { event } => match event.state() {
                ProximityState::In => {
                    if let Some(output) = self.output_configuration() {
                        let location = output.absolute_location(
                            (
                                event.x_transformed(output.size.w),
                                event.y_transformed(output.size.h),
                            )
                                .into(),
                        );
                        let descriptor = self
                            .state
                            .native_tablet(&event.device())
                            .expect("libinput adds a tablet before proximity")
                            .clone();
                        self.state.tablet_proximity_in(
                            &descriptor,
                            &event.tool(),
                            location,
                            tablet_axes(event),
                            event.time(),
                        );
                    }
                }
                ProximityState::Out => self.state.tablet_proximity_out(&event.tool(), event.time()),
            },
            InputEvent::TabletToolAxis { event } => {
                if let Some(output) = self.output_configuration() {
                    let location = output.absolute_location(
                        (
                            event.x_transformed(output.size.w),
                            event.y_transformed(output.size.h),
                        )
                            .into(),
                    );
                    self.state.tablet_motion(
                        &event.tool(),
                        location,
                        tablet_axes(event),
                        event.time(),
                    );
                }
            }
            InputEvent::TabletToolTip { event } => {
                if TabletToolTipEvent::<LibinputInputBackend>::tip_state(event)
                    == TabletToolTipState::Down
                    && let Some(output) = self.output_configuration()
                {
                    let location = output.absolute_location(
                        (
                            event.x_transformed(output.size.w),
                            event.y_transformed(output.size.h),
                        )
                            .into(),
                    );
                    self.state.tablet_motion(
                        &event.tool(),
                        location,
                        tablet_axes(event),
                        event.time(),
                    );
                    before_touch(self, location);
                }
                self.state.tablet_tip(
                    &event.tool(),
                    TabletToolTipEvent::<LibinputInputBackend>::tip_state(event)
                        == TabletToolTipState::Down,
                    event.time(),
                );
            }
            InputEvent::TabletToolButton { event } => self.state.tablet_button(
                &event.tool(),
                event.button(),
                TabletToolButtonEvent::<LibinputInputBackend>::button_state(event),
                event.time(),
            ),
            InputEvent::TouchDown { event } => {
                if let Some(output) = self.output_configuration() {
                    let location = output.absolute_location(
                        (
                            event.x_transformed(output.size.w),
                            event.y_transformed(output.size.h),
                        )
                            .into(),
                    );
                    self.state.refresh_touch();
                    if self.state.touch.contacts.is_empty()
                        && self.state.touch_focus(location).is_some()
                    {
                        before_touch(self, location);
                    }
                    let slot = Some(event.seat_slot()).into();
                    self.state.touch_down(slot, location, event.time());
                    if let Some(device) = self.state.touch.contacts.get_mut(&slot) {
                        device.device = Some(event.device());
                    }
                }
            }
            InputEvent::TouchMotion { event } => {
                if let Some(output) = self.output_configuration() {
                    let location = output.absolute_location(
                        (
                            event.x_transformed(output.size.w),
                            event.y_transformed(output.size.h),
                        )
                            .into(),
                    );
                    self.state
                        .touch_motion(Some(event.seat_slot()).into(), location, event.time());
                }
            }
            InputEvent::TouchUp { event } => {
                self.state
                    .touch_up(Some(event.seat_slot()).into(), event.time());
            }
            InputEvent::TouchFrame { .. } => self.state.touch_frame(),
            InputEvent::TouchCancel { event } => {
                if self
                    .state
                    .touch
                    .contacts
                    .values()
                    .any(|device| device.device.as_ref() == Some(&event.device()))
                {
                    self.state.cancel_touch();
                }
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

    pub(super) fn physical_pointer_motion(
        &mut self,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        let Some(location) = self.state.outputs.clamp_input(location) else {
            return;
        };
        self.pointer_motion(location, time);
    }
}

fn tablet_axes(event: &impl TabletToolEvent<LibinputInputBackend>) -> AxisFrame {
    AxisFrame {
        pressure: event.pressure_has_changed().then(|| event.pressure()),
        distance: event.distance_has_changed().then(|| event.distance()),
        tilt: event.tilt_has_changed().then(|| event.tilt()),
        rotation: event.rotation_has_changed().then(|| event.rotation()),
        slider: event.slider_has_changed().then(|| event.slider_position()),
        wheel: event
            .wheel_has_changed()
            .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
    }
}
