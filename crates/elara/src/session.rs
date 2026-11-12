use std::{io, mem::ManuallyDrop, process::Stdio, time::Duration};

use calloop::{
    Dispatcher, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken,
    generic::Generic,
    signals::{Signal, Signals},
};
use elara_core::{
    backend::{
        FrameCompletion, NestedOutput, NestedRenderError, OutputSchedule, UnexportableFrame,
    },
    wayland::{
        CursorImage, FrameCallbacks, OutputConfiguration, OutputDescription, SceneElement,
        SceneVisibility, WaylandServer, WaylandSource, XWaylandEvent, XWaylandOptions,
    },
};
use smithay::{
    backend::{
        input::{ButtonState, Event, InputEvent, InputTime, PointerButtonEvent},
        renderer::{Color32F, gles::GlesRenderer, sync::SyncPoint},
        winit::WinitEvent,
    },
    reexports::winit::{cursor::Cursor, dpi::PhysicalSize, window::WindowAttributes},
};

use crate::{
    Result,
    services::{DesktopService, ServiceKind},
};

struct Frame {
    _elements: Vec<SceneElement<GlesRenderer>>,
    callbacks: Vec<FrameCallbacks>,
    visibility: Option<SceneVisibility>,
    submitted: bool,
    animating: bool,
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
    input_method: Option<DesktopService>,
    shell: Option<DesktopService>,
    failure: Option<Box<dyn std::error::Error>>,
    paced_callbacks: Vec<FrameCallbacks>,
    closing: bool,
    control_token: Option<RegistrationToken>,
    observations: crate::control::Observations,
    host_focused: bool,
    host_cursor: Option<CursorImage>,
    configuration: Dispatcher<'static, crate::config::reload::ReloadSource, Self>,
    policy: crate::policy::DesktopPolicy,
    registration: RegistrationToken,
    wayland: Dispatcher<'static, WaylandSource, Self>,
    schedule: OutputSchedule,
    // Client and frame resources must retire before the graphics context.
    output: NestedOutput,
}

pub(super) fn run(options: crate::startup::SessionOptions) -> Result<()> {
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
    let mut server = WaylandServer::new()?;
    server.initialize_background_effects();
    server.enable_motion();
    let mut observations = crate::control::Observations::new(&mut server, control.publisher());
    server.enable_toplevel_drag();
    let policy = crate::policy::DesktopPolicy::new(&mut server, settings)?;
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
    // The service has its original signal mask; graphics workers inherit ours.
    let signals = Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP])?;
    let launcher = crate::launch::Launcher::new(socket.clone(), control_path.clone())?;
    let (mut output, events) = NestedOutput::new(
        WindowAttributes::default()
            .with_title("Elara")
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
            refresh_millihertz: 0,
            size: geometry.size,
            scale: geometry.scale.x,
            location: (0, 0).into(),
        },
    );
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
    let launcher = Dispatcher::new(launcher, |event, _, session: &mut Session| {
        crate::launch::complete(&session.handle, event, &session.observations)
    });
    handle.register_dispatcher(launcher.clone())?;
    let control_token = control.register(
        &handle,
        elara_control::Backend::Nested,
        |request, reply, session: &mut Session| session.dispatch_control(request, reply),
    )?;
    let input_method = if let Some((process, fd)) = input_method {
        handle
            .insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                |_, _, session| {
                    let status = session.input_method.as_mut().unwrap().stop()?;
                    session.input_method = None;
                    log::info!("Input method exited: {}", status.unwrap());
                    Ok(PostAction::Remove)
                },
            )
            .map_err(|error| error.error)?;
        Some(process)
    } else {
        None
    };
    let shell = if let Some((process, fd)) = shell {
        handle
            .insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                |_, _, session| {
                    let status = session.shell.as_mut().unwrap().stop()?;
                    session.shell = None;
                    log::info!("Shell exited: {}", status.unwrap());
                    Ok(PostAction::Remove)
                },
            )
            .map_err(|error| error.error)?;
        Some(process)
    } else {
        None
    };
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
                            .set_xwayland(Some((display, xauthority)));
                    }
                    XWaylandEvent::Exited { status, reason } => {
                        session.launcher.as_source_mut().set_xwayland(None);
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
        if commands {
            session.policy.recover_windows(server);
        }
        if event.output_update || imported > 0 || commands {
            session.apply_cursor(server);
            session.redraw();
        }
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
                    if commands {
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
        handle,
        signal: event_loop.get_signal(),
        in_flight: None,
        failed_frame: None,
        input_method,
        shell,
        failure: None,
        paced_callbacks: Vec::new(),
        closing: false,
        control_token: Some(control_token),
        observations,
        host_focused: false,
        host_cursor: None,
        policy,
        configuration,
        registration,
        wayland,
        schedule: OutputSchedule::new(),
        output,
    };
    session.redraw();
    println!("WAYLAND_DISPLAY={}", socket.display());
    println!("ELARA_CONTROL_SOCKET={}", control_path.display());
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
    let service = session
        .input_method
        .as_mut()
        .map(DesktopService::stop)
        .transpose();
    let shell = session.shell.as_mut().map(DesktopService::stop).transpose();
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
    service?;
    shell?;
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
        let settle = (|| -> Result<()> {
            if server.take_placement_update() {
                self.policy.reconcile_windows(server, self.host_focused);
            }
            self.policy.dispatch_shortcuts(server)?;
            self.launch_shortcuts()?;
            self.policy.recover_windows(server);
            if server.take_output_update() {
                self.apply_cursor(server);
                self.redraw();
            }
            server.flush()?;
            Ok(())
        })();
        if let Err(error) = settle {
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

    fn redraw(&mut self) {
        if self.schedule.request_update() {
            self.output.window().request_redraw();
        }
    }

    fn close(&mut self) {
        self.closing = true;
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
            let geometry = self.output.geometry();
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
            if !consumed {
                server.handle_pointer_event(&event, (0, 0).into(), geometry.scale);
            }
            server.handle_output_event(&event, (0, 0).into());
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
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        let scale = self.output.geometry().scale;
        let animating = server.advance_motion(std::time::Instant::now());
        if animating {
            let _ = self.schedule.request_update();
        }
        server.flush()?;
        let elements =
            server.scene_render_elements(self.output.renderer(), (0, 0).into(), scale)?;
        let frame = match self
            .output
            .render(&elements, Color32F::new(0.055, 0.06, 0.07, 1.))
        {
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
        let callbacks = server.capture_scene_frame_callbacks(&frame.states);
        let visibility = server.capture_scene_visibility(&frame.states);
        drop(source);
        self.retain_frame(
            frame.sync,
            Frame {
                _elements: elements,
                callbacks,
                visibility,
                submitted: frame.submitted,
                animating,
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

    fn frame_ready(&mut self, frame: Frame, result: io::Result<()>) {
        assert!(
            self.in_flight.take().is_some(),
            "one admitted frame owns its completion source"
        );
        if let Err(error) = result {
            self.fail(error.into());
            return;
        }
        if !self.closing {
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
