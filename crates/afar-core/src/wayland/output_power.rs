use std::collections::HashMap;

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols_wlr::output_power_management::v1::server::{
            zwlr_output_power_manager_v1 as manager, zwlr_output_power_v1 as control,
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, WEnum,
            backend::{ClientId, GlobalId},
        },
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use super::{ObjectId, Resource, State, WaylandServer};

pub(super) struct Power {
    global: Option<GlobalId>,
    controls: HashMap<ObjectId, control::ZwlrOutputPowerV1>,
    powered: bool,
    enabled: bool,
    pending: bool,
}

impl Default for Power {
    fn default() -> Self {
        Self {
            global: None,
            controls: HashMap::new(),
            powered: true,
            enabled: true,
            pending: false,
        }
    }
}

pub(super) struct Manager;
pub(super) struct Control;

impl Power {
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn installed(&mut self) {
        self.pending = self.global.is_some();
    }

    pub(super) fn retire_controls(&mut self) {
        for (_, control) in self.controls.drain() {
            control.failed();
        }
    }

    pub(super) fn removed(&mut self) {
        self.retire_controls();
        self.powered = self.global.is_none();
        self.enabled = true;
        self.pending = false;
    }
}

impl WaylandServer {
    /// Advertise standard output power control only when the owner can clear
    /// scanout and report actual KMS presentation. Call before publishing output.
    pub fn enable_output_power(&mut self) {
        assert!(self.state.output_power.global.is_none());
        assert!(self.state.output.is_none());
        self.state.output_power.global = Some(
            self.display
                .handle()
                .create_global::<State, manager::ZwlrOutputPowerManagerV1, _>(1, Manager),
        );
        self.state.output_power.powered = false;
    }

    /// Current backend-confirmed state. Input and logical output membership are
    /// independent: a dark output can still deliver activity to a power policy.
    pub fn output_powered(&self) -> bool {
        self.state.output.is_some() && self.state.output_power.powered
    }

    /// Requested rendering admission. Initial output publication also needs a
    /// repaint before the backend can report the output as powered.
    pub fn output_power_enabled(&self) -> bool {
        self.state.output_power.enabled
    }

    /// Latest accepted desired state, retained until it is actually established.
    /// A busy KMS flip or inactive seat must defer it without polling.
    pub fn output_power_request(&self) -> Option<bool> {
        (self.state.output.is_some() && self.state.output_power.pending)
            .then_some(self.state.output_power.enabled)
    }

    /// Confirm a successful scanout clear or completed frame, never merely the
    /// request to enable rendering. A later opposite request remains pending.
    pub fn set_output_powered(&mut self, powered: bool) {
        let power = &mut self.state.output_power;
        if power.global.is_none() || self.state.output.is_none() {
            return;
        }
        if powered == power.enabled {
            power.pending = false;
        }
        if power.powered != powered {
            power.powered = powered;
            let mode = if powered {
                control::Mode::On
            } else {
                control::Mode::Off
            };
            for control in power.controls.values() {
                control.mode(mode);
            }
        }
        if !powered {
            self.state.idle.clear_visibility();
        }
    }

    /// A backend failure invalidates existing controllers. Retain the backend's
    /// unchanged rendering admission, which can differ from displayed power
    /// while an enabling frame is still in flight.
    pub fn fail_output_power(&mut self, enabled: bool) {
        let power = &mut self.state.output_power;
        power.retire_controls();
        power.enabled = enabled;
        power.pending = false;
        self.state.refresh_window_suspensions();
        self.state.refresh_output_captures();
    }
}

impl GlobalDispatch2<manager::ZwlrOutputPowerManagerV1, State> for Manager {
    fn can_view(&self, client: &Client) -> bool {
        super::ClientState::is_unrestricted(client)
    }
    fn bind(
        &self,
        _: &mut State,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::ZwlrOutputPowerManagerV1>,
        data: &mut DataInit<'_, State>,
    ) {
        data.init(resource, Manager);
    }
}

impl Dispatch2<manager::ZwlrOutputPowerManagerV1, State> for Manager {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        _: &manager::ZwlrOutputPowerManagerV1,
        request: manager::Request,
        _: &DisplayHandle,
        data: &mut DataInit<'_, State>,
    ) {
        match request {
            manager::Request::GetOutputPower { id, output } => {
                let control = data.init(id, Control);
                if !state.output.as_ref().is_some_and(|current| {
                    Output::from_resource(&output).as_ref() == Some(&current.output)
                }) {
                    control.failed();
                    return;
                }
                let power = &mut state.output_power;
                control.mode(if power.powered {
                    control::Mode::On
                } else {
                    control::Mode::Off
                });
                power.controls.insert(control.id(), control);
            }
            manager::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch2<control::ZwlrOutputPowerV1, State> for Control {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &control::ZwlrOutputPowerV1,
        request: control::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            control::Request::SetMode { mode } => {
                if !state.output_power.controls.contains_key(&resource.id()) {
                    return;
                }
                let enabled = match mode {
                    WEnum::Value(control::Mode::On) => true,
                    WEnum::Value(control::Mode::Off) => false,
                    _ => {
                        resource
                            .post_error(control::Error::InvalidMode, "invalid output power mode");
                        return;
                    }
                };
                state.output_power.enabled = enabled;
                if !enabled {
                    state.suspend_gamma();
                    state.finish_motion();
                } else {
                    state.resume_gamma();
                }
                state.output_power.pending = true;
                state.refresh_window_suspensions();
                state.refresh_output_captures();
                state.output_update = true;
            }
            control::Request::Destroy => (),
            _ => unreachable!(),
        }
    }

    fn destroyed(&self, state: &mut State, _: ClientId, resource: &control::ZwlrOutputPowerV1) {
        state.output_power.controls.remove(&resource.id());
    }
}
