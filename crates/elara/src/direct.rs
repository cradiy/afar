use std::{ffi::OsString, io, mem::ManuallyDrop, path::PathBuf, process::Stdio, time::Duration};

use calloop::{
    Dispatcher, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
    generic::Generic,
    ping::{Ping, make_ping},
    signals::{Signal, Signals},
};
use elara_core::{
    backend::{
        DirectDeviceSource, DirectFrame, DirectFrameError, DrmDeviceEvent, DrmDeviceSource,
        DrmProbe, FrameCompletion, KmsOutputId, SeatInputSource, SeatSession,
    },
    wayland::{OutputDescription, WaylandServer, WaylandSource, XWaylandEvent, XWaylandOptions},
};
use smithay::backend::{
    drm::{DrmDeviceFd, DrmNode, NodeType},
    session::Event as SeatEvent,
};

use crate::{
    Result,
    cursor::NativeCursor,
    policy::DesktopPolicy,
    services::{DesktopService, ServiceKind},
};
mod bindings;
mod device;
mod input;
mod power;
mod render;
mod teardown;
use bindings::VtBindings;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceState {
    Connected,
    Removed,
    Retiring,
}

struct Device {
    probe: DrmProbe,
    graphics: Dispatcher<'static, DirectDeviceSource, Session>,
    graphics_token: RegistrationToken,
    discovery_token: RegistrationToken,
    output: Option<(KmsOutputId, OutputDescription)>,
    state: DeviceState,
    fd: DrmDeviceFd,
}

enum FailedFrame {
    Completion(Box<FrameCompletion<DirectFrame>>),
    // An unfenced scene must survive a fatal quiescence failure without
    // releasing buffers the GPU may still be reading.
    Frame(ManuallyDrop<DirectFrameError>),
}

struct Session {
    launcher: Dispatcher<'static, crate::launch::Launcher, Self>,
    handle: LoopHandle<'static, Self>,
    signal: LoopSignal,
    wayland: Dispatcher<'static, WaylandSource, Self>,
    wayland_token: Option<RegistrationToken>,
    seat: SeatSession,
    seat_token: Option<RegistrationToken>,
    devices: Option<(
        Dispatcher<'static, DrmDeviceSource, Self>,
        RegistrationToken,
    )>,
    input: Option<(
        Dispatcher<'static, SeatInputSource, Self>,
        RegistrationToken,
    )>,
    device: Option<Device>,
    identity: OsString,
    candidate: Option<(rustix::fs::Dev, PathBuf)>,
    presentation_clock: Option<rustix::time::ClockId>,
    connector: device::ConnectorSelection,
    redraw_ping: Ping,
    flight: Option<RegistrationToken>,
    render_waiting: bool,
    failed_frame: Option<FailedFrame>,
    cursor: Option<NativeCursor>,
    cursor_timer: Option<RegistrationToken>,
    input_method: Option<DesktopService>,
    shell: Option<DesktopService>,
    input_method_token: Option<RegistrationToken>,
    shell_token: Option<RegistrationToken>,
    configuration: Dispatcher<'static, crate::config::reload::ReloadSource, Self>,
    policy: DesktopPolicy,
    bindings: VtBindings,
    pointer_initialized: bool,
    active: bool,
    closing: bool,
    control_token: Option<RegistrationToken>,
    observations: crate::control::Observations,
    failure: Option<Box<dyn std::error::Error>>,
}

pub(super) fn run(
    options: crate::startup::SessionOptions,
    path: PathBuf,
    connector: String,
) -> Result<()> {
    let crate::startup::SessionOptions {
        socket,
        input_method,
        shell,
        xwayland,
        configuration,
        control,
    } = options;
    let control_path = control.path().to_owned();
    let crate::config::Startup {
        settings,
        selection,
    } = configuration;
    if !path.is_absolute() {
        return Err(
            io::Error::other("--drm-device must be an absolute primary DRM device path").into(),
        );
    }
    let target = DrmNode::from_path(&path)?;
    if target.ty() != NodeType::Primary {
        return Err(io::Error::other("--drm-device requires a primary DRM node").into());
    }
    let identity = device::identity(target.dev_id())?;
    let cursor = NativeCursor::load()?;
    let mut server = WaylandServer::new()?;
    server.initialize_background_effects();
    server.enable_motion();
    let mut observations = crate::control::Observations::new(&mut server, control.publisher());
    server.enable_toplevel_drag();
    let bindings = VtBindings::new(server.physical_keyboard_keymap())?;
    server.set_rendering_active(false);
    server.set_input_active(false);
    server.enable_relative_pointer();
    server.enable_pointer_gestures();
    server.enable_pointer_constraints();
    server.enable_session_lock();
    server.enable_output_power();
    let policy = DesktopPolicy::new(&mut server, settings)?;
    let repeat_fd = policy.repeat_fd().try_clone_to_owned()?;
    let edge_scroll_fd = policy.edge_scroll_fd().try_clone_to_owned()?;
    let mut source = WaylandSource::bind_absolute(server, socket.clone())?;
    let input_method = input_method
        .map(|executable| {
            DesktopService::spawn(
                source.server_mut(),
                &executable,
                ServiceKind::InputMethod,
                &control_path,
            )
        })
        .transpose()?;
    let shell = shell
        .map(|executable| {
            DesktopService::spawn(
                source.server_mut(),
                &executable,
                ServiceKind::Shell,
                &control_path,
            )
        })
        .transpose()?;
    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP])?;
    let launcher = crate::launch::Launcher::new(socket.clone(), control_path.clone())?;
    let (seat, seat_source) = SeatSession::new()?;
    let devices = DrmDeviceSource::new(&seat.seat())?;
    if !devices.device_list().any(|(id, _)| id == target.dev_id()) {
        return Err(io::Error::other(format!(
            "{} is not a DRM device on seat {}",
            path.display(),
            seat.seat()
        ))
        .into());
    }
    let mut event_loop = EventLoop::<Session>::try_new()?;
    let handle = event_loop.handle();
    let launcher = Dispatcher::new(launcher, |event, _, session: &mut Session| {
        crate::launch::complete(&session.handle, event, &session.observations)
    });
    handle.register_dispatcher(launcher.clone())?;
    let control_token = control.register(
        &handle,
        elara_control::Backend::Direct,
        |request, reply, session: &mut Session| session.dispatch_control(request, reply),
    )?;
    let (redraw_ping, redraw_source) = make_ping()?;
    let wayland = Dispatcher::new(source, |event, server, session: &mut Session| {
        if session.closing {
            return Ok(PostAction::Continue);
        }
        if event.xwayland_update {
            while let Some(event) = server.take_xwayland_event() {
                match event {
                    XWaylandEvent::Ready {
                        display,
                        xauthority,
                    } => {
                        log::info!(
                            "XWayland ready: DISPLAY={display} XAUTHORITY={}",
                            xauthority.display()
                        );
                        session
                            .launcher
                            .as_source_mut()
                            .set_xwayland(Some((display, xauthority)));
                    }
                    XWaylandEvent::Exited { status, reason } => {
                        session.launcher.as_source_mut().set_xwayland(None);
                        log::info!("XWayland exited: {status} ({reason:?})")
                    }
                }
            }
        }
        let result = session.update(server, event.placement_update, event.output_update);
        if let Err(error) = result {
            session.fail(error);
        }
        Ok(PostAction::Continue)
    });
    let configuration = Dispatcher::new(
        crate::config::reload::ReloadSource::new(selection)?,
        |event, _, session: &mut Session| {
            if session.closing {
                return Ok(());
            }
            let source = session.wayland.clone();
            let mut source = source.as_source_mut();
            session.observations.configuration_event(
                event,
                source.server_mut(),
                &mut session.policy,
            )?;
            Ok(())
        },
    );
    observations.configuration_requested(configuration.as_source_ref().generation(), &policy, None);
    handle.register_dispatcher(configuration.clone())?;
    let mut session = Session {
        launcher,
        handle: handle.clone(),
        signal: event_loop.get_signal(),
        wayland,
        wayland_token: None,
        seat,
        seat_token: None,
        devices: None,
        input: None,
        device: None,
        identity,
        candidate: Some((target.dev_id(), path)),
        presentation_clock: None,
        connector: device::ConnectorSelection::Requested(connector),
        redraw_ping,
        flight: None,
        render_waiting: false,
        failed_frame: None,
        cursor: Some(cursor),
        cursor_timer: None,
        input_method: None,
        shell: None,
        shell_token: None,
        input_method_token: None,
        policy,
        configuration,
        bindings,
        pointer_initialized: false,
        active: false,
        closing: false,
        control_token: Some(control_token),
        observations,
        failure: None,
    };
    let start = (|| -> Result<()> {
        session.wayland_token = Some(handle.register_dispatcher(session.wayland.clone())?);
        if let Some((process, fd)) = input_method {
            session.input_method = Some(process);
            session.input_method_token = Some(
                handle
                    .insert_source(
                        Generic::new(fd, Interest::READ, Mode::Level),
                        |_, _, session| {
                            let status = session.input_method.as_mut().unwrap().stop()?;
                            session.input_method = None;
                            session.input_method_token = None;
                            log::info!("Input method exited: {}", status.unwrap());
                            Ok(PostAction::Remove)
                        },
                    )
                    .map_err(|error| error.error)?,
            );
        }
        if let Some((process, fd)) = shell {
            session.shell = Some(process);
            session.shell_token = Some(
                handle
                    .insert_source(
                        Generic::new(fd, Interest::READ, Mode::Level),
                        |_, _, session| {
                            let status = session.shell.as_mut().unwrap().stop()?;
                            session.shell = None;
                            session.shell_token = None;
                            log::info!("Shell exited: {}", status.unwrap());
                            Ok(PostAction::Remove)
                        },
                    )
                    .map_err(|error| error.error)?,
            );
        }
        session.seat_token = Some(
            handle
                .insert_source(seat_source, |event, _, session| {
                    if !session.closing
                        && let Err(error) = session.seat_event(event)
                    {
                        session.fail(error);
                    }
                })
                .map_err(|error| error.error)?,
        );
        let devices = Dispatcher::new(devices, |event, _, session: &mut Session| {
            if session.closing {
                return;
            }
            match event {
                DrmDeviceEvent::Added { device_id, path } => {
                    if device::identity(device_id)
                        .is_ok_and(|identity| identity == session.identity)
                    {
                        if session
                            .device
                            .as_ref()
                            .is_some_and(|device| device.state == DeviceState::Connected)
                        {
                            session.request_detach();
                        }
                        session.candidate = Some((device_id, path));
                        session.redraw_ping.ping();
                    }
                }
                DrmDeviceEvent::Removed { device_id } => {
                    if session
                        .candidate
                        .as_ref()
                        .is_some_and(|(id, _)| *id == device_id)
                    {
                        session.candidate = None;
                    }
                    if session.device.as_ref().is_some_and(|device| {
                        device.probe.node().dev_id() == device_id
                            && device.state == DeviceState::Connected
                    }) {
                        session.request_detach();
                    }
                }
                _ => (),
            }
        });
        let token = handle.register_dispatcher(devices.clone())?;
        session.devices = Some((devices, token));
        handle
            .insert_source(redraw_source, |(), _, session| {
                if !session.closing
                    && let Err(error) = session.maintain_device().and_then(|()| session.draw())
                {
                    session.graphics_failed(error);
                }
            })
            .map_err(|error| error.error)?;
        for fd in [repeat_fd, edge_scroll_fd] {
            handle
                .insert_source(
                    Generic::new(fd, Interest::READ, Mode::Level),
                    |_, _, session| {
                        if !session.closing {
                            let source = session.wayland.clone();
                            let mut source = source.as_source_mut();
                            if let Err(error) = session.update(source.server_mut(), false, false) {
                                session.fail(error);
                            }
                        }
                        Ok(PostAction::Continue)
                    },
                )
                .map_err(|error| error.error)?;
        }
        handle
            .insert_source(signals, |event, _, session| {
                if session.closing {
                    return;
                }
                if event.signal() == Signal::SIGHUP {
                    let candidate = session.configuration.as_source_mut().reload();
                    session
                        .observations
                        .configuration_requested(candidate, &session.policy, None);
                    session.policy.discard_pending_configuration();
                    if let Err(error) = session.publish_control() {
                        session.fail(error.into());
                    }
                } else {
                    session.close();
                }
            })
            .map_err(|error| error.error)?;
        if xwayland {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR")
                .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
            session
                .wayland
                .as_source_mut()
                .server_mut()
                .start_xwayland(XWaylandOptions {
                    executable: "Xwayland".into(),
                    runtime_directory: runtime.into(),
                    startup_timeout: Duration::from_secs(5),
                    stderr: Stdio::inherit(),
                })?;
        }
        if session.seat.is_active() {
            session.seat_event(SeatEvent::ActivateSession)?;
        }
        Ok(())
    })();
    let result = match start {
        Ok(()) => {
            println!("WAYLAND_DISPLAY={}", socket.display());
            println!("ELARA_CONTROL_SOCKET={}", control_path.display());
            event_loop
                .run(None, &mut session, |session| {
                    if let Err(error) = session.publish_control() {
                        session.fail(error.into());
                    }
                })
                .map_err(Into::into)
        }
        Err(error) => Err(error),
    };
    log::debug!("Stopping standalone session");
    session.close();
    let cleanup = session.cleanup();
    if cleanup.is_ok() {
        log::debug!("Retiring outstanding seat device leases");
        while session.seat.needs_device_retirement() {
            if let Err(error) = event_loop.dispatch(None, &mut session) {
                session.failure.get_or_insert(error.into());
                break;
            }
        }
        log::debug!("Seat device retirement loop exited");
    }
    if let Some(token) = session.seat_token.take() {
        handle.remove(token);
    }
    if let Some(error) = session.failure.take() {
        return Err(error);
    }
    result?;
    cleanup
}

impl Session {
    fn launch_shortcuts(&mut self) -> io::Result<()> {
        let launcher = self.launcher.clone();
        let mut launcher = launcher.as_source_mut();
        while let Some(argv) = self.policy.take_spawn() {
            launcher.request(argv, None)?;
        }
        Ok(())
    }

    fn publish_control(&mut self) -> io::Result<()> {
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let configuration = self.configuration.clone();
        let configuration = configuration.as_source_ref();
        self.observations
            .sync(source.server_mut(), &self.policy, &configuration)
    }

    fn dispatch_control(
        &mut self,
        request: elara_control::Request,
        responder: elara_control::Responder,
    ) -> io::Result<()> {
        if matches!(request.method.as_str(), "config.check" | "config.reload") {
            let wayland = self.wayland.clone();
            let mut wayland = wayland.as_source_mut();
            let configuration = self.configuration.clone();
            let mut configuration = configuration.as_source_mut();
            if let Err(error) = self.observations.configuration_request(
                request,
                responder,
                wayland.server_mut(),
                &mut self.policy,
                &mut configuration,
            ) {
                self.fail(error.into());
            }
            return Ok(());
        }
        match self.control_request(request) {
            Ok(crate::control::Response::Immediate(value)) => responder.respond(Ok(value)),
            Ok(crate::control::Response::Spawn(argv)) => {
                self.launcher.as_source_mut().request(argv, Some(responder))
            }
            Err(error) => responder.respond(Err(error)),
        }
    }

    fn control_request(
        &mut self,
        request: elara_control::Request,
    ) -> std::result::Result<crate::control::Response, elara_control::Failure> {
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        let processed = {
            let configuration = self.configuration.clone();
            let configuration = configuration.as_source_ref();
            self.observations
                .begin(request, server, &mut self.policy, &configuration)?
        };
        let result = match processed {
            crate::control::Processed::Snapshot(snapshot) => {
                return Ok(crate::control::Response::Immediate(snapshot));
            }
            crate::control::Processed::Spawn(argv) => {
                return Ok(crate::control::Response::Spawn(argv));
            }
            crate::control::Processed::Mutation(result) => result,
        };
        let output = server.take_output_update();
        if let Err(error) = self.update(server, false, output) {
            let message = error.to_string();
            self.fail(error);
            return Err(elara_control::Failure::new("internal_error", message));
        }
        let configuration = self.configuration.clone();
        let configuration = configuration.as_source_ref();
        if let Err(error) = self.observations.sync(server, &self.policy, &configuration) {
            let message = error.to_string();
            self.fail(error.into());
            return Err(elara_control::Failure::new("internal_error", message));
        }
        self.observations
            .finish(result)
            .map(crate::control::Response::Immediate)
    }

    fn close(&mut self) {
        self.closing = true;
        if let Some(token) = self.control_token.take() {
            self.handle.remove(token);
        }
        self.active = false;
        self.signal.stop();
        self.cancel_cursor_timer();
    }

    fn fail(&mut self, error: Box<dyn std::error::Error>) {
        self.failure.get_or_insert(error);
        self.close();
    }

    fn queue_render(&mut self) {
        if self.flight.is_some() {
            self.render_waiting = true;
        } else {
            self.redraw_ping.ping();
        }
    }

    fn redraw(&mut self) {
        if self.device.as_ref().is_some_and(|device| {
            device
                .graphics
                .as_source_mut()
                .device_mut()
                .request_update()
        }) {
            self.queue_render();
        }
    }

    fn update(&mut self, server: &mut WaylandServer, placement: bool, output: bool) -> Result<()> {
        if self.has_no_scanout() && server.output_configuration().is_none() {
            server.confirm_headless_session_lock();
        }
        if let Some(graphics) = self
            .device
            .as_ref()
            .filter(|device| device.state == DeviceState::Connected)
            .map(|device| device.graphics.clone())
        {
            let mut graphics = graphics.as_source_mut();
            if self.apply_output_power(graphics.device_mut(), server) {
                self.queue_render();
            }
        }
        let imported = if let Some(device) = self
            .device
            .as_ref()
            .filter(|device| device.state == DeviceState::Connected)
        {
            let mut graphics = device.graphics.as_source_mut();
            if graphics.device().kms().is_active() {
                server.prepare_dmabuf_imports(graphics.device_mut().renderer())?
            } else {
                0
            }
        } else {
            0
        };
        if server.take_placement_update() || placement {
            self.policy.reconcile_windows(server, self.active);
        }
        let commands = self.policy.dispatch_shortcuts(server)?;
        self.launch_shortcuts()?;
        if commands {
            self.policy.recover_windows(server);
        }
        if output || imported > 0 || commands {
            self.redraw();
        }
        server.flush()?;
        if let Some((input, _)) = &self.input {
            input.as_source_mut().set_led_state(server.keyboard_leds());
        }
        Ok(())
    }
}
