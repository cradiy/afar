use std::{io, sync::mpsc::TrySendError};

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols_wlr::gamma_control::v1::server::{
            zwlr_gamma_control_manager_v1 as manager, zwlr_gamma_control_v1 as control,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
            backend::{ClientId, GlobalId},
            protocol::wl_output::WlOutput,
        },
    },
};

use super::{InputActivity, ObjectId, Resource, State, WaylandServer};
use crate::backend::GammaDevice;

mod reader;
use reader::{Job, Reader};

#[derive(Default)]
pub(super) struct Gamma {
    global: Option<GlobalId>,
    backend: Option<Backend>,
    controller: Option<Controller>,
    reader: Option<Reader>,
    sequence: u64,
}

struct Backend {
    output: Output,
    device: GammaDevice,
    restore_needed: bool,
}
struct Controller {
    resource: control::ZwlrGammaControlV1,
    latest: u64,
    table: Option<Vec<u16>>,
    pending: bool,
}

impl Gamma {
    fn restore(&mut self) {
        if let Some(backend) = &mut self.backend
            && backend.restore_needed
        {
            match backend.device.restore() {
                Ok(()) => backend.restore_needed = false,
                Err(error) => {
                    log::warn!(target: "afar::gamma", "Cannot restore original output gamma: {error}")
                }
            }
        }
    }
    fn fail_controller(&mut self) {
        if let Some(controller) = self.controller.take() {
            controller.resource.failed();
        }
    }
}

impl WaylandServer {
    /// Associate verified hardware gamma with the current output. A nested
    /// backend must not install this global. Client fd reads use one bounded worker.
    pub fn enable_gamma_control(&mut self, device: GammaDevice) -> io::Result<()> {
        let output = self
            .state
            .outputs
            .focused()
            .expect("gamma belongs to a published output")
            .output
            .clone();
        if self
            .state
            .gamma
            .backend
            .as_ref()
            .is_some_and(|backend| backend.output == output)
        {
            return Ok(());
        }
        self.state.retire_gamma();
        if self.state.gamma.reader.is_none() {
            let reader = Reader::new()?;
            self.transport.watch(reader.as_fd())?;
            self.state.gamma.reader = Some(reader);
        }
        if self.state.gamma.global.is_none() {
            self.state.gamma.global = Some(
                self.display
                    .handle()
                    .create_global::<State, manager::ZwlrGammaControlManagerV1, _>(1, ()),
            );
        }
        self.state.gamma.backend = Some(Backend {
            output,
            device,
            restore_needed: false,
        });
        Ok(())
    }

    pub(super) fn resolve_gamma(&mut self) -> io::Result<()> {
        let Some(reader) = &mut self.state.gamma.reader else {
            return Ok(());
        };
        let results = reader.poll()?;
        for result in results {
            let Some(controller) = &mut self.state.gamma.controller else {
                continue;
            };
            if controller.resource.id() != result.control || !controller.resource.is_alive() {
                continue;
            }
            match result.table {
                Err(error) => controller
                    .resource
                    .post_error(control::Error::InvalidGamma, error.to_string()),
                Ok(table) if controller.latest == result.sequence => {
                    controller.table = Some(table);
                    controller.pending = true;
                }
                Ok(_) => (),
            }
        }
        Ok(())
    }
}

impl State {
    fn gamma_active(&self) -> bool {
        self.rendering_active
            && self.input_activity == InputActivity::Enabled
            && self
                .gamma
                .backend
                .as_ref()
                .and_then(|backend| self.outputs.get(&backend.output.downgrade()))
                .is_some_and(|output| output.power.enabled())
    }

    pub(super) fn suspend_gamma(&mut self) {
        self.gamma.restore();
        if let Some(controller) = &mut self.gamma.controller {
            controller.pending = controller.table.is_some();
        }
    }

    pub(super) fn resume_gamma(&mut self) {
        if self.gamma_active() {
            if self.gamma.controller.is_none() {
                self.gamma.restore();
            }
            self.refresh_gamma();
        }
    }

    pub(super) fn retire_output_gamma(&mut self, identity: &smithay::output::WeakOutput) {
        if self
            .gamma
            .backend
            .as_ref()
            .is_some_and(|backend| backend.output == *identity)
        {
            self.retire_gamma();
        }
    }

    pub(super) fn retire_gamma(&mut self) {
        self.gamma.fail_controller();
        self.gamma.restore();
        self.gamma.backend = None;
    }

    pub(super) fn refresh_gamma(&mut self) {
        let active = self.gamma_active();
        let gamma = &mut self.gamma;
        if gamma
            .controller
            .as_ref()
            .is_some_and(|controller| !controller.resource.is_alive())
        {
            gamma.controller = None;
            if active {
                gamma.restore();
            }
        }
        let Some(controller) = &mut gamma.controller else {
            return;
        };
        if !active || !controller.pending {
            return;
        }
        let table = controller
            .table
            .as_ref()
            .expect("pending gamma has an owned table");
        let backend = gamma
            .backend
            .as_mut()
            .expect("valid control owns its output backend");
        match backend.device.apply(table) {
            Ok(()) => {
                backend.restore_needed = true;
                controller.pending = false;
            }
            Err(error) => {
                log::warn!(target: "afar::gamma", "Cannot apply requested output gamma: {error}");
                gamma.fail_controller();
                gamma.restore();
            }
        }
    }

    fn gamma_control(
        &mut self,
        id: New<control::ZwlrGammaControlV1>,
        output: WlOutput,
        data: &mut DataInit<'_, Self>,
    ) {
        self.refresh_gamma();
        let resource = data.init(id, ());
        let size = self
            .gamma
            .backend
            .as_ref()
            .filter(|backend| {
                Output::from_resource(&output).as_ref() == Some(&backend.output)
                    && self.outputs.get(&backend.output.downgrade()).is_some()
            })
            .map(|backend| backend.device.size());
        if let Some(size) = size
            && self.gamma.controller.is_none()
        {
            resource.gamma_size(size as u32);
            self.gamma.controller = Some(Controller {
                resource,
                latest: 0,
                table: None,
                pending: false,
            });
        } else {
            resource.failed();
        }
    }
}

use std::os::fd::AsFd;

impl GlobalDispatch<manager::ZwlrGammaControlManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::ZwlrGammaControlManagerV1>,
        _: &(),
        data: &mut DataInit<'_, Self>,
    ) {
        data.init(resource, ());
    }
    fn can_view(client: Client, _: &()) -> bool {
        super::ClientState::is_unrestricted(&client)
    }
}
impl Dispatch<manager::ZwlrGammaControlManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &manager::ZwlrGammaControlManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        data: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetGammaControl { id, output } => {
                state.gamma_control(id, output, data)
            }
            manager::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
}
impl Dispatch<control::ZwlrGammaControlV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &control::ZwlrGammaControlV1,
        request: control::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !state
            .gamma
            .controller
            .as_ref()
            .is_some_and(|controller| controller.resource == *resource)
        {
            return;
        }
        match request {
            control::Request::SetGamma { fd } => {
                state.gamma.sequence = state
                    .gamma
                    .sequence
                    .checked_add(1)
                    .expect("gamma request sequence exhausted");
                let sequence = state.gamma.sequence;
                state.gamma.controller.as_mut().unwrap().latest = sequence;
                let size = state.gamma.backend.as_ref().unwrap().device.size();
                let job = Job {
                    control: resource.id(),
                    sequence,
                    size,
                    fd,
                };
                match state.gamma.reader.as_mut().unwrap().submit(job) {
                    Ok(()) => (),
                    Err(error) => {
                        if matches!(error, TrySendError::Disconnected(_)) {
                            log::error!(target: "afar::gamma", "Gamma table reader is unavailable");
                        }
                        state.gamma.fail_controller();
                        if state.gamma_active() {
                            state.gamma.restore();
                        }
                    }
                }
            }
            control::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &control::ZwlrGammaControlV1, _: &()) {
        if state
            .gamma
            .controller
            .as_ref()
            .is_some_and(|controller| controller.resource == *resource)
        {
            state.gamma.controller = None;
            if state.gamma_active() {
                state.gamma.restore();
            }
        }
    }
}
