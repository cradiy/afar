use smithay::backend::libinput::tablet_descriptor as native_descriptor;
use std::borrow::Cow;

use smithay::{
    backend::input::{ButtonState, InputTime, TabletToolDescriptor},
    input::{
        Seat,
        pointer::{CursorIcon, CursorImageStatus},
        tablet::{
            Tablet, TabletDescriptor, TabletSeatHandler, TabletSeatTrait,
            tool::{self, TabletToolHandle, TabletToolTarget},
        },
    },
    reexports::wayland_server::DisplayHandle,
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER, Serial},
    wayland::{seat::WaylandFocus, tablet_manager::TabletManagerState},
};

use super::{
    CursorImage, InputActivity, Resource, State, WaylandServer, WlSurface, input_activity::Trigger,
};

mod pad;

pub(super) struct Tablets {
    _manager: TabletManagerState,
    display: DisplayHandle,
    devices: Vec<TabletDescriptor>,
    tools: Vec<Tool>,
    pads: pad::Pads,
}

struct Tool {
    descriptor: TabletToolDescriptor,
    handle: TabletToolHandle<State>,
    tablets: Vec<TabletDescriptor>,
    physical: Option<TabletDescriptor>,
    location: Point<f64, Logical>,
    focus: Option<WlSurface>,
    focus_origin: Point<f64, Logical>,
    cursor: CursorImage,
    down: bool,
    trigger: Option<Trigger>,
    suppressed_tip: bool,
    buttons: Vec<HeldButton>,
}

struct HeldButton {
    code: u32,
    forwarded: bool,
}

impl Tool {
    fn cursor_surface(&self) -> Option<super::ObjectId> {
        match &self.cursor {
            CursorImage::Surface { surface, .. } => Some(surface.clone()),
            _ => None,
        }
    }
}

impl Tablets {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _manager: TabletManagerState::new::<State>(display),
            display: display.clone(),
            devices: Vec::new(),
            tools: Vec::new(),
            pads: pad::Pads::default(),
        }
    }

    fn tool_mut(&mut self, descriptor: &TabletToolDescriptor) -> &mut Tool {
        self.tools
            .iter_mut()
            .find(|tool| &tool.descriptor == descriptor)
            .unwrap()
    }

    pub(super) fn surface_cursors(
        &self,
    ) -> impl Iterator<Item = (&super::ObjectId, Point<f64, Logical>)> {
        self.tools.iter().filter_map(|tool| match &tool.cursor {
            CursorImage::Surface { surface, hotspot } if tool.focus.is_some() => {
                Some((surface, tool.location - *hotspot))
            }
            _ => None,
        })
    }

    pub(super) fn owns_cursor(&self, id: &super::ObjectId) -> bool {
        self.surface_cursors().any(|(surface, _)| surface == id)
    }

    pub(super) fn offset_cursor(&mut self, id: &super::ObjectId, delta: Point<i32, Logical>) {
        for tool in &mut self.tools {
            if let CursorImage::Surface { surface, hotspot } = &mut tool.cursor
                && surface == id
            {
                *hotspot -= delta.to_f64();
            }
        }
    }
}

impl WaylandServer {
    /// Named pen cursors are separate from the seat's mouse cursor.
    pub fn tablet_cursors(
        &self,
    ) -> impl Iterator<Item = (&TabletToolDescriptor, CursorIcon, Point<f64, Logical>)> {
        self.state
            .tablets
            .tools
            .iter()
            .filter_map(|tool| match tool.cursor {
                CursorImage::Named(icon)
                    if tool.physical.is_some()
                        && !self.state.outputs.is_empty()
                        && self.state.input_activity == InputActivity::Enabled =>
                {
                    Some((&tool.descriptor, icon, tool.location))
                }
                _ => None,
            })
    }
}

impl State {
    pub(super) fn add_tablet(&mut self, descriptor: TabletDescriptor) {
        if self.tablets.devices.contains(&descriptor) {
            return;
        }
        self.seat
            .tablet_seat()
            .add_wp_tablet(&self.tablets.display.clone(), &descriptor);
        self.tablets.devices.push(descriptor);
    }

    pub(super) fn remove_tablet(&mut self, descriptor: &TabletDescriptor) {
        self.remove_tablet_pads(descriptor);
        for index in (0..self.tablets.tools.len()).rev() {
            if self.tablets.tools[index].physical.as_ref() == Some(descriptor) {
                self.leave_tablet_tool(index, InputTime::now());
                self.tablets.tools[index].physical = None;
            }
            self.tablets.tools[index]
                .tablets
                .retain(|tablet| tablet != descriptor);
            if self.tablets.tools[index].tablets.is_empty() {
                let tool = self.tablets.tools.swap_remove(index);
                self.seat.tablet_seat().remove_tool(&tool.descriptor);
            }
        }
        self.seat.tablet_seat().remove_tablet(descriptor);
        self.tablets.devices.retain(|tablet| tablet != descriptor);
        self.output_update = true;
    }

    pub(super) fn tablet_proximity_in(
        &mut self,
        tablet: &TabletDescriptor,
        descriptor: &TabletToolDescriptor,
        location: Point<f64, Logical>,
        axis: tool::AxisFrame,
        time: InputTime,
    ) {
        if !self.tablets.devices.contains(tablet) {
            return;
        }
        let index = if let Some(index) = self
            .tablets
            .tools
            .iter()
            .position(|tool| &tool.descriptor == descriptor)
        {
            index
        } else {
            let seat = self.seat.tablet_seat();
            let display = self.tablets.display.clone();
            let handle = seat.add_wp_tool(self, &display, descriptor);
            self.tablets.tools.push(Tool {
                descriptor: descriptor.clone(),
                handle,
                tablets: Vec::new(),
                physical: None,
                location,
                focus: None,
                focus_origin: (0., 0.).into(),
                cursor: CursorImage::Named(CursorIcon::Default),
                down: false,
                trigger: None,
                suppressed_tip: false,
                buttons: Vec::new(),
            });
            self.tablets.tools.len() - 1
        };
        self.leave_tablet_tool(index, time);
        let tool = &mut self.tablets.tools[index];
        tool.suppressed_tip = false;
        tool.buttons.clear();
        if !tool.tablets.contains(tablet) {
            tool.tablets.push(tablet.clone());
        }
        tool.physical = Some(tablet.clone());
        tool.location = location;
        self.update_tablet_tool(index, Some(axis), time);
    }

    pub(super) fn tablet_proximity_out(
        &mut self,
        descriptor: &TabletToolDescriptor,
        time: InputTime,
    ) {
        if let Some(index) = self
            .tablets
            .tools
            .iter()
            .position(|tool| &tool.descriptor == descriptor)
        {
            self.leave_tablet_tool(index, time);
            let tool = &mut self.tablets.tools[index];
            tool.physical = None;
            tool.suppressed_tip = false;
            tool.buttons.clear();
        }
    }

    pub(super) fn tablet_motion(
        &mut self,
        descriptor: &TabletToolDescriptor,
        location: Point<f64, Logical>,
        axis: tool::AxisFrame,
        time: InputTime,
    ) {
        if let Some(index) = self
            .tablets
            .tools
            .iter()
            .position(|tool| &tool.descriptor == descriptor)
        {
            self.tablets.tools[index].location = location;
            self.update_tablet_tool(index, Some(axis), time);
        }
    }

    pub(super) fn tablet_tip(
        &mut self,
        descriptor: &TabletToolDescriptor,
        down: bool,
        time: InputTime,
    ) {
        let Some(index) = self
            .tablets
            .tools
            .iter()
            .position(|tool| &tool.descriptor == descriptor)
        else {
            return;
        };
        if self.tablets.tools[index].suppressed_tip {
            self.tablets.tools[index].suppressed_tip = down;
            return;
        }
        let handle = self.tablets.tools[index].handle.clone();
        if handle.current_tablet().is_none() || self.tablets.tools[index].down == down {
            return;
        }
        if down
            && (self.popup_grab.is_some() || self.focus_grab_active())
            && self.tablets.tools[index].focus.is_none()
        {
            self.tablets.tools[index].suppressed_tip = true;
            self.dismiss_popup_grab();
            self.clear_focus_grab(true);
            self.refresh_pointer(time);
            return;
        }
        self.tablets.tools[index].down = down;
        let serial = SERIAL_COUNTER.next_serial();
        if down {
            if let Some(surface) = self.tablets.tools[index].focus.clone() {
                self.focus_layer_input(&surface);
            }
            handle.down(self, &tool::DownEvent { serial, time });
        } else {
            handle.up(self, &tool::UpEvent { serial, time });
        }
        handle.frame(self, time);
        self.output_update = true;
    }

    pub(super) fn tablet_button(
        &mut self,
        descriptor: &TabletToolDescriptor,
        button: u32,
        state: ButtonState,
        time: InputTime,
    ) {
        let Some(index) = self
            .tablets
            .tools
            .iter()
            .position(|tool| &tool.descriptor == descriptor)
        else {
            return;
        };
        let focus_grab_active = self.focus_grab_active();
        let tool = &mut self.tablets.tools[index];
        if state == ButtonState::Released {
            let Some(held) = tool.buttons.iter().position(|held| held.code == button) else {
                return;
            };
            if !tool.buttons.swap_remove(held).forwarded {
                return;
            }
        }
        let handle = tool.handle.clone();
        if handle.current_tablet().is_none() {
            return;
        }
        if state == ButtonState::Pressed
            && (self.popup_grab.is_some() || focus_grab_active)
            && tool.focus.is_none()
        {
            tool.buttons.push(HeldButton {
                code: button,
                forwarded: false,
            });
            self.dismiss_popup_grab();
            self.clear_focus_grab(true);
            self.refresh_pointer(time);
            return;
        }
        if state == ButtonState::Pressed {
            tool.buttons.push(HeldButton {
                code: button,
                forwarded: true,
            });
        }
        handle.button(
            self,
            &tool::ButtonEvent {
                button,
                state,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        handle.frame(self, time);
    }

    pub(super) fn tablet_popup_action(&self, serial: Serial) -> Option<&WlSurface> {
        self.tablets.tools.iter().find_map(|tool| {
            let trigger = tool.trigger.as_ref()?;
            let surface = tool.focus.as_ref()?;
            (trigger.matches(serial) && trigger.surface == surface.id()).then_some(surface)
        })
    }

    pub(super) fn tablet_grab_conflicts(&self, surface: &super::ObjectId) -> bool {
        self.pad_grab_conflicts(surface)
            || self.tablets.tools.iter().any(|tool| {
                tool.down
                    && tool
                        .focus
                        .as_ref()
                        .is_some_and(|focus| !focus.id().same_client_as(surface))
            })
    }

    pub(super) fn begin_tablet_popup_grab(&mut self) {
        let time = InputTime::now();
        for index in 0..self.tablets.tools.len() {
            self.tablets.tools[index].trigger = None;
            let handle = self.tablets.tools[index].handle.clone();
            if handle.is_grabbed() {
                let previous = self.tablets.tools[index].cursor_surface();
                let location = self.tablets.tools[index].location;
                let focus = self.touch_focus(location).map(|hit| {
                    let origin = hit.transform().input_origin(location);
                    (Target(hit.surface), origin)
                });
                let serial = SERIAL_COUNTER.next_serial();
                // Replace pending focus from before the popup's modal boundary.
                handle.motion(
                    self,
                    focus,
                    &tool::MotionEvent {
                        location,
                        serial,
                        time,
                    },
                );
                handle.unset_grab(self, serial, time);
                handle.frame(self, time);
                self.refresh_tablet_cursor(previous, self.tablets.tools[index].cursor_surface());
            }
        }
    }

    fn update_tablet_tool(&mut self, index: usize, axis: Option<tool::AxisFrame>, time: InputTime) {
        let tool = &self.tablets.tools[index];
        let Some(tablet) = tool
            .physical
            .as_ref()
            .and_then(|tablet| self.seat.tablet_seat().get_tablet(tablet))
        else {
            return;
        };
        if self.input_activity != InputActivity::Enabled || self.outputs.is_empty() {
            return;
        }
        let location = self
            .outputs
            .focused()
            .unwrap()
            .configuration
            .clamp_input(tool.location);
        let handle = tool.handle.clone();
        let previous_cursor = match &tool.cursor {
            CursorImage::Surface { surface, .. } => Some(surface.clone()),
            _ => None,
        };
        let invalid_focus = tool.focus.as_ref().is_some_and(|surface| {
            self.surface_origin(surface).is_none() || !self.popup_pointer_allowed(&surface.id())
        });
        if invalid_focus {
            self.leave_tablet_tool(index, time);
        }
        self.tablets.tools[index].location = location;
        let focus = self.touch_focus(location).map(|hit| {
            let origin = hit.transform().input_origin(location);
            (Target(hit.surface), origin)
        });
        let tool = &self.tablets.tools[index];
        if axis.is_none()
            && !invalid_focus
            && handle.current_location() == Some(location)
            && tool.focus.as_ref() == focus.as_ref().map(|(target, _)| &target.0)
            && focus
                .as_ref()
                .is_none_or(|(_, origin)| *origin == tool.focus_origin)
        {
            return;
        }
        if handle.current_tablet().is_none() {
            handle.proximity_in(
                self,
                focus,
                tablet,
                &tool::ProximityInEvent {
                    location,
                    axis,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        } else {
            handle.motion(
                self,
                focus,
                &tool::MotionEvent {
                    location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            if let Some(axis) = axis {
                handle.axis(self, axis);
            }
        }
        handle.frame(self, time);
        self.refresh_tablet_cursor(previous_cursor, self.tablets.tools[index].cursor_surface());
        self.output_update = true;
    }

    fn refresh_tablet_cursor(
        &mut self,
        previous: Option<super::ObjectId>,
        current: Option<super::ObjectId>,
    ) {
        let changed = previous != current;
        if let Some(surface) = previous.and_then(|id| self.surfaces.get(&id).cloned()) {
            self.refresh_output_tree(&surface);
        }
        if changed && let Some(surface) = current.and_then(|id| self.surfaces.get(&id).cloned()) {
            self.refresh_output_tree(&surface);
        }
    }

    fn leave_tablet_tool(&mut self, index: usize, time: InputTime) {
        let previous = self.tablets.tools[index].cursor_surface();
        let handle = self.tablets.tools[index].handle.clone();
        if handle.current_tablet().is_some() {
            handle.proximity_out(
                self,
                &tool::ProximityOutEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            handle.frame(self, time);
        }
        let tool = &mut self.tablets.tools[index];
        tool.trigger = None;
        for button in &mut tool.buttons {
            button.forwarded = false;
        }
        tool.focus = None;
        tool.down = false;
        tool.cursor = CursorImage::Named(CursorIcon::Default);
        self.refresh_tablet_cursor(previous, None);
        self.output_update = true;
    }

    pub(super) fn cancel_tablets(&mut self) {
        self.cancel_pads();
        for index in 0..self.tablets.tools.len() {
            self.leave_tablet_tool(index, InputTime::now());
        }
    }

    pub(super) fn refresh_tablets(&mut self) {
        self.refresh_pads();
        for index in 0..self.tablets.tools.len() {
            if self.outputs.is_empty() || self.input_activity != InputActivity::Enabled {
                if self.tablets.tools[index].handle.current_tablet().is_some() {
                    self.leave_tablet_tool(index, InputTime::now());
                }
            } else {
                self.update_tablet_tool(index, None, InputTime::now());
            }
        }
    }

    pub(super) fn retire_tablet_cursor(&mut self, id: &super::ObjectId) {
        for tool in &mut self.tablets.tools {
            if matches!(&tool.cursor, CursorImage::Surface { surface, .. } if surface == id) {
                tool.cursor = CursorImage::Named(CursorIcon::Default);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Target(WlSurface);

impl Target {
    fn record_serial(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        index: usize,
        serial: Serial,
    ) -> bool {
        let delivered = self.0.client().is_some_and(|client| {
            seat.tablet_seat()
                .get_tool(descriptor)
                .is_some_and(|tool| tool.client_tools(&client).next().is_some())
        });
        if delivered {
            data.input_serials.record(index, serial, self.0.id());
        }
        delivered
    }
}

impl IsAlive for Target {
    fn alive(&self) -> bool {
        self.0.is_alive()
    }
}
impl WaylandFocus for Target {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(&self.0))
    }
}

impl TabletSeatHandler for State {
    type ToolFocus = Target;

    #[cfg(test)]
    fn tablet_pad_feedback(
        &mut self,
        identity: &TabletDescriptor,
        control: smithay::input::tablet::TabletPadControl,
        description: &str,
    ) {
        self.tablets
            .pads
            .feedback
            .push((identity.clone(), control, description.to_owned()));
    }

    fn tablet_tool_image(&mut self, descriptor: &TabletToolDescriptor, image: CursorImageStatus) {
        let image = super::pointer::cursor_image(image);
        let tool = self.tablets.tool_mut(descriptor);
        let previous = match &tool.cursor {
            CursorImage::Surface { surface, .. } => Some(surface.clone()),
            _ => None,
        };
        tool.cursor = image;
        let current = tool.cursor_surface();
        self.refresh_tablet_cursor(previous, current);
        self.output_update = true;
    }
}

impl TabletToolTarget<State> for Target {
    fn proximity_in(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        tablet: &Tablet,
        serial: Serial,
    ) {
        let tool = data.tablets.tool_mut(descriptor);
        tool.focus = Some(self.0.clone());
        tool.cursor = CursorImage::Named(CursorIcon::Default);
        self.0.proximity_in(seat, data, descriptor, tablet, serial);
    }
    fn proximity_out(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
    ) {
        let tool = data.tablets.tool_mut(descriptor);
        tool.focus = None;
        tool.trigger = None;
        tool.cursor = CursorImage::Named(CursorIcon::Default);
        self.0.proximity_out(seat, data, descriptor);
    }
    fn down(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        event: &tool::DownEvent,
    ) {
        if self.record_serial(seat, data, descriptor, 6, event.serial) {
            data.tablets.tool_mut(descriptor).trigger = Some(Trigger {
                serial: event.serial,
                release: None,
                surface: self.0.id(),
            });
        }
        self.0.down(seat, data, descriptor, event);
    }
    fn up(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        event: &tool::UpEvent,
    ) {
        self.0.up(seat, data, descriptor, event);
    }
    fn motion(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        event: &tool::MotionEvent,
    ) {
        let location = data.tablets.tool_mut(descriptor).location;
        let origin = data
            .surface_transform(&self.0)
            .expect("tablet focus belongs to the live scene")
            .input_origin(location);
        let tool = data.tablets.tool_mut(descriptor);
        tool.focus_origin = origin;
        self.0.motion(
            seat,
            data,
            descriptor,
            &tool::MotionEvent {
                location: location - origin,
                ..event.clone()
            },
        );
    }
    fn axis(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        axis: tool::AxisFrame,
    ) {
        self.0.axis(seat, data, descriptor, axis);
    }
    fn button(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        event: &tool::ButtonEvent,
    ) {
        if self.record_serial(seat, data, descriptor, 7, event.serial) {
            let tool = data.tablets.tool_mut(descriptor);
            if event.state == ButtonState::Pressed {
                tool.trigger = Some(Trigger {
                    serial: event.serial,
                    release: None,
                    surface: self.0.id(),
                });
            } else if let Some(trigger) = &mut tool.trigger
                && trigger.surface == self.0.id()
            {
                trigger.release = Some(event.serial);
            }
        }
        self.0.button(seat, data, descriptor, event);
    }
    fn frame(
        &self,
        seat: &Seat<State>,
        data: &mut State,
        descriptor: &TabletToolDescriptor,
        time: InputTime,
    ) {
        self.0.frame(seat, data, descriptor, time);
    }
}
