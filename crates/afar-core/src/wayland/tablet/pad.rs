use std::io;

use smithay::{
    backend::input::{ButtonState, InputTime},
    input::tablet::{TabletDescriptor, TabletSeatTrait},
    reexports::input::{
        Device, DeviceCapability,
        event::{
            EventTrait,
            tablet_pad::{TabletPadEvent, TabletPadEventTrait},
        },
    },
    wayland::tablet_manager::{
        InvalidTabletPadDescriptor, TabletPadDescriptor, TabletPadGroupDescriptor, TabletPadHandle,
    },
};

use super::{InputActivity, Resource, State, WlSurface};

#[derive(Default)]
pub(super) struct Pads {
    tablets: Vec<(Device, TabletDescriptor)>,
    devices: Vec<Pad>,
    #[cfg(test)]
    pub feedback: Vec<(TabletDescriptor, u32, String)>,
}

struct Pad {
    identity: TabletDescriptor,
    device: Option<Device>,
    tablet: Option<TabletDescriptor>,
    handle: TabletPadHandle,
    target: Option<WlSurface>,
    buttons: Vec<Button>,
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
    pub(in super::super) fn take_pad_feedback(&mut self) -> Vec<(TabletDescriptor, u32, String)> {
        std::mem::take(&mut self.tablets.pads.feedback)
    }

    pub(in super::super) fn pad_device_added(&mut self, device: &Device) -> io::Result<()> {
        if device.has_capability(DeviceCapability::TabletTool)
            && !self
                .tablets
                .pads
                .tablets
                .iter()
                .any(|(known, _)| known == device)
        {
            self.tablets
                .pads
                .tablets
                .push((device.clone(), TabletDescriptor::from(device)));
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
                    modes: group.number_of_modes(),
                });
            }
            let identity = TabletDescriptor::from(device);
            self.add_pad(
                identity,
                TabletPadDescriptor {
                    buttons: count,
                    groups,
                },
                None,
            )
            .map_err(io::Error::other)?;
            let pad = self.tablets.pads.devices.last_mut().unwrap();
            pad.device = Some(device.clone());
            for index in 0..group_count {
                let group = device.tablet_pad_mode_group(index).unwrap();
                pad.handle
                    .mode(index as usize, group.mode(), InputTime::now());
            }
        }
        self.resolve_pad_tablets();
        self.refresh_pads();
        Ok(())
    }

    pub(in super::super) fn pad_device_removed(&mut self, device: &Device) {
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
        self.tablets
            .pads
            .tablets
            .retain(|(tablet, _)| tablet != device);
        self.resolve_pad_tablets();
        self.refresh_pads();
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
        let count = descriptor.buttons as usize;
        let enabled: Vec<_> = descriptor
            .groups
            .iter()
            .flat_map(|group| group.buttons.iter().copied())
            .collect();
        let handle =
            self.seat
                .tablet_seat()
                .add_wp_pad(&self.tablets.display, &identity, descriptor)?;
        let mut buttons = vec![Button::Reserved; count];
        for button in enabled {
            buttons[button as usize] = Button::Up;
        }
        self.tablets.pads.devices.push(Pad {
            identity,
            device: None,
            tablet,
            handle,
            target: None,
            buttons,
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
        if let TabletPadEvent::Button(event) = event {
            let device = event.device();
            if let Some(index) = self
                .tablets
                .pads
                .devices
                .iter()
                .position(|pad| pad.device.as_ref() == Some(&device))
            {
                self.pad_button_index(
                    index,
                    event.button_number(),
                    event.button_state().into(),
                    event.mode_group().index() as usize,
                    event.mode(),
                    InputTime::from_micros(event.time_usec()),
                );
            }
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
        pad.handle.mode(group, mode, time);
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
            && self.output.is_some()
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
            if pad.buttons.contains(&Button::Forwarded) {
                continue;
            }
            let target = focus
                .filter(|surface| self.pad_target_eligible(surface))
                .cloned();
            let target = target.zip(tablet);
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
            pad.buttons.contains(&Button::Forwarded)
                && pad
                    .target
                    .as_ref()
                    .is_some_and(|target| !target.id().same_client_as(surface))
        })
    }
}
