use std::{
    collections::HashMap, io, mem::ManuallyDrop, path::PathBuf, process::Stdio, time::Duration,
};

use afar_core::{
    backend::{
        DirectDeviceSource, DirectFrame, DirectFrameError, DrmDeviceEvent, DrmDeviceSource,
        DrmProbe, FrameCompletion, KmsOutputId, SeatInputSource, SeatSession,
    },
    wayland::{OutputDescription, WaylandServer, WaylandSource, XWaylandEvent, XWaylandOptions},
};
use calloop::{
    Dispatcher, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
    generic::Generic,
    ping::{Ping, make_ping},
    signals::{Signal, Signals},
};
use smithay::backend::{drm::DrmDeviceFd, session::Event as SeatEvent};

use crate::{Result, cursor::NativeCursor, policy::DesktopPolicy};
mod bindings;
mod device;
mod input;
mod output_configuration;
mod output_layout;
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
    snapshot: Option<afar_core::backend::DrmOutputSnapshot>,
    plan: Option<afar_core::backend::CrtcPlan>,
    order: Vec<smithay::reexports::drm::control::connector::Handle>,
    graphics: Dispatcher<'static, DirectDeviceSource, Session>,
    graphics_token: RegistrationToken,
    discovery_token: RegistrationToken,
    outputs: HashMap<smithay::reexports::drm::control::connector::Handle, Output>,
    state: DeviceState,
    fd: DrmDeviceFd,
}

#[derive(Default)]
struct Output {
    binding: Option<OutputBinding>,
    flight: Option<RegistrationToken>,
    cursor_timer: Option<RegistrationToken>,
}

struct OutputBinding {
    // A paused mode replacement retains the logical output until KMS can bind again.
    kms: Option<KmsOutputId>,
    description: OutputDescription,
    identity: smithay::output::WeakOutput,
    desktop_enabled: bool,
    internal: bool,
    lid_disabled: bool,
    configured_enabled: Option<bool>,
}

impl Device {
    fn frames_pending(&self) -> bool {
        self.outputs.values().any(|output| output.flight.is_some())
    }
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
    identity: device::Identity,
    candidate: Option<(rustix::fs::Dev, PathBuf)>,
    presentation_clock: Option<rustix::time::ClockId>,
    connector: device::ConnectorSelection,
    redraw_ping: Ping,
    failed_frame: Option<FailedFrame>,
    cursor: Option<NativeCursor>,
    configuration: Dispatcher<'static, crate::config::reload::ReloadSource, Self>,
    policy: DesktopPolicy,
    gpu_state: crate::startup::GpuSessionState,
    bindings: VtBindings,
    pointer_initialized: bool,
    active: bool,
    lid_closed: bool,
    lid_pending: bool,
    closing: bool,
    control_token: Option<RegistrationToken>,
    observations: crate::control::Observations,
    agent_screenshots: crate::control::AgentScreenshotQueue,
    agent_waits: crate::control::AgentWaitQueue,
    agent_clipboards: crate::control::AgentClipboardQueue,
    failure: Option<Box<dyn std::error::Error>>,
}

pub(super) fn run(
    options: crate::startup::SessionOptions,
    path: Option<PathBuf>,
    connectors: Vec<String>,
) -> Result<()> {
    let connector = device::ConnectorSelection::new(connectors)?;
    let crate::startup::SessionOptions {
        socket,
        xwayland,
        configuration,
        control,
        gpu_override,
    } = options;
    let control_path = control.path().to_owned();
    let crate::config::Startup {
        settings,
        selection,
    } = configuration;
    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP])?;
    let (seat, seat_source) = SeatSession::new()?;
    let seat_name = seat.seat();
    let devices = DrmDeviceSource::new(&seat_name)?;
    let (device_id, path) = device::select_device(&devices, &seat_name, path)?;
    let identity = device::identity(device_id)?;
    log::info!("Selected DRM device {} on seat {seat_name}", path.display());
    let cursor = NativeCursor::load(settings.cursor.theme.as_deref(), settings.cursor.size)?;
    let mut server = WaylandServer::new()?;
    crate::startup::enable_window_sessions(&mut server, "direct");
    server.initialize_background_effects();
    server.enable_output_management();
    server.enable_output_positioning();
    server.enable_output_hardware_changes();
    server.enable_motion();
    server.defer_initial_configure();
    let mut observations = crate::control::Observations::new(&mut server, control.publisher());
    if let Some(dir) = control_path.parent() {
        observations.set_agent_socket_dir(dir.to_path_buf());
    }
    server.enable_toplevel_drag();
    server.set_rendering_active(false);
    server.set_input_active(false);
    server.enable_relative_pointer();
    server.enable_pointer_gestures();
    server.enable_pointer_constraints();
    server.enable_pointer_warp();
    server.enable_session_lock();
    server.enable_output_power();
    let mut startup = settings.startup.to_vec();
    if settings.autostart {
        let entries = crate::autostart::discover();
        log::info!("Discovered {} XDG autostart application(s)", entries.len());
        startup.extend(entries);
    }
    let gpu_state = crate::startup::GpuSessionState::new(&settings.gpu, gpu_override);
    let initial_gpu_policy = gpu_state.launch_policy(&settings.gpu);
    let policy = DesktopPolicy::new(&mut server, settings)?;
    let bindings = VtBindings::new(server.physical_keyboard_keymap())?;
    let repeat_fd = policy.repeat_fd().try_clone_to_owned()?;
    let edge_scroll_fd = policy.edge_scroll_fd().try_clone_to_owned()?;
    let (source, socket) = socket.bind(server)?;
    log::info!("Bound Wayland socket {}", socket.display());
    let mut launcher = crate::launch::Launcher::new(socket.clone(), control_path.clone())?;
    launcher.set_gpu_policy(initial_gpu_policy);
    launcher.startup(startup, xwayland);
    let mut event_loop = EventLoop::<Session>::try_new()?;
    let handle = event_loop.handle();
    let _portal = crate::portal::install(
        &handle,
        policy.runtime_shortcuts(),
        policy.shortcut_settings(),
        |session: &mut Session, inhibited| {
            session
                .wayland
                .as_source_mut()
                .server_mut()
                .set_external_idle_inhibited(inhibited);
        },
    )?;
    let launcher = Dispatcher::new(launcher, |event, _, session: &mut Session| {
        crate::launch::complete(&session.handle, event, &session.observations)
    });
    handle.register_dispatcher(launcher.clone())?;
    let control_token = control.register(
        &handle,
        afar_control::Backend::Direct,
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
                            .set_xwayland(Some((display, xauthority)))?;
                    }
                    XWaylandEvent::Exited { status, reason } => {
                        session.launcher.as_source_mut().set_xwayland(None)?;
                        log::info!("XWayland exited: {status} ({reason:?})")
                    }
                }
            }
        }
        let result = session.update(server, event.placement_update, event.output_update);
        session.pace_agent_spaces(server);
        if let Err(error) = result {
            session.fail(error);
        }
        Ok(PostAction::Continue)
    });
    let configuration = Dispatcher::new(
        crate::config::reload::ReloadSource::new(selection)?,
        |event, validation, session: &mut Session| {
            if session.closing {
                return Ok(());
            }
            let previous_cursor = session.policy.cursor_config();
            let previous_gpu = session.policy.gpu_config();
            let source = session.wayland.clone();
            let mut source = source.as_source_mut();
            session.observations.configuration_event(
                event,
                validation,
                source.server_mut(),
                &mut session.policy,
            )?;
            let next_cursor = session.policy.cursor_config();
            let mut cursor_reloaded = false;
            if next_cursor.theme != previous_cursor.theme || next_cursor.size != previous_cursor.size
            {
                match NativeCursor::load(next_cursor.theme.as_deref(), next_cursor.size) {
                    Ok(cursor) => {
                        session.cursor = Some(cursor);
                        cursor_reloaded = true;
                    }
                    Err(error) => log::warn!("Cursor reload rejected: {error}"),
                }
            }
            let server = source.server_mut();
            let gpu_config = session.policy.gpu_config();
            if gpu_config != previous_gpu {
                session.gpu_state.clear_cli_override();
            }
            session.gpu_state.sync_after_config_change(&gpu_config);
            session
                .launcher
                .as_source_mut()
                .set_gpu_policy(session.gpu_state.launch_policy(&gpu_config));
            session.bindings.refresh(
                server.physical_keyboard_keymap(),
                server.physical_keyboard_modifiers(),
            )?;
            if let Some((input, _)) = &session.input {
                let mut input = input.as_source_mut();
                input.set_configuration(session.policy.input_configuration());
                input.set_led_state(server.keyboard_leds());
            }
            let output = server.take_output_update() || cursor_reloaded;
            if let Err(error) = session.update(server, true, output) {
                session.fail(error);
            }
            Ok(())
        },
    );
    observations.configuration_requested(configuration.as_source_ref().generation(), &policy, None);
    handle.register_dispatcher(configuration.clone())?;
    let lid_closed = input::read_hardware_lid_closed().unwrap_or(false);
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
        candidate: Some((device_id, path)),
        presentation_clock: None,
        connector,
        redraw_ping,
        failed_frame: None,
        cursor: Some(cursor),
        policy,
        gpu_state,
        configuration,
        bindings,
        pointer_initialized: false,
        active: false,
        lid_closed,
        lid_pending: lid_closed,
        closing: false,
        control_token: Some(control_token),
        observations,
        agent_screenshots: crate::control::AgentScreenshotQueue::default(),
        agent_waits: crate::control::AgentWaitQueue::default(),
        agent_clipboards: crate::control::AgentClipboardQueue::default(),
        failure: None,
    };
    let start = (|| -> Result<()> {
        session.wayland_token = Some(handle.register_dispatcher(session.wayland.clone())?);
        handle
            .insert_source(
                calloop::timer::Timer::from_duration(Duration::from_secs(1)),
                |_, _, session| {
                    if session.closing {
                        return calloop::timer::TimeoutAction::Drop;
                    }
                    let lid_changed = session.lid_closed
                        && session.seat.is_active()
                        && session.sync_lid_state_flag();
                    let source = session.wayland.clone();
                    let mut source = source.as_source_mut();
                    let server = source.server_mut();
                    if lid_changed
                        && let Err(error) = session.update(server, true, true)
                    {
                        drop(source);
                        session.fail(error);
                        return calloop::timer::TimeoutAction::Drop;
                    }
                    if server.has_idle_timeout_agent_spaces() {
                        let configuration = session.configuration.clone();
                        let configuration = configuration.as_source_ref();
                        if let Err(error) =
                            session.observations.sync(server, &session.policy, &configuration)
                        {
                            drop(source);
                            session.fail(error.into());
                            return calloop::timer::TimeoutAction::Drop;
                        }
                        session.pace_agent_spaces(server);
                        if server.take_output_update() {
                            drop(source);
                            session.redraw();
                        }
                    }
                    calloop::timer::TimeoutAction::ToDuration(Duration::from_secs(1))
                },
            )
            .map_err(|error| error.error)?;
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
                    && let Err(error) = session
                        .maintain_device()
                        .and_then(|()| session.finish_pending_outputs())
                        .and_then(|()| session.draw())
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
            println!("AFAR_CONTROL_SOCKET={}", control_path.display());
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
            .sync(source.server_mut(), &self.policy, &configuration)?;
        let fallback = self
            .observations
            .publish_switcher(source.server_mut(), &mut self.policy)?;
        drop(source);
        if fallback {
            self.redraw();
        }
        Ok(())
    }

    fn dispatch_control(
        &mut self,
        request: afar_control::Request,
        responder: afar_control::Responder,
    ) -> io::Result<()> {
        if matches!(
            request.method.as_str(),
            "shortcuts.register" | "shortcuts.unregister" | "shortcuts.check"
        ) {
            return self.policy.shortcut_request(request, responder);
        }
        if matches!(request.method.as_str(), "gpu.get" | "gpu.set_mode") {
            let wayland = self.wayland.clone();
            let mut wayland = wayland.as_source_mut();
            let configuration = self.configuration.clone();
            let mut configuration = configuration.as_source_mut();
            let reply = crate::control::gpu_request(
                &request,
                wayland.server(),
                &mut self.policy,
                &mut configuration,
                &mut self.gpu_state,
            );
            if reply.is_ok() && request.method == "gpu.set_mode" {
                let gpu_config = self.policy.gpu_config();
                self.launcher
                    .as_source_mut()
                    .set_gpu_policy(self.gpu_state.launch_policy(&gpu_config));
                if let Err(error) =
                    self.observations
                        .sync(wayland.server_mut(), &self.policy, &configuration)
                {
                    self.fail(error.into());
                }
            }
            return responder.respond(reply);
        }
        if matches!(
            request.method.as_str(),
            "config.check" | "config.reload" | "config.apply" | "config.get"
        ) {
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
        match self.control_request(request, responder.connection()) {
            Ok(crate::control::Response::Immediate(value)) => {
                responder.respond(Ok(value))?;
                let wayland = self.wayland.clone();
                let mut wayland = wayland.as_source_mut();
                self.pace_agent_spaces(wayland.server_mut());
                Ok(())
            }
            Ok(crate::control::Response::Spawn(argv, gpu)) => {
                self.launcher
                    .as_source_mut()
                    .request_with_gpu(argv, gpu, Some(responder))
            }
            Ok(crate::control::Response::AgentSpawn { socket, argv }) => self
                .launcher
                .as_source_mut()
                .request_isolated(socket, argv, Some(responder)),
            Ok(crate::control::Response::AgentScreenshot(shot)) => {
                let wayland = self.wayland.clone();
                let mut wayland = wayland.as_source_mut();
                let server = wayland.server_mut();
                let device = self.device.as_ref();
                self.agent_screenshots.request(
                    &self.handle,
                    server,
                    shot,
                    responder,
                    |server, space, path, advance_frame, clip| {
                        capture_direct_agent_screenshot(
                            device,
                            server,
                            space,
                            path,
                            advance_frame,
                            clip,
                        )
                    },
                    |session, id| session.finish_agent_screenshot_timeout(id),
                )?;
                self.pace_agent_spaces(server);
                Ok(())
            }
            Ok(crate::control::Response::AgentWait(wait)) => {
                let wayland = self.wayland.clone();
                let mut wayland = wayland.as_source_mut();
                let server = wayland.server_mut();
                self.agent_waits.request(
                    &self.handle,
                    server,
                    wait,
                    responder,
                    |session, id| session.finish_agent_wait_timeout(id),
                )?;
                self.pace_agent_spaces(server);
                Ok(())
            }
            Ok(crate::control::Response::AgentClipboardRead(clip)) => {
                self.agent_clipboards.request(
                    &self.handle,
                    clip,
                    responder,
                    |session, id, file| session.read_agent_clipboard(id, file),
                    |session, id| session.finish_agent_clipboard_timeout(id),
                )
            }
            Ok(crate::control::Response::WindowScreenshot(shot)) => {
                let wayland = self.wayland.clone();
                let mut wayland = wayland.as_source_mut();
                let server = wayland.server_mut();
                let target = afar_core::wayland::ScreenshotTarget::Window(shot.window);
                let captured = if let Some(device) = self
                    .device
                    .as_ref()
                    .filter(|device| device.state == DeviceState::Connected)
                {
                    let mut graphics = device.graphics.as_source_mut();
                    server.capture_screenshot_png_gles(graphics.device_mut().renderer(), &target)
                } else {
                    server.capture_screenshot_png(&target)
                };
                let saved = captured.and_then(|png| {
                    crate::screenshot::save_captured_to_path(png, shot.path.as_deref())
                });
                responder.respond(crate::control::window_screenshot_reply(&shot.handle, saved))
            }
            Ok(crate::control::Response::Quit(value)) => {
                let result = responder.respond(Ok(value));
                self.close();
                result
            }
            Err(error) => responder.respond(Err(error)),
        }
    }

    fn pace_agent_spaces(&mut self, server: &mut WaylandServer) {
        if self.closing {
            return;
        }
        let device = self.device.as_ref();
        if let Err(error) = self.agent_screenshots.pace(
            &self.handle,
            server,
            |server, space, path, advance_frame, clip| {
                capture_direct_agent_screenshot(device, server, space, path, advance_frame, clip)
            },
            |session| {
                if session.closing {
                    return;
                }
                let wayland = session.wayland.clone();
                let mut wayland = wayland.as_source_mut();
                session.pace_agent_spaces(wayland.server_mut());
            },
        ) {
            self.fail(error.into());
            return;
        }
        if let Err(error) = self.agent_waits.poll(&self.handle, server) {
            self.fail(error.into());
        }
    }

    fn finish_agent_wait_timeout(&mut self, id: u64) {
        if self.closing {
            return;
        }
        if let Err(error) = self.agent_waits.complete_timeout(id) {
            self.fail(error.into());
        }
    }

    fn finish_agent_screenshot_timeout(&mut self, id: u64) {
        if self.closing {
            return;
        }
        let wayland = self.wayland.clone();
        let mut wayland = wayland.as_source_mut();
        let device = self.device.as_ref();
        if let Err(error) = self.agent_screenshots.complete_timeout(
            id,
            wayland.server_mut(),
            |server, space, path, advance_frame, clip| {
                capture_direct_agent_screenshot(device, server, space, path, advance_frame, clip)
            },
        ) {
            self.fail(error.into());
        }
    }

    fn read_agent_clipboard(&mut self, id: u64, file: &std::fs::File) -> calloop::PostAction {
        if self.closing {
            return calloop::PostAction::Remove;
        }
        self.agent_clipboards.readable(&self.handle, id, file)
    }

    fn finish_agent_clipboard_timeout(&mut self, id: u64) {
        if self.closing {
            return;
        }
        if let Err(error) = self.agent_clipboards.complete_timeout(&self.handle, id) {
            self.fail(error.into());
        }
    }

    fn control_request(
        &mut self,
        request: afar_control::Request,
        connection: u64,
    ) -> std::result::Result<crate::control::Response, afar_control::Failure> {
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        let processed = if matches!(
            request.method.as_str(),
            "switcher.set_presenter" | "switcher.action"
        ) {
            self.observations
                .switcher_request(request, connection, server, &mut self.policy)
        } else if request.method == "shell.set_dock_targets" {
            self.observations.shell_request(request, connection, server)
        } else if request.method.starts_with("agent.") {
            self.observations.agent_request(request, connection, server)
        } else {
            let configuration = self.configuration.clone();
            let configuration = configuration.as_source_ref();
            self.observations
                .begin(request, server, &mut self.policy, &configuration)?
        };
        match processed {
            crate::control::Processed::Snapshot(snapshot) => {
                return Ok(crate::control::Response::Immediate(snapshot));
            }
            crate::control::Processed::Spawn(argv, gpu) => {
                return Ok(crate::control::Response::Spawn(argv, gpu));
            }
            crate::control::Processed::AgentSpawn { socket, argv } => {
                return Ok(crate::control::Response::AgentSpawn { socket, argv });
            }
            crate::control::Processed::AgentScreenshot(shot) => {
                return Ok(crate::control::Response::AgentScreenshot(shot));
            }
            crate::control::Processed::AgentWait(wait) => {
                return Ok(crate::control::Response::AgentWait(wait));
            }
            crate::control::Processed::AgentClipboardRead(clip) => {
                return Ok(crate::control::Response::AgentClipboardRead(clip));
            }
            crate::control::Processed::WindowScreenshot(shot) => {
                return Ok(crate::control::Response::WindowScreenshot(shot));
            }
            crate::control::Processed::Quit => {
                return self
                    .observations
                    .finish(Ok(afar_core::wayland::OperationOutcome::Accepted))
                    .map(crate::control::Response::Quit);
            }
            crate::control::Processed::Mutation(_)
            | crate::control::Processed::OutputScale(_)
            | crate::control::Processed::Switcher(_)
            | crate::control::Processed::Shell(_)
            | crate::control::Processed::Agent(_) => {}
        };
        let output = server.take_output_update();
        if let Err(error) = self.update(server, false, output) {
            let message = error.to_string();
            self.fail(error);
            return Err(afar_control::Failure::new("internal_error", message));
        }
        let configuration = self.configuration.clone();
        let configuration = configuration.as_source_ref();
        if let Err(error) = self.observations.sync(server, &self.policy, &configuration) {
            let message = error.to_string();
            self.fail(error.into());
            return Err(afar_control::Failure::new("internal_error", message));
        }
        match processed {
            crate::control::Processed::Mutation(result) => self.observations.finish(result),
            crate::control::Processed::OutputScale(reply)
            | crate::control::Processed::Switcher(reply)
            | crate::control::Processed::Shell(reply)
            | crate::control::Processed::Agent(reply) => reply,
            _ => unreachable!("non-mutating requests returned before settling output state"),
        }
        .map(crate::control::Response::Immediate)
    }

    fn close(&mut self) {
        self.closing = true;
        self.agent_screenshots.close(&self.handle);
        self.agent_waits.close(&self.handle);
        self.agent_clipboards.close(&self.handle);
        if let Some(token) = self.control_token.take() {
            self.handle.remove(token);
        }
        self.active = false;
        self.signal.stop();
        self.cancel_cursor_timers();
    }

    fn fail(&mut self, error: Box<dyn std::error::Error>) {
        self.failure.get_or_insert(error);
        self.close();
    }

    fn queue_render(&mut self) {
        self.redraw_ping.ping();
    }

    fn redraw(&mut self) {
        let redraw = self.device.as_ref().is_some_and(|device| {
            let mut graphics = device.graphics.as_source_mut();
            let mut redraw = false;
            for id in device
                .outputs
                .values()
                .filter_map(|output| output.binding.as_ref())
                .filter(|binding| binding.desktop_enabled)
                .filter_map(|binding| binding.kms.as_ref())
            {
                redraw |= graphics.device_mut().request_update(id);
            }
            redraw
        });
        if redraw {
            self.queue_render();
        }
    }

    fn redraw_output(&mut self, connector: smithay::reexports::drm::control::connector::Handle) {
        if self.device.as_ref().is_some_and(|device| {
            device
                .outputs
                .get(&connector)
                .and_then(|output| output.binding.as_ref())
                .and_then(|binding| binding.kms.as_ref())
                .is_some_and(|id| {
                    device
                        .graphics
                        .as_source_mut()
                        .device_mut()
                        .request_update(id)
                })
        }) {
            self.queue_render();
        }
    }

    fn update(&mut self, server: &mut WaylandServer, placement: bool, output: bool) -> Result<()> {
        self.update_with_input(server, None, placement, output)
    }

    pub(super) fn update_with_input(
        &mut self,
        server: &mut WaylandServer,
        input_state: Option<&mut afar_core::backend::SeatInputState>,
        placement: bool,
        output: bool,
    ) -> Result<()> {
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
            let device = graphics.device_mut();
            let mut changed = self.apply_output_change(device, server)?;
            changed |= self.apply_configured_output_enabled(device, server)?;
            changed |= self.apply_configured_output_modes(device, server)?;
            changed |= self.apply_lid_outputs(device, server)?;
            self.sync_drm_leases(device, server);
            if self.apply_output_power(device, server) {
                self.queue_render();
            }
            drop(graphics);
            if changed {
                self.activate_input(server);
            }
        }
        let mut kms_active = false;
        let imported = if let Some(device) = self
            .device
            .as_ref()
            .filter(|device| device.state == DeviceState::Connected)
        {
            let mut graphics = device.graphics.as_source_mut();
            kms_active = graphics.device().kms().is_active();
            server.prepare_dmabuf_imports(graphics.device_mut().renderer())?
        } else {
            0
        };
        if server.take_placement_update() || placement {
            self.policy.reconcile_windows(server, self.active);
        }
        let commands = self.policy.dispatch_shortcuts(server)?;
        self.bindings.refresh(
            server.physical_keyboard_keymap(),
            server.physical_keyboard_modifiers(),
        )?;
        self.launch_shortcuts()?;
        let screenshots = self.process_screenshots(server);
        if self.policy.take_quit_requested() {
            self.close();
            return Ok(());
        }
        if commands {
            self.policy.recover_windows(server);
        }
        let output = server.take_output_update() || output;
        if output && self.arrange_outputs(server, &[])? {
            self.policy.reconcile_windows(server, self.active);
        }
        server.publish_output_change();
        if kms_active && (output || imported > 0 || commands || screenshots) {
            self.redraw();
        }
        server.flush()?;
        if let Some(state) = input_state {
            state.configuration = self.policy.input_configuration();
            state.leds = server.keyboard_leds();
        } else if let Some((input, _)) = &self.input {
            let mut input = input.as_source_mut();
            input.set_configuration(self.policy.input_configuration());
            input.set_led_state(server.keyboard_leds());
        }
        Ok(())
    }

    fn sync_drm_leases(
        &mut self,
        device: &mut afar_core::backend::DirectDevice,
        server: &mut WaylandServer,
    ) {
        for id in server.take_ended_drm_leases() {
            let _ = device.revoke_drm_lease(id);
            server.notify_drm_lease_revoked(id);
        }
        let suspend =
            !self.seat.is_active() || !device.kms().is_active() || server.session_locked();
        if suspend {
            for id in device.revoke_all_drm_leases() {
                server.finish_drm_lease(id);
            }
            server.set_drm_lease_suspended(true);
            for request in server.take_drm_lease_requests() {
                server.complete_drm_lease_request(request.id, Err(()));
            }
            return;
        }
        server.set_drm_lease_suspended(false);
        let snapshot = self
            .device
            .as_ref()
            .and_then(|selected| selected.snapshot.as_ref());
        for request in server.take_drm_lease_requests() {
            let Some(snapshot) = snapshot else {
                server.complete_drm_lease_request(request.id, Err(()));
                continue;
            };
            match device.create_drm_lease(request.id, snapshot, &request.connectors) {
                Ok(fd) => {
                    if !server.complete_drm_lease_request(request.id, Ok(fd)) {
                        let _ = device.revoke_drm_lease(request.id);
                    }
                }
                Err(error) => {
                    log::debug!("Denied DRM lease request {}: {error}", request.id);
                    server.complete_drm_lease_request(request.id, Err(()));
                }
            }
        }
    }

    pub(super) fn process_screenshots(&mut self, server: &mut WaylandServer) -> bool {
        let mut handled = false;
        if server.screenshot_needs_freeze() {
            handled = true;
            let result = if let Some(device) = self
                .device
                .as_ref()
                .filter(|device| device.state == DeviceState::Connected)
            {
                let mut graphics = device.graphics.as_source_mut();
                server.freeze_screenshot_gles(graphics.device_mut().renderer())
            } else {
                server.freeze_screenshot()
            };
            if let Err(error) = result {
                log::warn!("Cannot freeze screenshot frame: {error}");
            }
        }
        while let Some(target) = server.take_screenshot_request() {
            handled = true;
            let result = if let Some(device) = self
                .device
                .as_ref()
                .filter(|device| device.state == DeviceState::Connected)
            {
                let mut graphics = device.graphics.as_source_mut();
                server.capture_screenshot_png_gles(graphics.device_mut().renderer(), &target)
            } else {
                server.capture_screenshot_png(&target)
            };
            crate::screenshot::handle_capture_result(server, result);
        }
        handled
    }
}

fn capture_direct_agent_screenshot(
    device: Option<&Device>,
    server: &mut WaylandServer,
    space: afar_core::wayland::SpaceId,
    path: &std::path::Path,
    advance_frame: bool,
    clip: &afar_core::wayland::AgentScreenshotClip,
) -> afar_control::Reply {
    let result = if let Some(device) = device.filter(|device| device.state == DeviceState::Connected)
    {
        let mut graphics = device.graphics.as_source_mut();
        server.capture_agent_space_png_gles(
            graphics.device_mut().renderer(),
            space,
            path,
            advance_frame,
            clip,
        )
    } else {
        server.capture_agent_space_png(space, path, advance_frame, clip)
    };
    crate::control::agent_screenshot_reply(space, path, result)
}
