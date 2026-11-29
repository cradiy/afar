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
    off_owner: Option<ObjectId>,
    powered: bool,
    enabled: bool,
    pending: bool,
}

impl OutputPower {
    pub(super) fn new(controlled: bool) -> Self {
        Self {
            controls: HashMap::new(),
            off_owner: None,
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
        self.off_owner = None;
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
        self.outputs
            .focused()
            .is_some_and(|output| output.power.enabled())
    }

    fn apply_output_power_enabled(&mut self, identity: &WeakOutput, enabled: bool) {
        let Some(output) = self.outputs.get_mut(identity) else {
            return;
        };
        if output.power.enabled != enabled {
            output.invalidate_frames();
        }
        output.power.enabled = enabled;
        output.power.pending = true;
        if !enabled {
            self.suspend_gamma();
            self.finish_motion();
        } else {
            self.resume_gamma();
        }
        self.refresh_window_suspensions();
        self.refresh_output_captures();
        self.output_update = true;
    }
}

impl WaylandServer {
    /// Advertise standard output power control only when the owner can clear
    /// scanout and report actual KMS presentation. Call before publishing output.
    pub fn enable_output_power(&mut self) {
        assert!(self.state.output_power.global.is_none());
        assert!(self.state.outputs.is_empty());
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
            .outputs
            .get(identity)
            .is_some_and(|output| output.power.powered)
    }

    /// Requested rendering admission. Initial output publication also needs a
    /// repaint before the backend can report the output as powered.
    pub fn output_power_enabled(&self, identity: &WeakOutput) -> bool {
        self.state
            .outputs
            .get(identity)
            .is_some_and(|output| output.power.enabled())
    }

    /// Latest accepted desired state, retained until it is actually established.
    /// A busy KMS flip or inactive seat must defer it without polling.
    pub fn output_power_request(&self, identity: &WeakOutput) -> Option<bool> {
        let output = self.state.outputs.get(identity)?;
        output.power.pending.then_some(output.power.enabled)
    }

    /// Confirm a successful scanout clear or completed frame, never merely the
    /// request to enable rendering. A later opposite request remains pending.
    pub fn set_output_powered(&mut self, identity: &WeakOutput, powered: bool) {
        if self.state.output_power.global.is_none() {
            return;
        }
        let Some(output) = self.state.outputs.get_mut(identity) else {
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
            output.invalidate_frames();
            self.state.idle.clear_output_visibility(identity);
        }
    }

    /// A backend failure invalidates existing controllers. Retain the backend's
    /// unchanged rendering admission, which can differ from displayed power
    /// while an enabling frame is still in flight.
    pub fn fail_output_power(&mut self, identity: &WeakOutput, enabled: bool) {
        let Some(output) = self.state.outputs.get_mut(identity) else {
            return;
        };
        let power = &mut output.power;
        power.retire_controls();
        let changed = power.enabled != enabled;
        power.enabled = enabled;
        power.pending = false;
        if changed {
            output.invalidate_frames();
        }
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
                let Some(current) = identity
                    .as_ref()
                    .and_then(|identity| state.outputs.get_mut(identity))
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
                let Some(identity) = self.output.as_ref() else {
                    return;
                };
                let Some(output) = state.outputs.get_mut(identity) else {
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
                output.power.off_owner = (!enabled).then(|| resource.id());
                state.apply_output_power_enabled(identity, enabled);
            }
            control::Request::Destroy => {
                if let Some(output) = self
                    .output
                    .as_ref()
                    .and_then(|identity| state.outputs.get_mut(identity))
                {
                    output.power.controls.remove(&resource.id());
                    if output.power.off_owner.as_ref() == Some(&resource.id()) {
                        output.power.off_owner = None;
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(&self, state: &mut State, _: ClientId, resource: &control::ZwlrOutputPowerV1) {
        let Some(identity) = self.output.as_ref() else {
            return;
        };
        // Explicit `destroy` removes the control first; an active entry still
        // owning `Off` here means the client disconnected unexpectedly.
        let restore = {
            let Some(output) = state.outputs.get_mut(identity) else {
                return;
            };
            let active = output.power.controls.remove(&resource.id()).is_some();
            let owned_off = output.power.off_owner.as_ref() == Some(&resource.id());
            if owned_off {
                output.power.off_owner = None;
            }
            active && owned_off && !output.power.enabled
        };
        if restore {
            state.apply_output_power_enabled(identity, true);
        }
    }
}
