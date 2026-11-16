use std::collections::HashMap;

use smithay::{
    output::{Output, WeakOutput},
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

#[derive(Default)]
pub(super) struct Power {
    global: Option<GlobalId>,
}

impl Power {
    pub(super) fn available(&self) -> bool {
        self.global.is_some()
    }
}

pub(super) struct OutputPower {
    controls: HashMap<ObjectId, control::ZwlrOutputPowerV1>,
    powered: bool,
    enabled: bool,
    pending: bool,
}

impl OutputPower {
    pub(super) fn new(controlled: bool) -> Self {
        Self {
            controls: HashMap::new(),
            powered: !controlled,
            enabled: true,
            pending: controlled,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn replacing(mut self, controlled: bool) -> Self {
        self.retire_controls();
        self.pending = controlled;
        self
    }

    fn retire_controls(&mut self) {
        for (_, control) in self.controls.drain() {
            control.failed();
        }
    }
}

impl Drop for OutputPower {
    fn drop(&mut self) {
        self.retire_controls();
    }
}

pub(super) struct Manager;
pub(super) struct Control {
    output: Option<WeakOutput>,
}

impl State {
    pub(super) fn output_power_enabled(&self) -> bool {
        self.output
            .as_ref()
            .is_some_and(|output| output.power.enabled())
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
    }

    /// Current backend-confirmed state. Input and logical output membership are
    /// independent: a dark output can still deliver activity to a power policy.
    pub fn output_powered(&self, identity: &WeakOutput) -> bool {
        self.state
            .output
            .as_ref()
            .is_some_and(|output| output.output == *identity && output.power.powered)
    }

    /// Requested rendering admission. Initial output publication also needs a
    /// repaint before the backend can report the output as powered.
    pub fn output_power_enabled(&self, identity: &WeakOutput) -> bool {
        self.state
            .output
            .as_ref()
            .is_some_and(|output| output.output == *identity && output.power.enabled())
    }

    /// Latest accepted desired state, retained until it is actually established.
    /// A busy KMS flip or inactive seat must defer it without polling.
    pub fn output_power_request(&self, identity: &WeakOutput) -> Option<bool> {
        let output = self
            .state
            .output
            .as_ref()
            .filter(|output| output.output == *identity)?;
        output.power.pending.then_some(output.power.enabled)
    }

    /// Confirm a successful scanout clear or completed frame, never merely the
    /// request to enable rendering. A later opposite request remains pending.
    pub fn set_output_powered(&mut self, identity: &WeakOutput, powered: bool) {
        if self.state.output_power.global.is_none() {
            return;
        }
        let Some(output) = self
            .state
            .output
            .as_mut()
            .filter(|output| output.output == *identity)
        else {
            return;
        };
        let power = &mut output.power;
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
    pub fn fail_output_power(&mut self, identity: &WeakOutput, enabled: bool) {
        let Some(output) = self
            .state
            .output
            .as_mut()
            .filter(|output| output.output == *identity)
        else {
            return;
        };
        let power = &mut output.power;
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
                let identity = Output::from_resource(&output).map(|output| output.downgrade());
                let control = data.init(
                    id,
                    Control {
                        output: identity.clone(),
                    },
                );
                let Some(current) = state
                    .output
                    .as_mut()
                    .filter(|current| identity.as_ref() == Some(&current.output.downgrade()))
                else {
                    control.failed();
                    return;
                };
                let power = &mut current.power;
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
                let Some(output) = state
                    .output
                    .as_mut()
                    .filter(|output| self.output.as_ref() == Some(&output.output.downgrade()))
                else {
                    return;
                };
                if !output.power.controls.contains_key(&resource.id()) {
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
                output.power.enabled = enabled;
                output.power.pending = true;
                if !enabled {
                    state.suspend_gamma();
                    state.finish_motion();
                } else {
                    state.resume_gamma();
                }
                state.refresh_window_suspensions();
                state.refresh_output_captures();
                state.output_update = true;
            }
            control::Request::Destroy => (),
            _ => unreachable!(),
        }
    }

    fn destroyed(&self, state: &mut State, _: ClientId, resource: &control::ZwlrOutputPowerV1) {
        if let Some(output) = state
            .output
            .as_mut()
            .filter(|output| self.output.as_ref() == Some(&output.output.downgrade()))
        {
            output.power.controls.remove(&resource.id());
        }
    }
}
