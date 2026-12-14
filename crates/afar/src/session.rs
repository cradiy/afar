use std::{io, mem::ManuallyDrop, path::Path, process::Stdio, time::Duration};

use afar_core::{
    backend::{
        CursorScene, FrameCompletion, NestedOutput, NestedRenderError, OutputCapture,
        OutputSchedule, UnexportableFrame,
    },
    wayland::{
        CursorImage, FrameCallbacks, OutputConfiguration, OutputDescription, SceneElement,
        SceneVisibility, WaylandServer, WaylandSource, XWaylandEvent, XWaylandOptions,
    },
};
use calloop::{
    Dispatcher, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
    generic::Generic,
    signals::{Signal, Signals},
    timer::{TimeoutAction, Timer},
};
use smithay::{
    backend::{
        input::{ButtonState, Event, InputEvent, InputTime, PointerButtonEvent},
        renderer::{Color32F, gles::GlesRenderer, sync::SyncPoint},
        winit::WinitEvent,
    },
    reexports::winit::{cursor::Cursor, dpi::PhysicalSize, window::WindowAttributes},
};

use crate::Result;

struct Frame {
    _elements: Vec<SceneElement<GlesRenderer>>,
    callbacks: Vec<FrameCallbacks>,
    visibility: Option<SceneVisibility>,
    submitted: bool,
    animating: bool,
    capture: Option<OutputCapture>,
}

enum FailedFrame {
    Registered(FrameCompletion<Frame>),
    Unexportable(UnexportableFrame<Frame>),
    // A fatal quiescence failure must not release buffers still read by the
    // GPU. In that case retain this scene until process exit.
    Unfenced(ManuallyDrop<Frame>),
}

struct Session {
    launcher: Dispatcher<'static, crate::launch::Launcher, Self>,
    handle: LoopHandle<'static, Self>,
    signal: LoopSignal,
    in_flight: Option<RegistrationToken>,
    failed_frame: Option<FailedFrame>,
    failure: Option<Box<dyn std::error::Error>>,
    paced_callbacks: Vec<FrameCallbacks>,
    closing: bool,
    control_token: Option<RegistrationToken>,
    observations: crate::control::Observations,
    agent_screenshots: crate::control::AgentScreenshotQueue,
    agent_waits: crate::control::AgentWaitQueue,
    agent_clipboards: crate::control::AgentClipboardQueue,
    host_focused: bool,
    host_cursor: Option<CursorImage>,
    capture_cursor: Option<crate::cursor::NativeCursor>,
    capture_cursor_timer: Option<RegistrationToken>,
    configuration: Dispatcher<'static, crate::config::reload::ReloadSource, Self>,
    policy: crate::policy::DesktopPolicy,
    gpu_state: crate::startup::GpuSessionState,
    registration: RegistrationToken,
    wayland: Dispatcher<'static, WaylandSource, Self>,
    schedule: OutputSchedule,
    // Client and frame resources must retire before the graphics context.
    output: NestedOutput,
}

pub(super) fn run(options: crate::startup::SessionOptions) -> Result<()> {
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
    let mut server = WaylandServer::new()?;
    crate::startup::enable_window_sessions(&mut server, "nested");
    server.initialize_background_effects();
    server.enable_output_management();
    server.enable_motion();
    server.defer_initial_configure();
    let mut observations = crate::control::Observations::new(&mut server, control.publisher());
    if let Some(dir) = control_path.parent() {
        observations.set_agent_socket_dir(dir.to_path_buf());
    }
    server.enable_toplevel_drag();
    let startup = settings.startup.to_vec();
    let gpu_state = crate::startup::GpuSessionState::new(&settings.gpu, gpu_override);
    let initial_gpu_policy = gpu_state.launch_policy(&settings.gpu);
    let policy = crate::policy::DesktopPolicy::new(&mut server, settings)?;
    let repeat_fd = policy.repeat_fd().try_clone_to_owned()?;
    let edge_scroll_fd = policy.edge_scroll_fd().try_clone_to_owned()?;
    let (mut source, socket) = socket.bind(server)?;
    log::info!("Bound Wayland socket {}", socket.display());
    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP])?;
    let mut launcher = crate::launch::Launcher::new(socket.clone(), control_path.clone())?;
    launcher.set_gpu_policy(initial_gpu_policy);
    launcher.startup(startup, xwayland);
    let (mut output, events) = NestedOutput::new(
        WindowAttributes::default()
            .with_title("Afar")
            .with_surface_size(PhysicalSize::new(1280, 720)),
    )?;
    let geometry = output.geometry();
    if !source
        .server_mut()
        .enable_background_blur(output.renderer())?
    {
        log::warn!(
            "Background blur unavailable: renderer requires GPU blits and exportable fences"
        );
    }
    source.server_mut().publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: geometry.size,
            scale: geometry.scale.x,
            location: (0, 0).into(),
        },
    );
    policy.configure_outputs(source.server_mut())?;
    let cursor_settings = policy.cursor_config();
    let capture_cursor = match crate::cursor::NativeCursor::load(
        cursor_settings.theme.as_deref(),
        cursor_settings.size,
    ) {
        Ok(cursor) => match output.enable_screencopy(source.server_mut()) {
            Ok(()) => Some(cursor),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                log::warn!("Screencopy unavailable: {error}");
                None
            }
            Err(error) => return Err(error.into()),
        },
        Err(error) => {
            log::warn!("Screencopy cursor unavailable: {error}");
            None
        }
    };
    match output.dmabuf_capabilities() {
        Ok(capabilities) => {
            source.server_mut().enable_dmabuf(capabilities);
        }
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            log::warn!("DMA-BUF unavailable: {error}");
        }
        Err(error) => return Err(error.into()),
    }
    match output.explicit_sync_capabilities() {
        Ok(capabilities) => {
            source.server_mut().enable_explicit_sync(capabilities);
        }
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
            log::warn!("Explicit synchronization unavailable: {error}");
        }
        Err(error) => return Err(error.into()),
    }
    if xwayland {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?;
        source.server_mut().start_xwayland(XWaylandOptions {
            executable: "Xwayland".into(),
            runtime_directory: runtime.into(),
            startup_timeout: Duration::from_secs(5),
            stderr: Stdio::inherit(),
        })?;
    }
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
        afar_control::Backend::Nested,
        |request, reply, session: &mut Session| session.dispatch_control(request, reply),
    )?;
    let wayland = Dispatcher::new(source, |event, server, session: &mut Session| {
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
        let imported = server
            .prepare_dmabuf_imports(session.output.renderer())
            .map_err(io::Error::other)?;
        let placement_update = server.take_placement_update() || event.placement_update;
        if placement_update {
            session
                .policy
                .reconcile_windows(server, session.host_focused);
        }
        let commands = session.policy.dispatch_shortcuts(server)?;
        session.launch_shortcuts()?;
        let screenshots = session.process_screenshots(server);
        if session.policy.take_quit_requested() {
            session.close();
            return Ok(PostAction::Continue);
        }
        if commands {
            session.policy.recover_windows(server);
        }
        if event.output_update || imported > 0 || commands || screenshots {
            session.apply_cursor(server);
            session.redraw();
        }
        session.pace_agent_spaces(server);
        Ok(PostAction::Continue)
    });
    let registration = handle.register_dispatcher(wayland.clone())?;
    for fd in [repeat_fd, edge_scroll_fd] {
        handle
            .insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                |_, _, session| {
                    if session.closing {
                        return Ok(PostAction::Continue);
                    }
                    let source = session.wayland.clone();
                    let mut source = source.as_source_mut();
                    let server = source.server_mut();
                    let commands = session.policy.dispatch_shortcuts(server)?;
                    session.launch_shortcuts()?;
                    let screenshots = session.process_screenshots(server);
                    if session.policy.take_quit_requested() {
                        session.close();
                        return Ok(PostAction::Continue);
                    }
                    if commands || screenshots {
                        session.policy.recover_windows(server);
                        session.apply_cursor(server);
                        session.redraw();
                    }
                    server.flush()?;
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|error| error.error)?;
    }
    handle
        .insert_source(
            calloop::timer::Timer::from_duration(Duration::from_secs(1)),
            |_, _, session| {
                if session.closing {
                    return calloop::timer::TimeoutAction::Drop;
                }
                let source = session.wayland.clone();
                let mut source = source.as_source_mut();
                let server = source.server_mut();
                if server.has_idle_timeout_agent_spaces() {
                    let configuration = session.configuration.clone();
                    let configuration = configuration.as_source_ref();
                    if let Err(error) =
                        session.observations.sync(server, &session.policy, &configuration)
                    {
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
    handle
        .insert_source(events, |event, _, session| session.host_event(event))
        .map_err(|error| error.error)?;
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
    let configuration = Dispatcher::new(
        crate::config::reload::ReloadSource::new(selection)?,
        |event, validation, session: &mut Session| {
            if session.closing {
                return Ok(());
            }
            let previous_gpu = session.policy.gpu_config();
            let source = session.wayland.clone();
            let mut source = source.as_source_mut();
            session.observations.configuration_event(
                event,
                validation,
                source.server_mut(),
                &mut session.policy,
            )?;
            let gpu_config = session.policy.gpu_config();
            if gpu_config != previous_gpu {
                session.gpu_state.clear_cli_override();
            }
            session.gpu_state.sync_after_config_change(&gpu_config);
            session
                .launcher
                .as_source_mut()
                .set_gpu_policy(session.gpu_state.launch_policy(&gpu_config));
            source.server_mut().flush()?;
            Ok(())
        },
    );
    observations.configuration_requested(configuration.as_source_ref().generation(), &policy, None);
    handle.register_dispatcher(configuration.clone())?;
    let mut session = Session {
        launcher,
        handle,
        signal: event_loop.get_signal(),
        in_flight: None,
        failed_frame: None,
        failure: None,
        paced_callbacks: Vec::new(),
        closing: false,
        control_token: Some(control_token),
        observations,
        agent_screenshots: crate::control::AgentScreenshotQueue::default(),
        agent_waits: crate::control::AgentWaitQueue::default(),
        agent_clipboards: crate::control::AgentClipboardQueue::default(),
        host_focused: false,
        host_cursor: None,
        capture_cursor,
        capture_cursor_timer: None,
        policy,
        gpu_state,
        configuration,
        registration,
        wayland,
        schedule: OutputSchedule::new(),
        output,
    };
    session.launcher.as_source_mut().ready()?;
    session.redraw();
    println!("WAYLAND_DISPLAY={}", socket.display());
    println!("AFAR_CONTROL_SOCKET={}", control_path.display());
    let result = event_loop.run(None, &mut session, |session| {
        if let Err(error) = session.publish_control() {
            session.fail(error.into());
        }
    });
    session.close();
    let retirement = session.retire_frame();
    if let Err(error) = &retirement {
        log::error!("Nested frame cleanup: {error}");
    }
    let mut source = session.wayland.as_source_mut();
    let shutdown = source.server_mut().shutdown();
    let cleanup = source
        .server_mut()
        .clear_render_cache(session.output.renderer());
    drop(source);
    if let Some(error) = session.failure.take() {
        return Err(error);
    }
    result?;
    retirement?;
    shutdown?;
    cleanup?;
    Ok(())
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

    fn process_screenshots(&mut self, server: &mut WaylandServer) -> bool {
        let mut handled = false;
        if server.screenshot_needs_freeze() {
            handled = true;
            if let Err(error) = server.freeze_screenshot_gles(self.output.renderer()) {
                log::warn!("Cannot freeze screenshot frame: {error}");
            }
        }
        while let Some(target) = server.take_screenshot_request() {
            handled = true;
            let result = server.capture_screenshot_png_gles(self.output.renderer(), &target);
            crate::screenshot::handle_capture_result(server, result);
        }
        handled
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
                let output = &mut self.output;
                self.agent_screenshots.request(
                    &self.handle,
                    server,
                    shot,
                    responder,
                    |server, space, path, advance_frame, clip| {
                        capture_nested_agent_screenshot(
                            output,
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
                let saved = server
                    .capture_screenshot_png_gles(self.output.renderer(), &target)
                    .and_then(|png| {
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
        let output = &mut self.output;
        if let Err(error) = self.agent_screenshots.pace(
            &self.handle,
            server,
            |server, space, path, advance_frame, clip| {
                capture_nested_agent_screenshot(output, server, space, path, advance_frame, clip)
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
        let output = &mut self.output;
        if let Err(error) = self.agent_screenshots.complete_timeout(
            id,
            wayland.server_mut(),
            |server, space, path, advance_frame, clip| {
                capture_nested_agent_screenshot(output, server, space, path, advance_frame, clip)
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
        let settle = (|| -> Result<()> {
            if server.take_placement_update() {
                self.policy.reconcile_windows(server, self.host_focused);
            }
            self.policy.dispatch_shortcuts(server)?;
            self.launch_shortcuts()?;
            let screenshots = self.process_screenshots(server);
            if self.policy.take_quit_requested() {
                self.close();
                return Ok(());
            }
            self.policy.recover_windows(server);
            if server.take_output_update() || screenshots {
                self.apply_cursor(server);
                self.redraw();
            }
            server.flush()?;
            Ok(())
        })();
        if let Err(error) = settle {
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

    fn redraw(&mut self) {
        if self.schedule.request_update() {
            self.output.window().request_redraw();
        }
    }

    fn close(&mut self) {
        self.closing = true;
        self.agent_screenshots.close(&self.handle);
        self.agent_waits.close(&self.handle);
        self.agent_clipboards.close(&self.handle);
        if let Some(timer) = self.capture_cursor_timer.take() {
            self.handle.remove(timer);
        }
        if let Some(token) = self.control_token.take() {
            self.handle.remove(token);
        }
        self.schedule.close();
        self.signal.stop();
    }

    fn fail(&mut self, error: Box<dyn std::error::Error>) {
        self.failure = Some(error);
        self.close();
    }

    fn apply_cursor(&mut self, server: &WaylandServer) {
        let image = server.cursor_image();
        if self.host_cursor.as_ref() == Some(image) {
            return;
        }
        self.output
            .window()
            .set_cursor_visible(matches!(image, CursorImage::Named(_)));
        if let CursorImage::Named(icon) = image {
            self.output.window().set_cursor(Cursor::Icon(*icon));
        }
        self.host_cursor = Some(image.clone());
    }

    fn host_event(&mut self, event: WinitEvent) {
        if self.closing {
            return;
        }
        let source = self.wayland.clone();
        {
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            match &event {
                WinitEvent::Focus(active) => server.set_input_active(*active),
                WinitEvent::CloseRequested => server.close_input(),
                _ => (),
            }
            let consumed = match &event {
                WinitEvent::Input(InputEvent::PointerButton { event })
                    if event.state() == ButtonState::Pressed =>
                {
                    self.policy
                        .pointer_press(server, event.button_code(), event.time())
                }
                _ => false,
            };
            let scale = server
                .output_configuration()
                .map_or(self.output.host_scale(), |output| output.scale);
            server.handle_keyboard_event(&event);
            let commands = match self.policy.dispatch_shortcuts(server) {
                Ok(changed) => changed,
                Err(error) => {
                    self.fail(error.into());
                    return;
                }
            };
            if let Err(error) = self.launch_shortcuts() {
                self.fail(error.into());
                return;
            }
            if self.policy.take_quit_requested() {
                self.close();
                return;
            }
            if !consumed {
                server.handle_pointer_event(&event, (0, 0).into(), scale.into());
                if matches!(
                    event,
                    WinitEvent::Input(InputEvent::PointerMotionAbsolute { .. })
                ) {
                    self.policy.pointer_motion(server);
                }
            }
            server.handle_output_event(&event, (0, 0).into());
            self.policy.sync_screenshot(server);
            let screenshots = self.process_screenshots(server);
            if commands
                || matches!(
                    &event,
                    WinitEvent::Input(InputEvent::PointerButton { .. }) | WinitEvent::Focus(_)
                )
            {
                self.policy.recover_windows(server);
            }
            if let WinitEvent::Focus(focused) = &event {
                self.host_focused = *focused;
            }
            if matches!(event, WinitEvent::Focus(true)) {
                self.policy.reconcile_windows(server, self.host_focused);
            }
            self.apply_cursor(server);
            if server.take_output_update() || screenshots {
                self.redraw();
            }
            if let Err(error) = server.flush() {
                self.fail(error.into());
                return;
            }
        }
        self.output.handle_event(&event, &mut self.schedule);
        if matches!(event, WinitEvent::CloseRequested) {
            self.close();
        } else if matches!(event, WinitEvent::Redraw) {
            let callbacks = std::mem::take(&mut self.paced_callbacks);
            if let Err(error) = self.send_callbacks(callbacks) {
                self.fail(error);
                return;
            }
            if self.schedule.begin_frame()
                && let Err(error) = self.draw()
            {
                self.fail(error);
            }
        }
    }

    fn send_callbacks(&mut self, callbacks: Vec<FrameCallbacks>) -> Result<()> {
        let mut source = self.wayland.as_source_mut();
        let server = source.server_mut();
        let time = Duration::from_micros(InputTime::now().micros());
        for callbacks in callbacks {
            server.send_frame_callbacks(callbacks, time);
        }
        server.flush()?;
        Ok(())
    }

    fn draw(&mut self) -> Result<()> {
        if let Some(timer) = self.capture_cursor_timer.take() {
            self.handle.remove(timer);
        }
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        let identity = server
            .output_identity()
            .expect("nested renderer has a published output");
        let scale = server
            .output_configuration()
            .expect("nested renderer has a published output")
            .scale;
        self.output.set_scale(Some(scale));
        let scale = scale.into();
        let animating = server.advance_motion(std::time::Instant::now());
        if animating {
            let _ = self.schedule.request_update();
        }
        let mut elements = server.scene_render_elements(
            self.output.renderer(),
            Some(&identity),
            (0, 0).into(),
            scale,
        )?;
        let clear = Color32F::new(0.055, 0.06, 0.07, 1.);
        let cursor = if server.capture_cursor_active(&identity) {
            let (cursor, next) = self.capture_cursor.as_mut().unwrap().prepare(
                server,
                server.output_configuration().unwrap(),
                self.output.renderer(),
            )?;
            if let Some(delay) = next {
                self.capture_cursor_timer = Some(
                    self.handle
                        .insert_source(Timer::from_duration(delay), |_, _, session| {
                            session.capture_cursor_timer = None;
                            if !session.closing {
                                session.redraw();
                            }
                            TimeoutAction::Drop
                        })
                        .map_err(|error| error.error)?,
                );
            }
            cursor.pointer.map(SceneElement::Cursor)
        } else {
            None
        };
        let cursor_image = OutputCapture::prepare_cursor(
            server,
            &identity,
            self.output.renderer(),
            cursor.as_ref(),
        )?;
        if let Some(cursor) = &cursor {
            let mut capture_elements: Vec<_> = elements.iter().collect();
            capture_elements.insert(0, cursor);
            server.update_capture_damage(&identity, &capture_elements, clear);
        } else {
            server.update_capture_damage(&identity, &elements, clear);
        }
        let window_captures =
            server.sample_window_captures(&identity, self.output.renderer(), cursor.as_ref());
        server.flush()?;
        if server.output_capture_pending(&identity) {
            self.output.invalidate();
        }
        let mut frame = match self.output.render(&elements, clear) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                self.schedule.suspend();
                let _ = self.schedule.complete_frame();
                return Ok(());
            }
            Err(error) => {
                return self.render_failed(error, elements);
            }
        };
        let callbacks = server.capture_scene_frame_callbacks(Some(&identity), &frame.states);
        let visibility = server.capture_scene_visibility(&identity, &frame.states);
        let capture = OutputCapture::prepare(
            server,
            &identity,
            self.output.renderer(),
            clear,
            window_captures,
            CursorScene {
                named: cursor.as_ref(),
                tablets: &[],
                image: cursor_image,
            },
            &mut frame.sync,
        );
        if let Some(cursor) = cursor {
            elements.push(cursor);
        }
        drop(source);
        self.retain_frame(
            frame.sync,
            Frame {
                _elements: elements,
                callbacks,
                visibility,
                submitted: frame.submitted,
                animating,
                capture,
            },
        )
    }

    fn render_failed(
        &mut self,
        error: NestedRenderError,
        elements: Vec<SceneElement<GlesRenderer>>,
    ) -> Result<()> {
        let frame = Frame {
            _elements: elements,
            callbacks: Vec::new(),
            visibility: None,
            submitted: false,
            animating: false,
            capture: None,
        };
        if let Some(sync) = error.completion_sync() {
            self.retain_frame(sync.clone(), frame)?;
        } else {
            self.failed_frame = Some(FailedFrame::Unfenced(ManuallyDrop::new(frame)));
        }
        Err(error.into())
    }

    fn retain_frame(&mut self, sync: SyncPoint, frame: Frame) -> Result<()> {
        let completion = match FrameCompletion::new(sync, frame) {
            Ok(completion) => completion,
            Err(frame) => {
                self.failed_frame = Some(FailedFrame::Unexportable(frame));
                return Err(io::Error::other("GPU completion fence cannot be exported").into());
            }
        };
        match self
            .handle
            .insert_source(completion, |(frame, result), _, session| {
                session.frame_ready(frame, result)
            }) {
            Ok(token) => self.in_flight = Some(token),
            Err(error) => {
                self.failed_frame = Some(FailedFrame::Registered(error.inserted));
                return Err(error.error.into());
            }
        }
        Ok(())
    }

    fn frame_ready(&mut self, mut frame: Frame, result: io::Result<()>) {
        assert!(
            self.in_flight.take().is_some(),
            "one admitted frame owns its completion source"
        );
        if let Err(error) = result {
            self.fail(error.into());
            return;
        }
        if !self.closing {
            if let Some(mut capture) = frame.capture.take() {
                capture.gpu_ready();
                let mut source = self.wayland.as_source_mut();
                let server = source.server_mut();
                if let Some(error) = capture.completed(
                    server,
                    self.output.renderer(),
                    Duration::from_micros(InputTime::now().micros()),
                ) {
                    log::warn!("Screencopy failed: {error}");
                }
                let result = server.flush();
                drop(source);
                if let Err(error) = result {
                    self.fail(error.into());
                    return;
                }
            }
            if let Some(visibility) = frame.visibility {
                let result = {
                    let mut source = self.wayland.as_source_mut();
                    let server = source.server_mut();
                    server.present_scene_visibility(visibility);
                    server.flush()
                };
                if let Err(error) = result {
                    self.fail(error.into());
                }
            }
            if frame.submitted {
                if let Err(error) = self.send_callbacks(frame.callbacks) {
                    self.fail(error);
                }
            } else if !frame.callbacks.is_empty() || frame.animating {
                assert!(self.paced_callbacks.is_empty());
                self.paced_callbacks = frame.callbacks;
                self.output.request_paced_redraw();
            }
        }
        if self.schedule.complete_frame() {
            self.output.window().request_redraw();
        }
    }

    fn retire_frame(&mut self) -> Result<()> {
        if let Some(token) = self.in_flight.take() {
            self.handle.remove(token);
        }
        match self.failed_frame.take() {
            Some(FailedFrame::Registered(frame)) => drop(frame),
            Some(FailedFrame::Unexportable(frame)) => drop(frame),
            Some(FailedFrame::Unfenced(frame)) => {
                self.output.renderer().quiesce()?;
                drop(ManuallyDrop::into_inner(frame));
            }
            None => (),
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Err(error) = self.retire_frame() {
            log::error!("Nested frame cleanup: {error}");
        }
        self.handle.remove(self.registration);
    }
}

fn capture_nested_agent_screenshot(
    output: &mut NestedOutput,
    server: &mut WaylandServer,
    space: afar_core::wayland::SpaceId,
    path: &Path,
    advance_frame: bool,
    clip: &afar_core::wayland::AgentScreenshotClip,
) -> afar_control::Reply {
    let result =
        server.capture_agent_space_png_gles(output.renderer(), space, path, advance_frame, clip);
    crate::control::agent_screenshot_reply(space, path, result)
}
