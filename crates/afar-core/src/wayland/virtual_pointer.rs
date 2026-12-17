use std::collections::{HashMap, HashSet, VecDeque};

use super::{ClientState, InputActivity, State, WaylandServer, pointer::axis_frame};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, ButtonState, Event, InputEvent, InputTime, PointerAxisEvent,
        PointerButtonEvent, PointerMotionEvent,
    },
    input::{Seat, pointer::RelativeMotionEvent},
    output::WeakOutput,
    reexports::wayland_server::{Client, DisplayHandle},
    wayland::virtual_pointer::{
        VirtualPointerBackend, VirtualPointerDevice, VirtualPointerHandler,
        VirtualPointerManagerState, VirtualPointerSpecialEvent,
    },
};

type EventData = InputEvent<VirtualPointerBackend>;
pub(super) type Filter = Box<dyn FnMut(&mut WaylandServer, u32, InputTime) -> bool>;
const MAX_DEVICES: usize = 128;
const MAX_PENDING_EVENTS: usize = 4096;
const MAX_HELD_BUTTONS: usize = 512;

struct Device {
    owner: Client,
    output: Option<WeakOutput>,
    buttons: HashSet<u32>,
    requested_buttons: HashSet<u32>,
}
#[derive(Default)]
pub(super) struct Pointers {
    manager: Option<VirtualPointerManagerState>,
    display: Option<DisplayHandle>,
    devices: HashMap<VirtualPointerDevice, Device>,
    pending: VecDeque<EventData>,
    pub current: Option<VirtualPointerDevice>,
    physical_buttons: HashSet<u32>,
}
impl Pointers {
    fn reject(&mut self, owner: &Client, message: &str) {
        self.pending.retain(|event| {
            matches!(event, InputEvent::DeviceRemoved { .. })
                || self.devices[&device(event)].owner != *owner
        });
        super::post_no_memory(self.display.as_ref().unwrap(), owner.id(), message.into());
    }
    pub fn clear_buttons(&mut self) {
        self.physical_buttons.clear();
        for device in self.devices.values_mut() {
            device.buttons.clear();
        }
    }
    pub fn button(&mut self, button: u32, state: ButtonState) -> bool {
        let before = self.physical_buttons.contains(&button)
            || self
                .devices
                .values()
                .any(|device| device.buttons.contains(&button));
        let buttons = match &self.current {
            Some(device) => &mut self.devices.get_mut(device).unwrap().buttons,
            None => &mut self.physical_buttons,
        };
        let changed = match state {
            ButtonState::Pressed => buttons.insert(button),
            ButtonState::Released => buttons.remove(&button),
        };
        if !changed {
            return false;
        }
        let after = self.physical_buttons.contains(&button)
            || self
                .devices
                .values()
                .any(|device| device.buttons.contains(&button));
        before != after
    }
    pub fn pending(&self) -> bool {
        !self.pending.is_empty()
    }
}
fn device(event: &EventData) -> VirtualPointerDevice {
    match event {
        InputEvent::DeviceAdded { device } | InputEvent::DeviceRemoved { device } => device.clone(),
        InputEvent::PointerMotion { event } => event.device(),
        InputEvent::PointerMotionAbsolute { event } => event.device(),
        InputEvent::PointerButton { event } => event.device(),
        InputEvent::PointerAxis { event } => event.device(),
        InputEvent::Special(VirtualPointerSpecialEvent::Frame { device }) => device.clone(),
        _ => unreachable!("virtual pointers only produce pointer input"),
    }
}
impl VirtualPointerHandler for State {
    fn process_virtual_pointer_event(&mut self, event: EventData) {
        let source = device(&event);
        if matches!(event, InputEvent::DeviceAdded { .. }) {
            let owner = source
                .client()
                .expect("new virtual pointer has an owning client");
            if self.virtual_pointers.devices.len() == MAX_DEVICES {
                self.virtual_pointers
                    .reject(&owner, "Virtual pointer device capacity exceeded");
                return;
            }
            self.virtual_pointers.devices.insert(
                source.clone(),
                Device {
                    owner,
                    output: source.output().map(|output| output.downgrade()),
                    buttons: HashSet::new(),
                    requested_buttons: HashSet::new(),
                },
            );
            if let Some(seat) = source.wl_seat() {
                self.transient_seat_pointer_added(seat);
            }
            return;
        }
        let Some(owner) = self
            .virtual_pointers
            .devices
            .get(&source)
            .map(|device| device.owner.clone())
        else {
            return;
        };
        // Destruction retires delivered buttons in one DeviceRemoved operation.
        if matches!(event, InputEvent::PointerButton { .. }) && source.client().is_none() {
            return;
        }
        if let InputEvent::PointerButton { event } = &event {
            let buttons = &mut self
                .virtual_pointers
                .devices
                .get_mut(&source)
                .unwrap()
                .requested_buttons;
            match event.state() {
                ButtonState::Pressed => {
                    if buttons.len() == MAX_HELD_BUTTONS && !buttons.contains(&event.button_code())
                    {
                        self.virtual_pointers
                            .reject(&owner, "Virtual pointer held-button capacity exceeded");
                        return;
                    }
                    buttons.insert(event.button_code());
                }
                ButtonState::Released => {
                    buttons.remove(&event.button_code());
                }
            }
        }
        if self.virtual_pointers.pending.len() >= MAX_PENDING_EVENTS
            && !matches!(event, InputEvent::DeviceRemoved { .. })
        {
            if source.client().is_some() {
                self.virtual_pointers
                    .reject(&owner, "Virtual pointer event capacity exceeded");
            }
            return;
        }
        // Destruction must remain queued even at capacity so held buttons are retired.
        self.virtual_pointers.pending.push_back(event);
    }
}
impl WaylandServer {
    /// Publish wlr-virtual-pointer v2. The owner handles click focus and bindings
    /// before the first aggregate button press, as for physical pointer input.
    /// Return true when the owner consumed the press through its interaction API.
    pub fn enable_virtual_pointer<F>(&mut self, filter: F)
    where
        F: FnMut(&mut Self, u32, InputTime) -> bool + 'static,
    {
        assert!(self.state.virtual_pointers.manager.is_none());
        self.state.virtual_pointers.manager = Some(VirtualPointerManagerState::new::<State, _>(
            &self.display.handle(),
            ClientState::is_unrestricted,
        ));
        self.state.virtual_pointers.display = Some(self.display.handle());
        self.virtual_pointer_filter = Some(Box::new(filter));
    }
    pub(super) fn dispatch_virtual_pointers(&mut self) {
        let mut filter = self.virtual_pointer_filter.take();
        while let Some(event) = self.state.virtual_pointers.pending.pop_front() {
            let source = device(&event);
            self.state.virtual_pointers.current = Some(source.clone());
            if matches!(event, InputEvent::DeviceRemoved { .. }) {
                let transient = source
                    .wl_seat()
                    .is_some_and(|seat| self.state.transient_seat_pointer_removed(seat));
                if !transient {
                    let held: Vec<_> = self.state.virtual_pointers.devices[&source]
                        .buttons
                        .iter()
                        .copied()
                        .collect();
                    for button in held {
                        self.pointer_button(button, ButtonState::Released, InputTime::now());
                    }
                    self.state.pointer.clone().frame(&mut self.state);
                }
                self.state.virtual_pointers.devices.remove(&source);
                self.state.virtual_pointers.current = None;
                continue;
            }
            let hint = &self.state.virtual_pointers.devices[&source].output;
            let mapped_output = hint
                .as_ref()
                .and_then(|identity| self.state.outputs.get(identity))
                .map(|output| output.configuration);
            if let Some(seat) = source.wl_seat()
                && self.state.is_transient_seat(seat)
            {
                if hint.is_none() || mapped_output.is_some() {
                    self.state
                        .dispatch_transient_pointer_event(seat, event, mapped_output);
                }
                self.state.virtual_pointers.current = None;
                continue;
            }
            let seat_matches = source.wl_seat().is_none_or(|seat| {
                Seat::<State>::from_resource(seat).as_ref() == Some(&self.state.seat)
            });
            let allowed = self.state.input_activity == InputActivity::Enabled
                && !self.session_locked()
                && seat_matches
                && (hint.is_none() || mapped_output.is_some())
                && !self.state.outputs.is_empty();
            if allowed {
                match event {
                    InputEvent::PointerMotion { event } => {
                        let delta = event.delta();
                        let location = self.state.pointer.current_location() + delta;
                        if let Some(output) = mapped_output {
                            self.pointer_motion(output.clamp_input(location), event.time());
                        } else {
                            self.physical_pointer_motion(location, event.time());
                        }
                        self.pointer_relative_motion(RelativeMotionEvent {
                            delta,
                            delta_unaccel: event.delta_unaccel(),
                            time: event.time(),
                        });
                    }
                    InputEvent::PointerMotionAbsolute { event } => {
                        let output =
                            mapped_output.unwrap_or_else(|| self.output_configuration().unwrap());
                        let size = output.oriented_size();
                        let point = output.oriented_location(
                            (event.x_transformed(size.w), event.y_transformed(size.h)).into(),
                        );
                        self.pointer_motion(point, event.time());
                    }
                    InputEvent::PointerButton { event } => {
                        if !self.state.pointer_present {
                            let location = self.state.pointer.current_location();
                            if let Some(output) = mapped_output {
                                self.pointer_motion(output.clamp_input(location), event.time());
                            } else {
                                self.physical_pointer_motion(location, event.time());
                            }
                        }
                        let pressed = event.state() == ButtonState::Pressed;
                        let held = self
                            .state
                            .virtual_pointers
                            .physical_buttons
                            .contains(&event.button_code())
                            || self
                                .state
                                .virtual_pointers
                                .devices
                                .values()
                                .any(|d| d.buttons.contains(&event.button_code()));
                        if !(pressed
                            && !held
                            && filter.as_mut().is_some_and(|filter| {
                                filter(self, event.button_code(), event.time())
                            }))
                        {
                            self.pointer_button(event.button_code(), event.state(), event.time());
                        }
                    }
                    InputEvent::Special(VirtualPointerSpecialEvent::Frame { .. }) => {
                        self.state.pointer.clone().frame(&mut self.state);
                    }
                    InputEvent::PointerAxis { event } => {
                        if !self.state.pointer_present {
                            self.physical_pointer_motion(
                                self.state.pointer.current_location(),
                                event.time(),
                            );
                        }
                        let mut frame = axis_frame::<VirtualPointerBackend>(&event);
                        // A virtual axis_stop applies independently of the scroll source.
                        for axis in [Axis::Horizontal, Axis::Vertical] {
                            if event.amount(axis) == Some(0.) && event.amount_v120(axis).is_none() {
                                frame = frame.stop(axis);
                            }
                        }
                        self.pointer_axis(frame);
                    }
                    _ => unreachable!("only pointer input is queued"),
                }
            }
            self.state.virtual_pointers.current = None;
        }
        self.virtual_pointer_filter = filter;
    }
}
