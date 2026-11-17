use std::io;

use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    input::{
        keyboard::{KeyboardSource, Keycode},
        tablet::{TabletDescriptor, TabletSeatTrait},
    },
    reexports::input::{
        Device, DeviceCapability,
        event::{
            EventTrait,
            tablet_pad::{RingAxisSource, StripAxisSource, TabletPadEvent, TabletPadEventTrait},
        },
    },
    wayland::tablet_manager::{
        InvalidTabletPadDescriptor, TabletPadAxisSource, TabletPadDescriptor,
        TabletPadGroupDescriptor, TabletPadHandle,
    },
};

#[cfg(test)]
use smithay::input::tablet::TabletPadControl;

use super::{InputActivity, Resource, State, WlSurface};

mod axis;
mod dial;
mod key;
use axis::{Axis, AxisControl};

#[derive(Default)]
pub(super) struct Pads {
    tablets: Vec<(Device, TabletDescriptor)>,
    devices: Vec<Pad>,
    #[cfg(test)]
    pub feedback: Vec<(TabletDescriptor, TabletPadControl, String)>,
}

struct Pad {
    identity: TabletDescriptor,
    device: Option<Device>,
    tablet: Option<TabletDescriptor>,
    handle: TabletPadHandle,
    key_source: KeyboardSource,
    keys: Vec<Keycode>,
    target: Option<WlSurface>,
    buttons: Vec<Button>,
    rings: Vec<Axis>,
    strips: Vec<Axis>,
    modes: Vec<u32>,
    dial_groups: Vec<usize>,
    dial_remainders: Vec<f64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Reserved,
    Up,
    Forwarded,
    Suppressed,
}

impl State {
    #[cfg(test)]
    pub(in super::super) fn take_pad_feedback(
        &mut self,
    ) -> Vec<(TabletDescriptor, TabletPadControl, String)> {
        std::mem::take(&mut self.tablets.pads.feedback)
    }

    pub(in super::super) fn tablet_device_added(&mut self, device: &Device) -> io::Result<()> {
        if device.has_capability(DeviceCapability::TabletTool)
            && !self
                .tablets
                .pads
                .tablets
                .iter()
                .any(|(known, _)| known == device)
        {
            let descriptor = super::native_descriptor(device);
            self.add_tablet(descriptor.clone());
            self.tablets.pads.tablets.push((device.clone(), descriptor));
        }
        if device.has_capability(DeviceCapability::TabletPad)
            && !self
                .tablets
                .pads
                .devices
                .iter()
                .any(|pad| pad.device.as_ref() == Some(device))
        {
            let count =
                u32::try_from(device.tablet_pad_number_of_buttons()).map_err(io::Error::other)?;
            let group_count = u32::try_from(device.tablet_pad_number_of_mode_groups())
                .map_err(io::Error::other)?;
            let rings =
                u32::try_from(device.tablet_pad_number_of_rings()).map_err(io::Error::other)?;
            let strips =
                u32::try_from(device.tablet_pad_number_of_strips()).map_err(io::Error::other)?;
            let dials = u32::try_from(smithay::backend::libinput::tablet_pad_number_of_dials(
                device,
            ))
            .map_err(io::Error::other)?;
            let mut groups = Vec::new();
            for index in 0..group_count {
                let group = device
                    .tablet_pad_mode_group(index)
                    .ok_or_else(|| io::Error::other("libinput pad mode group is unavailable"))?;
                groups.push(TabletPadGroupDescriptor {
                    buttons: (0..count)
                        .filter(|button| {
                            group.has_button(*button) && !group.button_is_toggle(*button)
                        })
                        .collect(),
                    rings: (0..rings).filter(|ring| group.has_ring(*ring)).collect(),
                    strips: (0..strips)
                        .filter(|strip| group.has_strip(*strip))
                        .collect(),
                    dials: (0..dials).filter(|dial| group.has_dial(*dial)).collect(),
                    modes: group.number_of_modes(),
                });
            }
            let identity = super::native_descriptor(device);
            self.add_pad(
                identity,
                TabletPadDescriptor {
                    buttons: count,
                    rings,
                    strips,
                    dials,
                    groups,
                },
                None,
            )
            .map_err(io::Error::other)?;
            let pad = self.tablets.pads.devices.last_mut().unwrap();
            pad.device = Some(device.clone());
            for index in 0..group_count {
                let group = device.tablet_pad_mode_group(index).unwrap();
                pad.mode(index as usize, group.mode(), InputTime::now());
            }
        }
        self.resolve_pad_tablets();
        self.refresh_pads();
        Ok(())
    }

    pub(in super::super) fn tablet_device_removed(&mut self, device: &Device) {
        if let Some(index) = self
            .tablets
            .pads
            .tablets
            .iter()
            .position(|(known, _)| known == device)
        {
            let (_, descriptor) = self.tablets.pads.tablets.swap_remove(index);
            self.remove_tablet(&descriptor);
        }
        if let Some(index) = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| pad.device.as_ref() == Some(device))
        {
            let identity = self.tablets.pads.devices[index].identity.clone();
            self.remove_pad(&identity);
        }
        self.resolve_pad_tablets();
        self.refresh_pads();
    }

    pub(in super::super) fn native_tablet(&self, device: &Device) -> Option<&TabletDescriptor> {
        self.tablets
            .pads
            .tablets
            .iter()
            .find_map(|(known, descriptor)| (known == device).then_some(descriptor))
    }

    fn resolve_pad_tablets(&mut self) {
        let Pads {
            tablets, devices, ..
        } = &mut self.tablets.pads;
        for pad in devices {
            if let Some(device) = &pad.device {
                pad.tablet = tablets.iter().find_map(|(tablet, identity)| {
                    (tablet.device_group() == device.device_group()).then(|| identity.clone())
                });
            }
        }
    }

    pub(in super::super) fn add_pad(
        &mut self,
        identity: TabletDescriptor,
        descriptor: TabletPadDescriptor,
        tablet: Option<TabletDescriptor>,
    ) -> Result<(), InvalidTabletPadDescriptor> {
        let modes = vec![0; descriptor.groups.len()];
        let mut dial_groups: Vec<_> = descriptor
            .groups
            .iter()
            .enumerate()
            .flat_map(|(group, info)| info.dials.iter().map(move |dial| (*dial, group)))
            .collect();
        let dials = descriptor.dials as usize;
        let count = descriptor.buttons as usize;
        let rings = descriptor.rings as usize;
        let strips = descriptor.strips as usize;
        let enabled: Vec<_> = descriptor
            .groups
            .iter()
            .flat_map(|group| group.buttons.iter().copied())
            .collect();
        let handle =
            self.seat
                .tablet_seat()
                .add_wp_pad(&self.tablets.display, &identity, descriptor)?;
        dial_groups.sort_unstable_by_key(|(dial, _)| *dial);
        let dial_groups = dial_groups.into_iter().map(|(_, group)| group).collect();
        let mut buttons = vec![Button::Reserved; count];
        for button in enabled {
            buttons[button as usize] = Button::Up;
        }
        self.tablets.pads.devices.push(Pad {
            identity,
            device: None,
            tablet,
            handle,
            key_source: KeyboardSource::new_auxiliary(),
            keys: Vec::new(),
            target: None,
            buttons,
            rings: vec![Axis::Idle; rings],
            strips: vec![Axis::Idle; strips],
            modes,
            dial_groups,
            dial_remainders: vec![0.0; dials],
        });
        Ok(())
    }

    pub(in super::super) fn remove_pad(&mut self, identity: &TabletDescriptor) {
        if let Some(index) = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| &pad.identity == identity)
        {
            self.remove_pad_keys(index);
            self.clear_pad(index);
            self.tablets.pads.devices.swap_remove(index);
            self.seat.tablet_seat().remove_wp_pad(identity);
        }
    }

    pub(super) fn remove_tablet_pads(&mut self, tablet: &TabletDescriptor) {
        for index in (0..self.tablets.pads.devices.len()).rev() {
            if self.tablets.pads.devices[index].tablet.as_ref() == Some(tablet) {
                let identity = self.tablets.pads.devices[index].identity.clone();
                self.remove_pad(&identity);
            }
        }
    }

    pub(in super::super) fn pad_event(&mut self, event: &TabletPadEvent) {
        let device = event.device();
        let Some(index) = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| pad.device.as_ref() == Some(&device))
        else {
            return;
        };
        match event {
            TabletPadEvent::Button(event) => self.pad_button_index(
                index,
                event.button_number(),
                event.button_state().into(),
                event.mode_group().index() as usize,
                event.mode(),
                InputTime::from_micros(event.time_usec()),
            ),
            TabletPadEvent::Ring(event) => {
                let position = event.position();
                self.pad_axis_index(
                    index,
                    AxisControl::Ring(event.number()),
                    (position != -1.0).then_some(position),
                    (event.mode_group().index() as usize, event.mode()),
                    event.source() == RingAxisSource::Finger,
                    InputTime::from_micros(event.time_usec()),
                );
            }
            TabletPadEvent::Strip(event) => {
                let position = event.position();
                self.pad_axis_index(
                    index,
                    AxisControl::Strip(event.number()),
                    (position != -1.0).then_some(position),
                    (event.mode_group().index() as usize, event.mode()),
                    event.source() == StripAxisSource::Finger,
                    InputTime::from_micros(event.time_usec()),
                );
            }
            TabletPadEvent::Dial(event) => self.pad_dial_index(
                index,
                event.number(),
                event.dial_v120(),
                (event.mode_group().index() as usize, event.mode()),
                InputTime::from_micros(event.time_usec()),
            ),
            TabletPadEvent::Key(event) => self.pad_key_index(
                index,
                Keycode::new(event.key() + 8),
                event.key_state().into(),
                InputTime::from_micros(event.time_usec()),
            ),
            _ => (),
        }
    }

    #[cfg(test)]
    pub(in super::super) fn pad_button(
        &mut self,
        identity: &TabletDescriptor,
        button: u32,
        state: ButtonState,
        group: usize,
        mode: u32,
        time: InputTime,
    ) {
        let index = self
            .tablets
            .pads
            .devices
            .iter()
            .position(|pad| &pad.identity == identity)
            .unwrap();
        self.pad_button_index(index, button, state, group, mode, time);
    }

    fn pad_button_index(
        &mut self,
        index: usize,
        button: u32,
        state: ButtonState,
        group: usize,
        mode: u32,
        time: InputTime,
    ) {
        if self.input_activity != InputActivity::Enabled {
            return;
        }
        self.refresh_pads();
        let pad = &mut self.tablets.pads.devices[index];
        pad.mode(group, mode, time);
        let held = &mut pad.buttons[button as usize];
        if *held == Button::Reserved {
            return;
        }
        match state {
            ButtonState::Pressed if *held == Button::Up => {
                if pad.target.is_some() {
                    *held = Button::Forwarded;
                    pad.handle.button(button, state, time);
                } else {
                    *held = Button::Suppressed;
                }
            }
            ButtonState::Released => {
                if *held == Button::Forwarded {
                    pad.handle.button(button, state, time);
                }
                *held = Button::Up;
            }
            _ => (),
        }
        self.refresh_pads();
    }

    fn pad_target_eligible(&self, surface: &WlSurface) -> bool {
        self.input_activity == InputActivity::Enabled
            && !self.outputs.is_empty()
            && self.surface_origin(surface).is_some()
            && self.popup_pointer_allowed(&surface.id())
            && (!self.session_lock.active() || self.lock_surface_origin(surface).is_some())
    }

    pub(in super::super) fn refresh_pads(&mut self) {
        let focus = self.keyboard.current_focus();
        self.refresh_pads_with_focus(focus.as_ref());
    }

    pub(in super::super) fn refresh_pads_with_focus(&mut self, focus: Option<&WlSurface>) {
        for index in 0..self.tablets.pads.devices.len() {
            let pad = &self.tablets.pads.devices[index];
            let tablet = pad
                .tablet
                .as_ref()
                .and_then(|tablet| self.seat.tablet_seat().get_tablet(tablet));
            if tablet.is_none()
                || pad
                    .target
                    .as_ref()
                    .is_some_and(|surface| !self.pad_target_eligible(surface))
            {
                self.clear_pad(index);
            }
            let pad = &self.tablets.pads.devices[index];
            if pad.busy() {
                continue;
            }
            let target = focus
                .filter(|surface| self.pad_target_eligible(surface))
                .cloned();
            let target = target.zip(tablet);
            if self.tablets.pads.devices[index].target
                != target.as_ref().map(|(surface, _)| surface.clone())
            {
                self.tablets.pads.devices[index].dial_remainders.fill(0.0);
            }
            self.tablets.pads.devices[index].target =
                target.as_ref().map(|(surface, _)| surface.clone());
            self.tablets.pads.devices[index]
                .handle
                .focus(target, InputTime::now());
        }
    }

    fn clear_pad(&mut self, index: usize) {
        let pad = &mut self.tablets.pads.devices[index];
        for (button, state) in pad.buttons.iter_mut().enumerate() {
            if *state == Button::Forwarded {
                pad.handle
                    .button(button as u32, ButtonState::Released, InputTime::now());
                *state = Button::Suppressed;
            }
        }
        pad.stop_axes();
        pad.dial_remainders.fill(0.0);
        pad.target = None;
        pad.handle.focus(None, InputTime::now());
    }

    pub(in super::super) fn cancel_pads(&mut self) {
        for index in 0..self.tablets.pads.devices.len() {
            self.clear_pad(index);
        }
    }

    pub(in super::super) fn pad_grab_conflicts(&self, surface: &super::super::ObjectId) -> bool {
        self.tablets.pads.devices.iter().any(|pad| {
            pad.busy()
                && pad
                    .target
                    .as_ref()
                    .is_some_and(|target| !target.id().same_client_as(surface))
        })
    }
}
