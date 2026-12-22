use super::*;
use smithay::reexports::{
    calloop::{Dispatcher, EventLoop, PostAction},
    x11rb::{
        connection::Connection,
        errors::ConnectError,
        protocol::xproto::ConnectionExt,
        rust_connection::{DefaultStream, RustConnection},
    },
};
use std::{
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    process::Stdio,
    sync::mpsc,
};

pub(super) fn options(
    executable: &std::path::Path,
    runtime: &std::path::Path,
    timeout: Duration,
) -> XWaylandOptions {
    XWaylandOptions {
        executable: executable.into(),
        runtime_directory: runtime.into(),
        startup_timeout: timeout,
        stderr: Stdio::null(),
    }
}
pub(super) fn next_event(
    loop_: &mut EventLoop<Vec<WaylandEvent>>,
    source: &Dispatcher<'static, WaylandSource, Vec<WaylandEvent>>,
    notifications: &mut Vec<WaylandEvent>,
) -> XWaylandEvent {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(event) = source.as_source_mut().server_mut().take_xwayland_event() {
            return event;
        }
        loop_
            .dispatch(
                deadline
                    .checked_duration_since(Instant::now())
                    .expect("XWayland lifecycle event timed out"),
                notifications,
            )
            .unwrap();
    }
}
pub(super) fn attach(
    server: WaylandServer,
) -> (
    EventLoop<'static, Vec<WaylandEvent>>,
    Dispatcher<'static, WaylandSource, Vec<WaylandEvent>>,
) {
    let loop_ = EventLoop::try_new().unwrap();
    let source = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        |event, _, events: &mut Vec<_>| {
            events.push(event);
            Ok(PostAction::Continue)
        },
    );
    loop_.handle().register_dispatcher(source.clone()).unwrap();
    (loop_, source)
}

#[test]
fn startup_failure_timeout_and_restart_retire_owned_endpoints_without_polling() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    assert_eq!(
        server
            .start_xwayland(options(
                &directory.path().join("absent"),
                directory.path(),
                Duration::from_secs(1)
            ))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(server.xwayland_status(), XWaylandStatus::Stopped);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    let script = directory.path().join("wait");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&script)
        .unwrap()
        .write_all(b"#!/bin/sh\nexec /usr/bin/sleep 20\n")
        .unwrap();
    let (mut loop_, source) = attach(server);
    let mut notifications = Vec::new();
    for (executable, timeout, timed_out) in [
        (
            PathBuf::from("/usr/bin/false"),
            Duration::from_secs(2),
            false,
        ),
        (script.clone(), Duration::from_millis(30), true),
        (
            PathBuf::from("/usr/bin/false"),
            Duration::from_secs(2),
            false,
        ),
    ] {
        source
            .as_source_mut()
            .server_mut()
            .start_xwayland(options(&executable, directory.path(), timeout))
            .unwrap();
        assert_eq!(
            source
                .as_source_mut()
                .server_mut()
                .start_xwayland(options(&executable, directory.path(), timeout))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists,
        );
        client.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(10), &mut notifications)
                .unwrap()
        });
        match next_event(&mut loop_, &source, &mut notifications) {
            XWaylandEvent::Exited {
                reason: XWaylandExit::StartupTimeout,
                ..
            } if timed_out => (),
            XWaylandEvent::Exited {
                reason: XWaylandExit::StartupFailed(_),
                ..
            } if !timed_out => (),
            event => panic!("incorrect failed-start event: {event:?}"),
        }
        assert_eq!(
            source.as_source_ref().server().xwayland_status(),
            XWaylandStatus::Stopped
        );
        assert_eq!(
            fs::read_dir(directory.path()).unwrap().count(),
            1,
            "only the fixture script remains"
        );
        client.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(10), &mut notifications)
                .unwrap()
        });
    }
    assert!(notifications.iter().any(|event| event.xwayland_update));
    notifications.clear();
    loop_.dispatch(Duration::ZERO, &mut notifications).unwrap();
    assert!(
        notifications.is_empty(),
        "retired startup descriptors must not spin the loop"
    );
}

pub(super) fn cookie(path: &std::path::Path) -> Vec<u8> {
    let mut file = fs::File::open(path).unwrap();
    let mut number = [0; 2];
    file.read_exact(&mut number).unwrap();
    assert_eq!(u16::from_be_bytes(number), u16::MAX);
    let mut fields = Vec::new();
    for _ in 0..4 {
        file.read_exact(&mut number).unwrap();
        let mut field = vec![0; usize::from(u16::from_be_bytes(number))];
        file.read_exact(&mut field).unwrap();
        fields.push(field);
    }
    assert_eq!(fields[2], b"MIT-MAGIC-COOKIE-1");
    assert_eq!(fields[3].len(), 16);
    fields.pop().unwrap()
}
fn query(
    loop_: &mut EventLoop<Vec<WaylandEvent>>,
    notifications: &mut Vec<WaylandEvent>,
    socket: UnixStream,
    auth: Vec<u8>,
) -> (bool, UnixStream) {
    let (tx, rx) = mpsc::sync_channel(1);
    let transport = socket.try_clone().unwrap();
    let thread = std::thread::spawn(move || {
        let stream = DefaultStream::from_unix_stream(transport).unwrap().0;
        let name = if auth.is_empty() {
            Vec::new()
        } else {
            b"MIT-MAGIC-COOKIE-1".to_vec()
        };
        let connection = RustConnection::connect_to_stream_with_auth_info(stream, 0, name, auth);
        let accepted = match connection {
            Ok(connection) => {
                connection.get_input_focus().unwrap().reply().unwrap();
                true
            }
            Err(ConnectError::SetupFailed(_)) => false,
            Err(error) => panic!("X11 setup failed: {error}"),
        };
        tx.send(accepted).unwrap();
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = loop {
        match rx.try_recv() {
            Ok(result) => break result,
            Err(mpsc::TryRecvError::Empty) => (),
            Err(error) => panic!("X11 query failed: {error}"),
        }
        if Instant::now() >= deadline {
            socket.shutdown(std::net::Shutdown::Both).unwrap();
            thread.join().unwrap();
            panic!("X11 query timed out");
        }
        loop_
            .dispatch(Duration::from_millis(10), notifications)
            .unwrap();
    };
    thread.join().unwrap();
    (result, socket)
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_authentication_exit_and_shutdown_preserve_native_clients() {
    let executable = PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap());
    let directory = tempfile::tempdir().unwrap();
    let log_path = directory.path().join("server.log");
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (160, 90).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (mut loop_, source) = attach(server);
    let mut notifications = Vec::new();
    enum Termination {
        Stop,
        Crash,
        Disconnect,
    }
    for termination in [
        Termination::Stop,
        Termination::Crash,
        Termination::Disconnect,
    ] {
        let mut config = options(&executable, directory.path(), Duration::from_secs(5));
        config.stderr = Stdio::from(fs::File::create(&log_path).unwrap());
        source
            .as_source_mut()
            .server_mut()
            .start_xwayland(config)
            .unwrap();
        let (display, authority) = match next_event(&mut loop_, &source, &mut notifications) {
            XWaylandEvent::Ready {
                display,
                xauthority,
            } => (display, xauthority),
            event => panic!(
                "XWayland did not start: {event:?}; {}",
                fs::read_to_string(&log_path).unwrap()
            ),
        };
        let number: u16 = display.strip_prefix(':').unwrap().parse().unwrap();
        let socket_path = format!("/tmp/.X11-unix/X{number}");
        let lock_path = format!("/tmp/.X{number}-lock");
        assert_eq!(
            fs::metadata(&authority).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(authority.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(
            !query(
                &mut loop_,
                &mut notifications,
                UnixStream::connect(&socket_path).unwrap(),
                Vec::new()
            )
            .0
        );
        assert!(
            !query(
                &mut loop_,
                &mut notifications,
                UnixStream::connect(&socket_path).unwrap(),
                vec![0; 16]
            )
            .0
        );
        assert!(
            query(
                &mut loop_,
                &mut notifications,
                UnixStream::connect(&socket_path).unwrap(),
                cookie(&authority)
            )
            .0
        );
        client.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(10), &mut notifications)
                .unwrap()
        });
        match termination {
            Termination::Stop => {
                assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
            }
            Termination::Crash => {
                let guard = source.as_source_ref();
                let session = guard.server().xwayland.session.as_ref().unwrap();
                rustix::process::pidfd_send_signal(&session._pidfd, rustix::process::Signal::KILL)
                    .unwrap();
            }
            Termination::Disconnect => {
                let mut guard = source.as_source_mut();
                let server = guard.server_mut();
                let backend = server.display.handle().backend_handle();
                let mut clients = Vec::new();
                backend.with_all_clients(|id| clients.push(id));
                let client = clients
                    .into_iter()
                    .find(|id| {
                        backend
                            .get_client_data(id.clone())
                            .unwrap()
                            .downcast_ref::<smithay::xwayland::XWaylandClientData>()
                            .is_some()
                    })
                    .unwrap();
                backend.kill_client(
                    client,
                    smithay::reexports::wayland_server::backend::DisconnectReason::ConnectionClosed,
                );
                server.flush().unwrap();
            }
        }
        match next_event(&mut loop_, &source, &mut notifications) {
            XWaylandEvent::Exited {
                reason: XWaylandExit::Requested,
                ..
            } if matches!(termination, Termination::Stop) => (),
            XWaylandEvent::Exited {
                reason:
                    XWaylandExit::Unexpected
                    | XWaylandExit::ConnectionClosed
                    | XWaylandExit::WindowManagerFailed(_),
                ..
            } if !matches!(termination, Termination::Stop) => (),
            event => panic!("incorrect exit: {event:?}"),
        }
        assert!(!authority.exists());
        assert!(!std::path::Path::new(&socket_path).exists());
        assert!(!std::path::Path::new(&lock_path).exists());
        client.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(10), &mut notifications)
                .unwrap()
        });
    }
    source
        .as_source_mut()
        .server_mut()
        .start_xwayland(options(
            &executable,
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let authority = match next_event(&mut loop_, &source, &mut notifications) {
        XWaylandEvent::Ready { xauthority, .. } => xauthority,
        event => panic!("not ready: {event:?}"),
    };
    source.as_source_mut().server_mut().shutdown().unwrap();
    assert!(matches!(
        next_event(&mut loop_, &source, &mut notifications),
        XWaylandEvent::Exited {
            reason: XWaylandExit::Requested,
            ..
        }
    ));
    assert!(!authority.exists());
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn dropping_a_running_server_reaps_before_retiring_process_resources() {
    let executable = PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap());
    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (160, 90).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &executable,
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let number = display.strip_prefix(':').unwrap();
    let (accepted, client_socket) = query(
        &mut loop_,
        &mut Vec::new(),
        UnixStream::connect(format!("/tmp/.X11-unix/X{number}")).unwrap(),
        cookie(&authority),
    );
    assert!(accepted);

    let pid = source
        .as_source_ref()
        .server()
        .xwayland
        .session
        .as_ref()
        .unwrap()
        ._pidfd
        .try_clone()
        .unwrap();
    drop(loop_);
    drop(source);
    // An ordinary X client remains connected throughout server teardown.
    let mut exited = [rustix::event::PollFd::new(
        &pid,
        rustix::event::PollFlags::IN,
    )];
    assert_eq!(
        rustix::event::poll(
            &mut exited,
            Some(&rustix::event::Timespec {
                tv_sec: 5,
                tv_nsec: 0
            })
        )
        .unwrap(),
        1
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while authority.exists() || std::path::Path::new(&format!("/tmp/.X{number}-lock")).exists() {
        assert!(
            Instant::now() < deadline,
            "reaper retained owned endpoints: auth={}, lock={}",
            authority.exists(),
            std::path::Path::new(&format!("/tmp/.X{number}-lock")).exists()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!std::path::Path::new(&format!("/tmp/.X11-unix/X{number}")).exists());
    drop(client_socket);
}

#[track_caller]
pub(super) fn until(
    loop_: &mut EventLoop<Vec<WaylandEvent>>,
    source: &Dispatcher<'static, WaylandSource, Vec<WaylandEvent>>,
    mut condition: impl FnMut(&mut WaylandServer) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if condition(source.as_source_mut().server_mut()) {
            return;
        }
        assert!(Instant::now() < deadline, "X11 window transition timed out");
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap();
    }
}

fn scene_pixel(
    server: &mut WaylandServer,
    renderer: &mut smithay::backend::renderer::pixman::PixmanRenderer,
) -> u32 {
    // The pointer is at (20, 20); its asynchronous cursor must not cover the probe.
    scene_pixel_at(server, renderer, (50, 30))
}

fn scene_pixel_at(
    server: &mut WaylandServer,
    renderer: &mut smithay::backend::renderer::pixman::PixmanRenderer,
    sample: (i32, i32),
) -> u32 {
    use crate::composition::{OutputCompositor, OutputGeometry};
    use smithay::backend::{
        allocator::Fourcc,
        renderer::{Bind, Color32F, ExportMem, Offscreen},
    };
    // Pace the complete scene, including the client cursor and transients.
    let size = server.output_configuration().unwrap().size;
    let buffer_size = (size.w, size.h).into();
    let elements = server
        .scene_render_elements(renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, buffer_size)
        .unwrap();
    let mut framebuffer = renderer.bind(&mut image).unwrap();
    let mut output = OutputCompositor::new(OutputGeometry {
        size,
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let result = output
        .render(
            renderer,
            &mut framebuffer,
            0,
            &elements,
            Color32F::new(0., 0., 0., 1.),
        )
        .unwrap();
    result.sync.wait().unwrap();
    let callbacks = server.capture_scene_frame_callbacks(None, &result.states);
    for callbacks in callbacks {
        server.send_frame_callbacks(
            callbacks,
            Duration::from_micros(smithay::backend::input::InputTime::now().micros()),
        );
    }
    server.flush().unwrap();
    let mapping = renderer
        .copy_framebuffer(
            &framebuffer,
            smithay::utils::Rectangle::from_size(buffer_size),
            Fourcc::Argb8888,
        )
        .unwrap();
    let bytes = renderer.map_texture(&mapping).unwrap();
    let offset = ((sample.1 * size.w + sample.0) * 4) as usize;
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_x11_windows_share_scene_and_retire_each_surface_association() {
    use super::foreign_toplevel::{Event as ListEvent, Watcher, events, metadata};
    use super::toplevel_management::{
        Event as ManagementEvent, Watcher as ManagementWatcher, events as management_events,
        snapshot,
    };
    use smithay::reexports::x11rb::{
        properties::WmSizeHints,
        protocol::{
            Event,
            xproto::{AtomEnum, CreateWindowAux, EventMask, PropMode, WindowClass},
        },
        wrapper::ConnectionExt as _,
    };
    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (320, 240).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut native = TestClient::connect(&mut server);
    let mut watcher = Watcher::new(&mut server);
    let mut management = ManagementWatcher::new(&mut server);
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let sync_client = |client: &mut TestClient, loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        client.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap()
        });
    };
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);
    let (stages_tx, stages) = mpsc::channel();
    let (proceed, next) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let connection = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &connection.setup().roots[0];
        let window = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                window,
                screen.root,
                0,
                0,
                73,
                43,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new()
                    .background_pixel(0x2244aa)
                    .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::EXPOSURE),
            )
            .unwrap()
            .check()
            .unwrap();
        let atom = |name: &[u8]| {
            connection
                .intern_atom(false, name)
                .unwrap()
                .reply()
                .unwrap()
                .atom
        };
        let wm_protocols = atom(b"WM_PROTOCOLS");
        let wm_delete = atom(b"WM_DELETE_WINDOW");
        connection
            .change_property32(
                PropMode::REPLACE,
                window,
                wm_protocols,
                AtomEnum::ATOM,
                &[wm_delete],
            )
            .unwrap();
        connection
            .change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"test\0AfarX11\0",
            )
            .unwrap();
        connection
            .change_property8(
                PropMode::REPLACE,
                window,
                atom(b"_NET_WM_NAME"),
                atom(b"UTF8_STRING"),
                b"X11 lifecycle",
            )
            .unwrap();
        WmSizeHints {
            min_size: Some((40, 30)),
            max_size: Some((160, 100)),
            base_size: Some((0, 0)),
            size_increment: Some((10, 5)),
            ..Default::default()
        }
        .set_normal_hints(&connection, window)
        .unwrap();
        smithay::reexports::x11rb::properties::WmHints {
            initial_state: Some(smithay::reexports::x11rb::properties::WmHintsState::Iconic),
            ..Default::default()
        }
        .set(&connection, window)
        .unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                window,
                atom(b"_NET_WM_STATE"),
                AtomEnum::ATOM,
                &[
                    atom(b"_NET_WM_STATE_FULLSCREEN"),
                    atom(b"_NET_WM_STATE_MAXIMIZED_HORZ"),
                    atom(b"_NET_WM_STATE_MAXIMIZED_VERT"),
                ],
            )
            .unwrap();
        let child = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                child,
                screen.root,
                180,
                150,
                30,
                20,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(0xaa0011),
            )
            .unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                child,
                AtomEnum::WM_TRANSIENT_FOR,
                AtomEnum::WINDOW,
                &[window],
            )
            .unwrap();
        connection.map_window(child).unwrap();
        connection.flush().unwrap();
        stages_tx.send(child).unwrap();
        next.recv().unwrap();
        connection.map_window(window).unwrap();
        let auxiliary = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                auxiliary,
                screen.root,
                0,
                0,
                20,
                20,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .background_pixel(0xffffff),
            )
            .unwrap();
        connection.map_window(auxiliary).unwrap();
        connection.flush().unwrap();
        stages_tx.send(window).unwrap();
        stages_tx.send(child).unwrap();
        stages_tx.send(auxiliary).unwrap();
        next.recv().unwrap();
        let wm_state = connection
            .get_property(false, window, atom(b"WM_STATE"), atom(b"WM_STATE"), 0, 2)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(
            wm_state.value32().unwrap().next(),
            Some(1),
            "unsupported iconic hints must not change the accepted NormalState"
        );
        connection
            .change_window_attributes(
                window,
                &smithay::reexports::x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
                    .background_pixel(0x11aa33),
            )
            .unwrap();
        connection.clear_area(false, window, 0, 0, 0, 0).unwrap();
        connection.flush().unwrap();
        stages_tx.send(window).unwrap();
        next.recv().unwrap();
        connection
            .change_property8(
                PropMode::REPLACE,
                window,
                atom(b"_NET_WM_NAME"),
                atom(b"UTF8_STRING"),
                b"Updated\0X11 title",
            )
            .unwrap();
        connection
            .change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"test\0UpdatedX11\0",
            )
            .unwrap();
        WmSizeHints {
            min_size: Some((40, 30)),
            max_size: Some((160, 100)),
            base_size: Some((0, 0)),
            size_increment: Some((10, 5)),
            aspect: Some((
                smithay::reexports::x11rb::properties::AspectRatio::new(2, 1),
                smithay::reexports::x11rb::properties::AspectRatio::new(2, 1),
            )),
            ..Default::default()
        }
        .set_normal_hints(&connection, window)
        .unwrap();
        connection
            .configure_window(
                window,
                &smithay::reexports::x11rb::protocol::xproto::ConfigureWindowAux::new()
                    .width(43)
                    .height(90),
            )
            .unwrap();
        connection.flush().unwrap();
        stages_tx.send(window).unwrap();
        next.recv().unwrap();
        connection.unmap_window(window).unwrap();
        connection.get_input_focus().unwrap().reply().unwrap();
        stages_tx.send(window).unwrap();
        next.recv().unwrap();
        connection.map_window(window).unwrap();
        connection.flush().unwrap();
        stages_tx.send(window).unwrap();
        next.recv().unwrap();
        // Check exactly the EWMH operations implemented by this milestone.
        let supported = connection
            .get_property(
                false,
                screen.root,
                atom(b"_NET_SUPPORTED"),
                AtomEnum::ATOM,
                0,
                128,
            )
            .unwrap()
            .reply()
            .unwrap();
        let mut advertised: Vec<_> = supported.value32().unwrap().collect();
        advertised.sort_unstable();
        let mut expected: Vec<_> = [
            b"_NET_SUPPORTING_WM_CHECK".as_slice(),
            b"_NET_WM_NAME",
            b"_NET_WM_ICON",
            b"_NET_CLIENT_LIST",
            b"_NET_CLIENT_LIST_STACKING",
            b"_NET_ACTIVE_WINDOW",
            b"_NET_WM_STATE",
            b"_NET_WM_STATE_FOCUSED",
            b"_NET_WM_STATE_MAXIMIZED_VERT",
            b"_NET_WM_STATE_MAXIMIZED_HORZ",
            b"_NET_WM_STATE_FULLSCREEN",
            b"_NET_WM_STATE_ABOVE",
            b"_NET_WM_STATE_HIDDEN",
            b"_NET_WM_STATE_MODAL",
            b"_NET_WM_STATE_DEMANDS_ATTENTION",
            b"_NET_WM_MOVERESIZE",
        ]
        .into_iter()
        .map(atom)
        .collect();
        expected.sort_unstable();
        assert_eq!(advertised, expected);
        loop {
            if let Event::ClientMessage(message) = connection.wait_for_event().unwrap()
                && message.type_ == wm_protocols
                && message.data.as_data32()[0] == wm_delete
            {
                break;
            }
        }
        connection.destroy_window(window).unwrap();
        connection.get_input_focus().unwrap().reply().unwrap();
        stages_tx.send(window).unwrap();
        next.recv().unwrap();
        connection
            .create_window(
                screen.root_depth,
                window,
                screen.root,
                0,
                0,
                60,
                40,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(0xaa22cc),
            )
            .unwrap();
        connection.map_window(window).unwrap();
        connection.flush().unwrap();
        stages_tx.send(window).unwrap();
        next.recv().unwrap();
        // This replacement has no WM_DELETE_WINDOW: closing it must terminate
        // this X client and retire all of its windows, including auxiliaries.
        while connection.wait_for_event().is_ok() {}
        stages_tx.send(window).unwrap();
    });
    let receive = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match stages.try_recv() {
                Ok(window) => return window,
                Err(mpsc::TryRecvError::Empty) => (),
                Err(error) => panic!("X11 worker failed: {error}"),
            }
            assert!(Instant::now() < deadline);
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };
    let early_child = receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(early_child) && window.is_mapped())
    });
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(management.handles().len(), 1);
    assert!(snapshot(&management.handles()[0]).parent.is_none());
    proceed.send(()).unwrap();
    let xid = receive(&mut loop_);
    let child_xid = receive(&mut loop_);
    let auxiliary = receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    until(&mut loop_, &source, |server| {
        server.windows().any(|window| {
            window.x11_window_id() == Some(child_xid)
                && window.is_mapped()
                && window.parent().is_some()
        })
    });
    let id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let id = server
            .windows()
            .find(|window| window.x11_window_id() == Some(xid))
            .unwrap()
            .id()
            .clone();
        assert_eq!(
            server.window(&id).unwrap().title().as_deref(),
            Some("X11 lifecycle")
        );
        assert_eq!(
            server.window(&id).unwrap().app_id().as_deref(),
            Some("AfarX11")
        );
        assert!(server.place_window(&id, (12, 16).into()));
        let child = server
            .windows()
            .find(|window| window.x11_window_id() == Some(child_xid))
            .unwrap()
            .id()
            .clone();
        assert_eq!(server.window(&child).unwrap().parent(), Some(&id));
        assert!(server.place_window(&child, (120, 80).into()));
        assert!(
            server
                .windows()
                .all(|window| window.x11_window_id() != Some(auxiliary))
        );
        server.pointer_motion((20., 20.).into(), smithay::backend::input::InputTime::now());
        assert_eq!(server.pointer_focus(), Some(id.surface.clone()));
        assert!(server.set_keyboard_focus(Some(&id)));
        assert!(server.set_keyboard_focus(None));
        id
    };
    until(&mut loop_, &source, |server| {
        server.window(&id).unwrap().geometry().unwrap().size == (70, 40).into()
    });
    until(&mut loop_, &source, |server| {
        matches!(server.cursor_image(), CursorImage::Surface { surface, .. }
            if server.surface_content(surface).is_some())
    });
    let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new().unwrap();
    until(&mut loop_, &source, |server| {
        scene_pixel(server, &mut renderer) == 0xff2244aa
    });
    sync_client(&mut watcher.client, &mut loop_);
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(management.handles().len(), 2);
    let managed = management
        .handles()
        .into_iter()
        .find(|handle| snapshot(handle).title == "X11 lifecycle")
        .unwrap();
    assert_eq!(snapshot(&managed).app_id, "AfarX11");
    let managed_child = management
        .handles()
        .into_iter()
        .find(|handle| handle != &managed)
        .unwrap();
    assert_eq!(snapshot(&managed_child).parent, Some(managed.id()));
    assert_eq!(watcher.handles().len(), 2);
    let main_handle = watcher
        .handles()
        .into_iter()
        .find(|handle| metadata(handle).title == "X11 lifecycle")
        .unwrap();
    let initial = metadata(&main_handle);
    assert_eq!(initial.app_id, "AfarX11");
    let initial_constraints = source
        .as_source_ref()
        .server()
        .window(&id)
        .unwrap()
        .size_constraints();
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let target = server.window(&id).unwrap().mapping().unwrap();
        assert_eq!(
            server.arrange_windows(|_| vec![WindowPlacement::Tiled {
                target,
                geometry: smithay::utils::Rectangle::new((12, 16).into(), (140, 80).into()),
            }]),
            Ok(OperationOutcome::Accepted)
        );
        assert!(!server.resize_window(&id, (10, 5).into()));
        assert!(!server.place_window(&id, (20, 20).into()));
    }
    until(&mut loop_, &source, |server| {
        let _ = scene_pixel(server, &mut renderer);
        server.window(&id).unwrap().geometry().unwrap().size == (140, 80).into()
    });
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let target = server.window(&id).unwrap().mapping().unwrap();
        assert_eq!(
            server.arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }]),
            Ok(OperationOutcome::Accepted)
        );
    }
    until(&mut loop_, &source, |server| {
        let _ = scene_pixel(server, &mut renderer);
        server.window(&id).unwrap().geometry().unwrap().size == (70, 40).into()
    });
    let child_handle = watcher
        .handles()
        .into_iter()
        .find(|handle| metadata(handle).identifier != initial.identifier)
        .unwrap();
    proceed.send(()).unwrap();
    receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        scene_pixel(server, &mut renderer) == 0xff11aa33
    });
    sync_client(&mut watcher.client, &mut loop_);
    assert_eq!(metadata(&main_handle), initial);
    assert_eq!(events(&main_handle).lock().unwrap().events.len(), 4);
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    proceed.send(()).unwrap();
    receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        let _ = scene_pixel(server, &mut renderer);
        let size = server.window(&id).unwrap().geometry().unwrap().size;
        size.w == 2 * size.h
            && size.w % 10 == 0
            && size.h % 5 == 0
            && (40..=160).contains(&size.w)
            && (30..=100).contains(&size.h)
            && server.window(&id).unwrap().title().as_deref() == Some("Updated\0X11 title")
            && server.window(&id).unwrap().app_id().as_deref() == Some("UpdatedX11")
    });
    sync_client(&mut watcher.client, &mut loop_);
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(snapshot(&managed).title, "Updated\u{fffd}X11 title");
    assert_eq!(snapshot(&managed).app_id, "UpdatedX11");
    assert_eq!(metadata(&main_handle).identifier, initial.identifier);
    assert_eq!(metadata(&main_handle).title, "Updated\u{fffd}X11 title");
    assert_eq!(metadata(&main_handle).app_id, "UpdatedX11");
    assert_eq!(
        initial_constraints.constrain((143, 81).into()),
        (140, 80).into()
    );
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_window_size(&id, (143, 81).into())
    );
    until(&mut loop_, &source, |server| {
        server.window(&id).unwrap().geometry().unwrap().size == (140, 70).into()
    });
    proceed.send(()).unwrap();
    receive(&mut loop_);
    until(&mut loop_, &source, |server| server.window(&id).is_none());
    sync_client(&mut watcher.client, &mut loop_);
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(
        management_events(&managed).lock().unwrap().events.last(),
        Some(&ManagementEvent::Closed)
    );
    assert_eq!(
        events(&main_handle).lock().unwrap().events.last(),
        Some(&ListEvent::Closed)
    );
    proceed.send(()).unwrap();
    receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    let replacement = source
        .as_source_ref()
        .server()
        .windows()
        .find(|window| window.x11_window_id() == Some(xid))
        .unwrap()
        .id()
        .clone();
    assert_ne!(id, replacement);
    sync_client(&mut watcher.client, &mut loop_);
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(management.handles().len(), 3);
    let remapped_managed = management.handles()[2].clone();
    let seat = management.client.probe.seat.as_ref().unwrap().clone();
    managed.close();
    managed.activate(&seat);
    sync_client(&mut management.client, &mut loop_);
    assert!(
        source
            .as_source_ref()
            .server()
            .window(&replacement)
            .unwrap()
            .is_mapped()
    );
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .place_window(&replacement, (12, 16).into())
    );
    remapped_managed.activate(&seat);
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(
        source.as_source_ref().server().keyboard_focus(),
        Some(&replacement)
    );
    assert_eq!(watcher.handles().len(), 3);
    let remapped_handle = watcher.handles()[2].clone();
    let remapped = metadata(&remapped_handle);
    assert_ne!(remapped.identifier, initial.identifier);
    assert_eq!(remapped.title, "Updated\u{fffd}X11 title");
    assert_eq!(remapped.app_id, "UpdatedX11");
    assert!(
        !source
            .as_source_mut()
            .server_mut()
            .place_window(&id, (0, 0).into())
    );
    proceed.send(()).unwrap();
    remapped_managed.close();
    sync_client(&mut management.client, &mut loop_);
    receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.window(&replacement).is_none()
    });
    sync_client(&mut watcher.client, &mut loop_);
    assert_eq!(
        events(&remapped_handle).lock().unwrap().events.last(),
        Some(&ListEvent::Closed)
    );
    proceed.send(()).unwrap();
    receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    let reused = source
        .as_source_ref()
        .server()
        .windows()
        .find(|window| window.x11_window_id() == Some(xid))
        .unwrap()
        .id()
        .clone();
    assert_ne!(replacement, reused);
    sync_client(&mut watcher.client, &mut loop_);
    sync_client(&mut management.client, &mut loop_);
    assert_eq!(management.handles().len(), 4);
    assert_eq!(
        management_events(&remapped_managed)
            .lock()
            .unwrap()
            .events
            .last(),
        Some(&ManagementEvent::Closed)
    );
    assert_eq!(watcher.handles().len(), 4);
    let reused_handle = watcher.handles()[3].clone();
    assert_ne!(metadata(&reused_handle).identifier, remapped.identifier);
    assert_ne!(metadata(&reused_handle).identifier, initial.identifier);
    assert!(
        source
            .as_source_ref()
            .server()
            .windows()
            .find(|window| window.x11_window_id() == Some(child_xid))
            .unwrap()
            .parent()
            .is_none(),
        "a transient must not attach to a recycled XID"
    );
    management.handles()[3].close();
    sync_client(&mut management.client, &mut loop_);
    proceed.send(()).unwrap();
    receive(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .all(|window| window.x11_window_id().is_none())
    });
    worker.join().unwrap();
    sync_client(&mut watcher.client, &mut loop_);
    sync_client(&mut management.client, &mut loop_);
    for handle in management.handles() {
        assert_eq!(
            management_events(&handle).lock().unwrap().events.last(),
            Some(&ManagementEvent::Closed)
        );
    }
    for handle in [&child_handle, &reused_handle] {
        assert_eq!(
            events(handle).lock().unwrap().events.last(),
            Some(&ListEvent::Closed)
        );
    }
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    source.as_source_mut().server_mut().stop_xwayland().unwrap();
    assert!(matches!(
        next_event(&mut loop_, &source, &mut Vec::new()),
        XWaylandEvent::Exited { .. }
    ));
    assert!(!authority.exists());
}

// This owner-selected child speaks Wayland directly over WAYLAND_SOCKET. It
// exercises adversarial requests on the actual privileged process connection,
// without manufacturing client data or granting ordinary clients that role.
const SHELL_CLIENT: &str = r#"#!/usr/bin/python3
import os, socket, struct, pathlib, time
sock = socket.socket(fileno=int(os.environ['WAYLAND_SOCKET']))
case = '$CASE'
report = pathlib.Path('$REPORT')
def write_report(value):
    temporary = report.with_suffix('.tmp')
    temporary.write_text(value)
    temporary.replace(report)
def send(obj, opcode, payload=b''):
    sock.sendall(struct.pack('<II', obj, ((8+len(payload)) << 16) | opcode) + payload)
def ints(obj, opcode, *values):
    send(obj, opcode, struct.pack('<'+'I'*len(values), *values))
def read(n):
    data = b''
    while len(data) < n:
        chunk = sock.recv(n-len(data))
        if not chunk: raise RuntimeError('server closed the connection')
        data += chunk
    return data
def event():
    obj, word = struct.unpack('<II', read(8))
    return obj, word & 65535, read((word >> 16)-8)
ints(1, 1, 2)
ints(1, 0, 3)
globals = {}
while True:
    obj, op, data = event()
    if obj == 2 and op == 0:
        name, length = struct.unpack_from('<II', data)
        interface = data[8:8+length-1].decode()
        globals[interface] = name
    if obj == 3: break
def bind(interface, version, obj):
    text = interface.encode() + b'\0'
    text += bytes((-len(text)) % 4)
    send(2, 0, struct.pack('<II', globals[interface], len(interface)+1) + text + struct.pack('<II', version, obj))
bind('wl_compositor', 5, 4)
bind('xwayland_shell_v1', 1, 5)
if case == 'denied':
    write_report(f"{globals['xwayland_shell_v1']} {globals['zwp_xwayland_keyboard_grab_manager_v1']}")
    while not report.with_suffix('.release').exists(): time.sleep(.005)
ints(4, 0, 6)
ints(5, 1, 7, 6)
# Distinguish protocol rejection from failure to start or parse this fixture.
write_report('sent')
if case == 'zero':
    ints(7, 0, 0, 0)
elif case == 'duplicate':
    ints(7, 0, 1, 0)
    ints(4, 0, 9)
    ints(5, 1, 10, 9)
    ints(10, 0, 1, 0)
elif case == 'role':
    ints(5, 1, 9, 6)
else:
    ints(7, 0, 1, 0)
    if case == 'destroy': ints(7, 1)
    ints(6, 6)
    if case == 'reassign': ints(7, 0, 2, 0)
    else: ints(6, 6)
ints(1, 0, 8)
while True:
    obj, op, data = event()
    if obj == 1 and op == 0: raise RuntimeError('protocol rejected a valid fixture')
    if obj == 8: break
write_report('accepted')
"#;

use wayland_protocols::xwayland::keyboard_grab::zv1::client::zwp_xwayland_keyboard_grab_manager_v1::ZwpXwaylandKeyboardGrabManagerV1;
use wayland_protocols::xwayland::shell::v1::client::xwayland_shell_v1::XwaylandShellV1;
delegate_noop!(Probe: XwaylandShellV1);
delegate_noop!(Probe: ZwpXwaylandKeyboardGrabManagerV1);

#[test]
fn privileged_shell_checks_serial_lifetimes_and_denies_ordinary_bindings() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut survivor = TestClient::connect(&mut server);
    let (mut loop_, source) = attach(server);
    for (case, valid) in [
        ("zero", false),
        ("duplicate", false),
        ("role", false),
        ("reassign", false),
        ("commits", true),
        ("destroy", true),
        ("denied", true),
    ] {
        let script = directory.path().join(format!("{case}.py"));
        let report = directory.path().join(format!("{case}.result"));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script)
            .unwrap()
            .write_all(
                SHELL_CLIENT
                    .replace("$CASE", case)
                    .replace("$REPORT", report.to_str().unwrap())
                    .as_bytes(),
            )
            .unwrap();
        source
            .as_source_mut()
            .server_mut()
            .start_xwayland(options(&script, directory.path(), Duration::from_secs(5)))
            .unwrap();
        if case == "denied" {
            until(&mut loop_, &source, |_| report.exists());
            let names: Vec<u32> = fs::read_to_string(&report)
                .unwrap()
                .split_whitespace()
                .map(|part| part.parse().unwrap())
                .collect();
            let [shell_name, grab_name] = names.as_slice() else {
                panic!("expected two privileged XWayland global names, got {names:?}");
            };
            let mut intruder = TestClient::connect(source.as_source_mut().server_mut());
            assert!(
                !intruder.probe.xwayland_shell_seen,
                "ordinary registry must hide xwayland_shell_v1"
            );
            assert!(
                !intruder.probe.xwayland_keyboard_grab_seen,
                "ordinary registry must hide zwp_xwayland_keyboard_grab_manager_v1"
            );
            let registry = intruder
                .connection
                .display()
                .get_registry(&intruder.queue.handle(), ());
            let _forbidden: XwaylandShellV1 =
                registry.bind(*shell_name, 1, &intruder.queue.handle(), ());
            intruder.connection.flush().unwrap();
            until(&mut loop_, &source, |_| intruder.data.upgrade().is_none());
            assert!(intruder.queue.roundtrip(&mut intruder.probe).is_err());

            let mut grab_intruder = TestClient::connect(source.as_source_mut().server_mut());
            assert!(!grab_intruder.probe.xwayland_keyboard_grab_seen);
            let registry = grab_intruder
                .connection
                .display()
                .get_registry(&grab_intruder.queue.handle(), ());
            let _forbidden: ZwpXwaylandKeyboardGrabManagerV1 =
                registry.bind(*grab_name, 1, &grab_intruder.queue.handle(), ());
            grab_intruder.connection.flush().unwrap();
            until(&mut loop_, &source, |_| grab_intruder.data.upgrade().is_none());
            assert!(grab_intruder.queue.roundtrip(&mut grab_intruder.probe).is_err());

            survivor.sync_with(|| {
                loop_
                    .dispatch(Duration::from_millis(5), &mut Vec::new())
                    .unwrap()
            });
            fs::write(report.with_extension("release"), b"release").unwrap();
        }
        let (status, reason) = match next_event(&mut loop_, &source, &mut Vec::new()) {
            XWaylandEvent::Exited { status, reason } => (status, reason),
            event => panic!("fixture must exit during startup: {event:?}"),
        };
        let result = fs::read_to_string(&report).unwrap();
        assert!(!matches!(reason, XWaylandExit::StartupTimeout));
        if valid {
            // A sync reply proves acceptance; socket cleanup may kill the child
            // while its interpreter is still completing process exit.
            assert_eq!(result, "accepted", "valid {case}: {status}");
        } else {
            assert!(
                !status.success(),
                "invalid {case} was not rejected: {status}; {result}"
            );
            assert_eq!(result, "sent");
        }
        assert!(source.as_source_ref().server().surfaces().next().is_none());
        survivor.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap()
        });
    }
}

mod selection_bridge {
    use super::*;
    use std::os::fd::AsFd;
    use wayland_client::{
        Connection, event_created_child,
        protocol::{
            wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard,
        },
    };
    use wayland_protocols::{
        wp::primary_selection::zv1::client::{
            zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1 as PrimaryManager,
            zwp_primary_selection_device_v1::{
                self as primary_device, ZwpPrimarySelectionDeviceV1 as PrimaryDevice,
            },
            zwp_primary_selection_offer_v1::{
                self as primary_offer, ZwpPrimarySelectionOfferV1 as PrimaryOffer,
            },
            zwp_primary_selection_source_v1::{
                self as primary_source, ZwpPrimarySelectionSourceV1 as PrimarySource,
            },
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel},
    };

    #[derive(Default)]
    pub(super) struct WindowConfigure(pub(super) Vec<u32>);
    pub(super) type WindowConfigureLog = Arc<Mutex<WindowConfigure>>;
    #[derive(Default)]
    pub(super) struct KeyboardEnters(pub(super) Vec<u32>);
    pub(super) type KeyboardEnterLog = Arc<Mutex<KeyboardEnters>>;

    impl Dispatch<xdg_surface::XdgSurface, WindowConfigureLog> for Probe {
        fn event(
            _: &mut Self,
            _: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            log: &WindowConfigureLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                log.lock().unwrap().0.push(serial);
            }
        }
    }

    impl Dispatch<xdg_toplevel::XdgToplevel, WindowConfigureLog> for Probe {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            _: &WindowConfigureLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wl_keyboard::WlKeyboard, KeyboardEnterLog> for Probe {
        fn event(
            _: &mut Self,
            _: &wl_keyboard::WlKeyboard,
            event: wl_keyboard::Event,
            log: &KeyboardEnterLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_keyboard::Event::Enter { serial, .. } = event {
                log.lock().unwrap().0.push(serial);
            }
        }
    }

    #[derive(Default)]
    pub(super) struct Managers {
        pub(super) data: Option<wl_data_device_manager::WlDataDeviceManager>,
        pub(super) primary: Option<PrimaryManager>,
    }
    pub(super) type ManagerLog = Arc<Mutex<Managers>>;

    impl Dispatch<wl_registry::WlRegistry, ManagerLog> for Probe {
        fn event(
            _: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            managers: &ManagerLog,
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                ..
            } = event
            {
                let mut managers = managers.lock().unwrap();
                match interface.as_str() {
                    "wl_data_device_manager" => {
                        managers.data = Some(registry.bind(name, 3, qh, ()));
                    }
                    "zwp_primary_selection_device_manager_v1" => {
                        managers.primary = Some(registry.bind(name, 1, qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    #[derive(Default)]
    pub(super) struct DataState {
        pub(super) selection: Option<wl_data_offer::WlDataOffer>,
        pub(super) selection_seen: usize,
    }
    pub(super) type DataStateLog = Arc<Mutex<DataState>>;
    pub(super) type DataOfferMimes = Arc<Mutex<Vec<String>>>;

    impl Dispatch<wl_data_device::WlDataDevice, DataStateLog> for Probe {
        fn event(
            _: &mut Self,
            _: &wl_data_device::WlDataDevice,
            event: wl_data_device::Event,
            log: &DataStateLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_data_device::Event::Selection { id } = event {
                let mut log = log.lock().unwrap();
                log.selection = id;
                log.selection_seen += 1;
            }
        }
        event_created_child!(Probe, wl_data_device::WlDataDevice, [0 => (wl_data_offer::WlDataOffer, DataOfferMimes::default())]);
    }

    impl Dispatch<wl_data_offer::WlDataOffer, DataOfferMimes> for Probe {
        fn event(
            _: &mut Self,
            _: &wl_data_offer::WlDataOffer,
            event: wl_data_offer::Event,
            mimes: &DataOfferMimes,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_data_offer::Event::Offer { mime_type } = event {
                mimes.lock().unwrap().push(mime_type);
            }
        }
    }

    #[derive(Default)]
    pub(super) struct PrimaryState {
        pub(super) selection: Option<PrimaryOffer>,
        pub(super) selection_seen: usize,
    }
    pub(super) type PrimaryStateLog = Arc<Mutex<PrimaryState>>;
    #[derive(Default)]
    pub(super) struct PrimaryOfferMimes(pub(super) Vec<String>);
    pub(super) type PrimaryOfferLog = Arc<Mutex<PrimaryOfferMimes>>;

    impl Dispatch<PrimaryDevice, PrimaryStateLog> for Probe {
        fn event(
            _: &mut Self,
            _: &PrimaryDevice,
            event: primary_device::Event,
            log: &PrimaryStateLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let primary_device::Event::Selection { id } = event {
                let mut log = log.lock().unwrap();
                log.selection = id;
                log.selection_seen += 1;
            }
        }
        event_created_child!(Probe, PrimaryDevice, [0 => (PrimaryOffer, PrimaryOfferLog::default())]);
    }

    impl Dispatch<PrimaryOffer, PrimaryOfferLog> for Probe {
        fn event(
            _: &mut Self,
            _: &PrimaryOffer,
            event: primary_offer::Event,
            mimes: &PrimaryOfferLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let primary_offer::Event::Offer { mime_type } = event {
                mimes.lock().unwrap().0.push(mime_type);
            }
        }
    }

    #[derive(Default)]
    pub(super) struct PendingSends {
        pub(super) clipboard: Vec<(String, std::os::fd::OwnedFd)>,
        pub(super) primary: Vec<(String, std::os::fd::OwnedFd)>,
    }
    pub(super) type PendingSendLog = Arc<Mutex<PendingSends>>;

    impl Dispatch<wl_data_source::WlDataSource, PendingSendLog> for Probe {
        fn event(
            _: &mut Self,
            _: &wl_data_source::WlDataSource,
            event: wl_data_source::Event,
            log: &PendingSendLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_data_source::Event::Send { mime_type, fd } = event {
                log.lock().unwrap().clipboard.push((mime_type, fd));
            }
        }
    }

    impl Dispatch<PrimarySource, PendingSendLog> for Probe {
        fn event(
            _: &mut Self,
            _: &PrimarySource,
            event: primary_source::Event,
            log: &PendingSendLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let primary_source::Event::Send { mime_type, fd } = event {
                log.lock().unwrap().primary.push((mime_type, fd));
            }
        }
    }

    pub(super) fn pump_client(client: &mut TestClient) {
        let _ = client.connection.flush();
        client.queue.dispatch_pending(&mut client.probe).unwrap();
        if let Some(read) = client.queue.prepare_read() {
            let fd = read.connection_fd();
            let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
            if rustix::event::poll(&mut fds, Some(&rustix::event::Timespec::default())).unwrap() > 0
            {
                let _ = read.read();
                client.queue.dispatch_pending(&mut client.probe).unwrap();
            }
        }
    }

    pub(super) fn read_offer_bytes<F>(
        loop_: &mut EventLoop<'static, Vec<WaylandEvent>>,
        native: &mut TestClient,
        request: F,
    ) -> Vec<u8>
    where
        F: FnOnce(std::os::fd::BorrowedFd<'_>),
    {
        let (reader, writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        request(writer.as_fd());
        drop(writer);
        pump_client(native);
        let (done_tx, done_rx) = mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut reader = reader;
            let mut buf = Vec::new();
            reader.read_to_end(&mut buf).unwrap();
            done_tx.send(buf).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let bytes = loop {
            match done_rx.try_recv() {
                Ok(bytes) => break bytes,
                Err(mpsc::TryRecvError::Empty) => {}
                Err(error) => panic!("reader thread failed: {error}"),
            }
            assert!(Instant::now() < deadline, "timed out reading X11 selection offer");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
            pump_client(native);
        };
        reader_thread.join().unwrap();
        bytes
    }
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_clipboard_and_primary_selection_bridge_and_respect_focus_and_lock() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use selection_bridge::{
        DataOfferMimes, DataStateLog, KeyboardEnterLog, ManagerLog, PendingSendLog,
        PrimaryOfferLog, PrimaryStateLog, WindowConfigureLog, pump_client, read_offer_bytes,
    };
    use smithay::reexports::x11rb::{
        protocol::{
            Event,
            xproto::{
                Atom, AtomEnum, CreateWindowAux, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
                SelectionNotifyEvent, WindowClass,
            },
        },
        wrapper::ConnectionExt as _,
    };

    enum WorkerCmd {
        ReadSelection { primary: bool, mime: &'static [u8] },
        ClaimSelections,
        Stop,
    }

    enum WorkerReply {
        Mapped(u32),
        Selection(Option<Vec<u8>>),
        Claimed,
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (320, 240).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );

    let mut native = TestClient::connect(&mut server);
    let (_native_surface, _native_xdg, _native_top, _native_buf, native_id) = {
        let surface = native.create_surface();
        let cfg = WindowConfigureLog::default();
        let xdg = native.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &native.queue.handle(),
            cfg.clone(),
        );
        let top = xdg.get_toplevel(&native.queue.handle(), cfg.clone());
        surface.commit();
        native.sync(&mut server);
        let serial = *cfg.lock().unwrap().0.last().unwrap();
        let file = fs::File::from(memfd_create(c"afar-x11-sel-shm", MemfdFlags::CLOEXEC).unwrap());
        let (w, h) = (40, 30);
        file.set_len((w * h * 4) as u64).unwrap();
        let pool = native.probe.shm.as_ref().unwrap().create_pool(
            std::os::fd::AsFd::as_fd(&file),
            w * h * 4,
            &native.queue.handle(),
            (),
        );
        let buffer = pool.create_buffer(
            0,
            w,
            h,
            w * 4,
            wayland_client::protocol::wl_shm::Format::Argb8888,
            &native.queue.handle(),
            Arc::new(AtomicUsize::new(0)),
        );
        pool.destroy();
        xdg.ack_configure(serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surface.commit();
        native.sync(&mut server);
        let sid = native.server_surface(&server, &surface).id();
        let id = server
            .windows()
            .find(|window| window.surface_id() == &sid)
            .unwrap()
            .id()
            .clone();
        (surface, xdg, top, (file, buffer), id)
    };
    let keyboard_log = KeyboardEnterLog::default();
    let _keyboard = native.probe.seat.as_ref().unwrap().get_keyboard(
        &native.queue.handle(),
        keyboard_log.clone(),
    );
    native.sync(&mut server);
    let managers = ManagerLog::default();
    native
        .connection
        .display()
        .get_registry(&native.queue.handle(), managers.clone());
    native.sync(&mut server);
    let managers = managers.lock().unwrap();
    let data_mgr = managers.data.clone().unwrap();
    let primary_mgr = managers.primary.clone().unwrap();
    drop(managers);
    let seat = native.probe.seat.as_ref().unwrap().clone();
    let data_log = DataStateLog::default();
    let data_device = data_mgr.get_data_device(&seat, &native.queue.handle(), data_log.clone());
    let primary_log = PrimaryStateLog::default();
    let primary_device = primary_mgr.get_device(&seat, &native.queue.handle(), primary_log.clone());
    native.sync(&mut server);

    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let sync_native = |native: &mut TestClient, loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        native.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap()
        });
    };
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &conn.setup().roots[0];
        let window = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            window,
            screen.root,
            0,
            0,
            60,
            40,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(0x224466)
                .event_mask(EventMask::PROPERTY_CHANGE),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(window).unwrap();
        conn.clear_area(false, window, 0, 0, 0, 0).unwrap();
        conn.flush().unwrap();

        let intern = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let clipboard_atom = intern(b"CLIPBOARD");
        let primary_atom = intern(b"PRIMARY");
        let utf8_atom = intern(b"UTF8_STRING");
        let targets_atom = intern(b"TARGETS");
        let recv_prop = intern(b"AFAR_TEST_SEL");

        reply_tx.send(WorkerReply::Mapped(window)).unwrap();

        let serve_selection_request = |req: smithay::reexports::x11rb::protocol::xproto::SelectionRequestEvent| {
            let mut prop = AtomEnum::NONE.into();
            if req.property != u32::from(AtomEnum::NONE) {
                if req.target == targets_atom {
                    conn.change_property32(
                        PropMode::REPLACE,
                        req.requestor,
                        req.property,
                        AtomEnum::ATOM,
                        &[targets_atom, utf8_atom],
                    )
                    .unwrap();
                    prop = req.property;
                } else if req.target == utf8_atom {
                    let payload = if req.selection == clipboard_atom {
                        b"x11-clip".as_slice()
                    } else {
                        b"x11-primary".as_slice()
                    };
                    conn.change_property8(
                        PropMode::REPLACE,
                        req.requestor,
                        req.property,
                        utf8_atom,
                        payload,
                    )
                    .unwrap();
                    prop = req.property;
                }
            }
            conn.send_event(
                false,
                req.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: prop,
                },
            )
            .unwrap();
            conn.flush().unwrap();
        };

        loop {
            while let Some(event) = conn.poll_for_event().unwrap() {
                if let Event::SelectionRequest(req) = event {
                    serve_selection_request(req);
                }
            }
            match cmd_rx.try_recv() {
                Ok(WorkerCmd::ReadSelection { primary, mime }) => {
                    let selection = if primary { primary_atom } else { clipboard_atom };
                    let target: Atom = intern(mime);
                    conn.delete_property(window, recv_prop).unwrap();
                    conn.convert_selection(window, selection, target, recv_prop, 0u32)
                        .unwrap();
                    conn.flush().unwrap();
                    let data = loop {
                        match conn.wait_for_event().unwrap() {
                            Event::SelectionNotify(notify) if notify.requestor == window => {
                                if notify.property == u32::from(AtomEnum::NONE) {
                                    break None;
                                }
                                let reply = conn
                                    .get_property(true, window, recv_prop, AtomEnum::ANY, 0, 1024)
                                    .unwrap()
                                    .reply()
                                    .unwrap();
                                break Some(reply.value);
                            }
                            Event::SelectionRequest(req) => serve_selection_request(req),
                            _ => {}
                        }
                    };
                    reply_tx.send(WorkerReply::Selection(data)).unwrap();
                }
                Ok(WorkerCmd::ClaimSelections) => {
                    conn.set_selection_owner(window, clipboard_atom, 0u32).unwrap();
                    conn.set_selection_owner(window, primary_atom, 0u32).unwrap();
                    conn.flush().unwrap();
                    reply_tx.send(WorkerReply::Claimed).unwrap();
                }
                Ok(WorkerCmd::Stop) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    });

    let WorkerReply::Mapped(xid) = reply_rx.recv().unwrap() else {
        panic!("expected mapped X11 window");
    };
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    let x11_id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        assert!(server.place_window(&native_id, (0, 0).into()));
        let x11_id = server
            .windows()
            .find(|window| window.x11_window_id() == Some(xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&x11_id, (80, 0).into()));
        assert!(server.set_keyboard_focus(Some(&native_id)));
        x11_id
    };
    sync_native(&mut native, &mut loop_);
    let serial = *keyboard_log.lock().unwrap().0.last().unwrap();

    // Native client owns both Clipboard and Primary selections.
    let pending_sends = PendingSendLog::default();
    let clip_src = data_mgr.create_data_source(&native.queue.handle(), pending_sends.clone());
    clip_src.offer("text/plain;charset=utf-8".into());
    data_device.set_selection(Some(&clip_src), serial);
    let prim_src = primary_mgr.create_source(&native.queue.handle(), pending_sends.clone());
    prim_src.offer("text/plain;charset=utf-8".into());
    primary_device.set_selection(Some(&prim_src), serial);
    sync_native(&mut native, &mut loop_);

    let wait_worker = |loop_: &mut EventLoop<Vec<WaylandEvent>>,
                       native: &mut TestClient,
                       pending_sends: &PendingSendLog| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(reply) = reply_rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < deadline, "X11 selection worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
            pump_client(native);
            let (clip_sends, prim_sends) = {
                let mut guard = pending_sends.lock().unwrap();
                (
                    std::mem::take(&mut guard.clipboard),
                    std::mem::take(&mut guard.primary),
                )
            };
            for (_, fd) in clip_sends {
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(b"wl-clip");
            }
            for (_, fd) in prim_sends {
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(b"wl-primary");
            }
        }
    };

    // 1. Unfocused X11 cannot read Wayland selections.
    cmd_tx
        .send(WorkerCmd::ReadSelection {
            primary: false,
            mime: b"UTF8_STRING",
        })
        .unwrap();
    let WorkerReply::Selection(denied) = wait_worker(&mut loop_, &mut native, &pending_sends) else {
        panic!("expected selection reply");
    };
    assert_eq!(denied, None, "unfocused X11 client must not read clipboard");

    // 2. Focused X11 reads Wayland clipboard and primary selections.
    assert!(source.as_source_mut().server_mut().set_keyboard_focus(Some(&x11_id)));
    loop_.dispatch(Duration::from_millis(5), &mut Vec::new()).unwrap();

    cmd_tx
        .send(WorkerCmd::ReadSelection {
            primary: false,
            mime: b"UTF8_STRING",
        })
        .unwrap();
    let WorkerReply::Selection(x11_got_clip) =
        wait_worker(&mut loop_, &mut native, &pending_sends)
    else {
        panic!("expected selection reply");
    };
    assert_eq!(x11_got_clip.as_deref(), Some(b"wl-clip".as_slice()));

    cmd_tx
        .send(WorkerCmd::ReadSelection {
            primary: true,
            mime: b"UTF8_STRING",
        })
        .unwrap();
    let WorkerReply::Selection(x11_got_prim) =
        wait_worker(&mut loop_, &mut native, &pending_sends)
    else {
        panic!("expected selection reply");
    };
    assert_eq!(x11_got_prim.as_deref(), Some(b"wl-primary".as_slice()));

    // 3. Compositor-owned PNG clipboard reaches X11.
    let png_bytes = b"\x89PNG\r\n\x1a\nclip";
    source
        .as_source_mut()
        .server_mut()
        .set_clipboard_png(Arc::from(png_bytes.as_slice()));
    loop_.dispatch(Duration::from_millis(5), &mut Vec::new()).unwrap();
    cmd_tx
        .send(WorkerCmd::ReadSelection {
            primary: false,
            mime: b"image/png",
        })
        .unwrap();
    let WorkerReply::Selection(x11_got_png) = wait_worker(&mut loop_, &mut native, &pending_sends)
    else {
        panic!("expected selection reply");
    };
    assert_eq!(x11_got_png.as_deref(), Some(png_bytes.as_slice()));

    // 4. X11 claims CLIPBOARD + PRIMARY; focused native Wayland client reads both.
    cmd_tx.send(WorkerCmd::ClaimSelections).unwrap();
    assert!(matches!(
        wait_worker(&mut loop_, &mut native, &pending_sends),
        WorkerReply::Claimed
    ));
    assert!(source.as_source_mut().server_mut().set_keyboard_focus(Some(&native_id)));
    until(&mut loop_, &source, |_| {
        pump_client(&mut native);
        let data = data_log.lock().unwrap();
        let prim = primary_log.lock().unwrap();
        let clip_ready = data.selection.as_ref().is_some_and(|offer| {
            offer
                .data::<DataOfferMimes>()
                .unwrap()
                .lock()
                .unwrap()
                .iter()
                .any(|mime| mime == "text/plain;charset=utf-8")
        });
        let prim_ready = prim.selection.as_ref().is_some_and(|offer| {
            offer
                .data::<PrimaryOfferLog>()
                .unwrap()
                .lock()
                .unwrap()
                .0
                .iter()
                .any(|mime| mime == "text/plain;charset=utf-8")
        });
        clip_ready && prim_ready
    });
    let clip_offer = data_log.lock().unwrap().selection.clone().unwrap();
    let clip_bytes = read_offer_bytes(&mut loop_, &mut native, |fd| {
        clip_offer.receive("text/plain;charset=utf-8".into(), fd);
    });
    assert_eq!(clip_bytes, b"x11-clip");

    let prim_offer = primary_log.lock().unwrap().selection.clone().unwrap();
    let prim_bytes = read_offer_bytes(&mut loop_, &mut native, |fd| {
        prim_offer.receive("text/plain;charset=utf-8".into(), fd);
    });
    assert_eq!(prim_bytes, b"x11-primary");

    // 5. Stopping XWayland clears X11-owned Wayland selections.
    let seen_clip_before_exit = data_log.lock().unwrap().selection_seen;
    let seen_prim_before_exit = primary_log.lock().unwrap().selection_seen;
    cmd_tx.send(WorkerCmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
    sync_native(&mut native, &mut loop_);
    let data = data_log.lock().unwrap();
    let prim = primary_log.lock().unwrap();
    assert!(data.selection_seen > seen_clip_before_exit && data.selection.is_none());
    assert!(prim.selection_seen > seen_prim_before_exit && prim.selection.is_none());
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_hidpi_scaling_sets_client_scale_xsettings_and_updates_dynamically() {
    use smithay::reexports::x11rb::{
        protocol::xproto::{
            Atom, AtomEnum, CreateWindowAux, EventMask, PropMode, WindowClass,
        },
        wrapper::ConnectionExt as _,
    };
    use std::collections::BTreeMap;

    fn parse_xsettings_integers(data: &[u8]) -> BTreeMap<String, i32> {
        let mut out = BTreeMap::new();
        if data.len() < 12 {
            return out;
        }
        let le = data[0] == 0;
        let read_u16 = |b: &[u8]| {
            let arr: [u8; 2] = b.try_into().unwrap();
            if le { u16::from_le_bytes(arr) } else { u16::from_be_bytes(arr) }
        };
        let read_i32 = |b: &[u8]| {
            let arr: [u8; 4] = b.try_into().unwrap();
            if le { i32::from_le_bytes(arr) } else { i32::from_be_bytes(arr) }
        };
        let count = read_i32(&data[8..12]).max(0) as usize;
        let mut off = 12usize;
        for _ in 0..count {
            if off + 4 > data.len() {
                break;
            }
            let ty = data[off];
            let name_len = read_u16(&data[off + 2..off + 4]) as usize;
            off += 4;
            let pad = (4 - (name_len % 4)) % 4;
            if off + name_len + pad + 4 > data.len() {
                break;
            }
            let name = String::from_utf8(data[off..off + name_len].to_vec()).unwrap();
            off += name_len + pad + 4;
            if ty == 0 && off + 4 <= data.len() {
                out.insert(name, read_i32(&data[off..off + 4]));
                off += 4;
            } else {
                break;
            }
        }
        out
    }

    enum Cmd {
        ConfigureAndRead,
        ReadAfterScale,
        Stop,
    }
    enum Reply {
        Initial {
            screen_size: (u16, u16),
            xsettings: BTreeMap<String, i32>,
            window: u32,
        },
        Geometry {
            width: u16,
            height: u16,
        },
        AfterScale {
            xsettings: BTreeMap<String, i32>,
            width: u16,
            height: u16,
        },
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    let initial_cfg = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 60_000,
        size: (640, 480).into(),
        scale: 2.0,
        location: (0, 0).into(),
    };
    server.publish_output(OutputDescription::nested(), initial_cfg);
    let output_id = server.output_identity().unwrap();
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &conn.setup().roots[0];
        let screen_size = (screen.width_in_pixels, screen.height_in_pixels);
        let intern = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let sel_atom: Atom = intern(b"_XSETTINGS_S0");
        let prop_atom: Atom = intern(b"_XSETTINGS_SETTINGS");

        let read_xsettings = || -> BTreeMap<String, i32> {
            let owner = conn
                .get_selection_owner(sel_atom)
                .unwrap()
                .reply()
                .unwrap()
                .owner;
            if owner == smithay::reexports::x11rb::NONE {
                return BTreeMap::new();
            }
            let prop = conn
                .get_property(false, owner, prop_atom, prop_atom, 0, 4096)
                .unwrap()
                .reply()
                .unwrap();
            parse_xsettings_integers(&prop.value)
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        let xsettings = loop {
            let map = read_xsettings();
            if map.contains_key("Xft/DPI") {
                break map;
            }
            assert!(Instant::now() < deadline, "timed out waiting for initial XSETTINGS");
            std::thread::sleep(Duration::from_millis(5));
        };

        let window = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            window,
            screen.root,
            0,
            0,
            200,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(0x336699)
                .event_mask(EventMask::STRUCTURE_NOTIFY),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"hidpi\0AfarHiDpi\0",
        )
        .unwrap();
        conn.map_window(window).unwrap();
        conn.clear_area(false, window, 0, 0, 0, 0).unwrap();
        conn.flush().unwrap();

        reply_tx
            .send(Reply::Initial {
                screen_size,
                xsettings,
                window,
            })
            .unwrap();

        loop {
            match cmd_rx.recv() {
                Ok(Cmd::ConfigureAndRead) => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let (width, height) = loop {
                        let geom = conn.get_geometry(window).unwrap().reply().unwrap();
                        if geom.width == 240 && geom.height == 160 {
                            break (geom.width, geom.height);
                        }
                        assert!(
                            Instant::now() < deadline,
                            "expected configure to scale 120x80 -> 240x160, got {}x{}",
                            geom.width,
                            geom.height
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    reply_tx.send(Reply::Geometry { width, height }).unwrap();
                }
                Ok(Cmd::ReadAfterScale) => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let (xsettings, width, height) = loop {
                        let map = read_xsettings();
                        let geom = conn.get_geometry(window).unwrap().reply().unwrap();
                        if map.get("Xft/DPI") == Some(&147456)
                            && geom.width == 180
                            && geom.height == 120
                        {
                            break (map, geom.width, geom.height);
                        }
                        assert!(
                            Instant::now() < deadline,
                            "expected 1.5x XSETTINGS (147456) and 180x120 geom, got {map:?} and {}x{}",
                            geom.width,
                            geom.height
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    reply_tx
                        .send(Reply::AfterScale {
                            xsettings,
                            width,
                            height,
                        })
                        .unwrap();
                }
                Ok(Cmd::Stop) | Err(_) => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(reply) = reply_rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < deadline, "XWayland HiDPI worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let Reply::Initial {
        screen_size,
        xsettings,
        window: xid,
    } = wait_reply(&mut loop_)
    else {
        panic!("expected initial reply");
    };
    assert_eq!(screen_size, (640, 480));
    assert_eq!(xsettings.get("Xft/DPI"), Some(&196608));
    assert_eq!(xsettings.get("Gdk/WindowScalingFactor"), Some(&2));
    assert_eq!(xsettings.get("Gdk/UnscaledDPI"), Some(&98304));

    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    let x11_id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let win = server
            .windows()
            .find(|window| window.x11_window_id() == Some(xid))
            .unwrap();
        assert_eq!(win.geometry().unwrap().size, (100, 50).into());
        let id = win.id().clone();
        assert!(server.place_window(&id, (10, 20).into()));
        assert!(server.configure_window(&id, (120, 80).into()).is_none());
        id
    };

    cmd_tx.send(Cmd::ConfigureAndRead).unwrap();
    let Reply::Geometry { width, height } = wait_reply(&mut loop_) else {
        panic!("expected geometry reply");
    };
    assert_eq!((width, height), (240, 160));

    assert!(source.as_source_mut().server_mut().configure_output(
        &output_id,
        OutputConfiguration {
            scale: 1.5,
            ..initial_cfg
        },
    ));
    let _ = x11_id;

    cmd_tx.send(Cmd::ReadAfterScale).unwrap();
    let Reply::AfterScale {
        xsettings: updated_xsettings,
        width: scaled_w,
        height: scaled_h,
    } = wait_reply(&mut loop_)
    else {
        panic!("expected updated scale reply");
    };
    assert_eq!(updated_xsettings.get("Xft/DPI"), Some(&147456));
    assert_eq!(updated_xsettings.get("Gdk/WindowScalingFactor"), Some(&1));
    assert_eq!(updated_xsettings.get("Gdk/UnscaledDPI"), Some(&147456));
    assert_eq!((scaled_w, scaled_h), (180, 120));

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_hidpi_fixed_size_hints_do_not_double_scale() {
    use smithay::reexports::x11rb::{
        properties::WmSizeHints,
        protocol::xproto::{AtomEnum, CreateWindowAux, PropMode, WindowClass},
        wrapper::ConnectionExt as _,
    };

    enum Cmd {
        ReadSize,
        Stop,
    }
    enum Reply {
        Mapped(u32),
        Size(u16, u16),
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (2560, 1600).into(),
            scale: 1.5,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();

    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let screen = &conn.setup().roots[0];

        let utility = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            utility,
            screen.root,
            704,
            83,
            81,
            759,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(0xefefef),
        )
        .unwrap();
        let window_type = atom(b"_NET_WM_WINDOW_TYPE");
        let utility_type = atom(b"_NET_WM_WINDOW_TYPE_UTILITY");
        conn.change_property32(
            PropMode::REPLACE,
            utility,
            window_type,
            AtomEnum::ATOM,
            &[utility_type],
        )
        .unwrap();
        WmSizeHints {
            min_size: Some((81, 759)),
            max_size: Some((81, 759)),
            base_size: Some((0, 0)),
            size_increment: Some((2, 2)),
            ..Default::default()
        }
        .set_normal_hints(&conn, utility)
        .unwrap();
        conn.map_window(utility).unwrap();
        conn.clear_area(false, utility, 0, 0, 0, 0).unwrap();
        conn.flush().unwrap();
        reply_tx.send(Reply::Mapped(utility)).unwrap();

        while let Ok(Cmd::ReadSize) = cmd_rx.recv() {
            let geom = conn.get_geometry(utility).unwrap().reply().unwrap();
            reply_tx
                .send(Reply::Size(geom.width, geom.height))
                .unwrap();
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(reply) = reply_rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < deadline, "X11 HiDPI hints worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let Reply::Mapped(utility_xid) = wait_reply(&mut loop_) else {
        panic!("expected Mapped reply");
    };
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(utility_xid) && window.is_mapped())
    });

    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let utility_win = server
            .windows()
            .find(|window| window.x11_window_id() == Some(utility_xid))
            .unwrap();
        assert!(utility_win.prefers_floating());
        assert!(utility_win.size_constraints().is_fixed_size());
        assert_eq!(utility_win.geometry().unwrap().size, (54, 506).into());
        let id = utility_win.id().clone();
        assert!(server.place_window(&id, (469, 55).into()));
        assert_eq!(
            server.window(&id).unwrap().geometry().unwrap().size,
            (54, 506).into()
        );
    }

    loop_
        .dispatch(Duration::from_millis(20), &mut Vec::new())
        .unwrap();
    cmd_tx.send(Cmd::ReadSize).unwrap();
    let Reply::Size(width, height) = wait_reply(&mut loop_) else {
        panic!("expected Size reply");
    };
    assert_eq!((width, height), (81, 759));

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_keyboard_grab_inhibits_shortcuts_and_respects_focus_and_override() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use selection_bridge::WindowConfigureLog;
    use smithay::{
        backend::input::{InputTime, KeyState},
        input::keyboard::{Keycode, xkb::keysyms},
        reexports::x11rb::{
            CURRENT_TIME,
            protocol::{
                Event,
                xproto::{CreateWindowAux, EventMask, GrabMode, GrabStatus, WindowClass},
            },
        },
    };
    use std::{cell::Cell, rc::Rc};

    enum Cmd {
        Grab,
        Ungrab,
        WaitKeyRelease(u8),
        Stop,
    }
    enum Reply {
        Mapped(u32),
        Done,
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (640, 480).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );

    let shortcut_hits = Rc::new(Cell::new(0usize));
    let captured = shortcut_hits.clone();
    server.set_keyboard_filter(move |_, symbol, _, inhibited, _, _| {
        match symbol.modified_sym().raw() {
            keysyms::KEY_F12 => KeyboardAction::ToggleShortcutInhibition,
            keysyms::KEY_F6 if !inhibited => {
                captured.set(captured.get() + 1);
                KeyboardAction::Consume
            }
            _ => KeyboardAction::Forward,
        }
    });

    let mut native = TestClient::connect(&mut server);
    let (_native_surface, _native_xdg, _native_top, _native_buf, native_id) = {
        let surface = native.create_surface();
        let cfg = WindowConfigureLog::default();
        let xdg = native.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &native.queue.handle(),
            cfg.clone(),
        );
        let top = xdg.get_toplevel(&native.queue.handle(), cfg.clone());
        surface.commit();
        native.sync(&mut server);
        let serial = *cfg.lock().unwrap().0.last().unwrap();
        let file = fs::File::from(memfd_create(c"afar-x11-grab-shm", MemfdFlags::CLOEXEC).unwrap());
        let (w, h) = (40, 30);
        file.set_len((w * h * 4) as u64).unwrap();
        let pool = native.probe.shm.as_ref().unwrap().create_pool(
            std::os::fd::AsFd::as_fd(&file),
            w * h * 4,
            &native.queue.handle(),
            (),
        );
        let buffer = pool.create_buffer(
            0,
            w,
            h,
            w * 4,
            wayland_client::protocol::wl_shm::Format::Argb8888,
            &native.queue.handle(),
            Arc::new(AtomicUsize::new(0)),
        );
        pool.destroy();
        xdg.ack_configure(serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surface.commit();
        native.sync(&mut server);
        let sid = native.server_surface(&server, &surface).id();
        let id = server
            .windows()
            .find(|window| window.surface_id() == &sid)
            .unwrap()
            .id()
            .clone();
        (surface, xdg, top, (file, buffer), id)
    };

    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &conn.setup().roots[0];
        let window = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            window,
            screen.root,
            0,
            0,
            100,
            80,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(0x224466)
                .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(window).unwrap();
        conn.clear_area(false, window, 0, 0, 0, 0).unwrap();
        conn.flush().unwrap();
        reply_tx.send(Reply::Mapped(window)).unwrap();

        loop {
            match cmd_rx.recv() {
                Ok(Cmd::Grab) => {
                    let reply = conn
                        .grab_keyboard(
                            false,
                            window,
                            CURRENT_TIME,
                            GrabMode::ASYNC,
                            GrabMode::ASYNC,
                        )
                        .unwrap()
                        .reply()
                        .unwrap();
                    assert_eq!(reply.status, GrabStatus::SUCCESS);
                    conn.flush().unwrap();
                    reply_tx.send(Reply::Done).unwrap();
                }
                Ok(Cmd::Ungrab) => {
                    conn.ungrab_keyboard(CURRENT_TIME).unwrap().check().unwrap();
                    conn.flush().unwrap();
                    reply_tx.send(Reply::Done).unwrap();
                }
                Ok(Cmd::WaitKeyRelease(detail)) => {
                    let mut saw_press = false;
                    loop {
                        match conn.wait_for_event().unwrap() {
                            Event::KeyPress(ev) if ev.detail == detail => {
                                saw_press = true;
                            }
                            Event::KeyRelease(ev) if ev.detail == detail && saw_press => {
                                break;
                            }
                            _ => {}
                        }
                    }
                    reply_tx.send(Reply::Done).unwrap();
                }
                Ok(Cmd::Stop) | Err(_) => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(reply) = reply_rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < deadline, "X11 keyboard grab worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let Reply::Mapped(xid) = wait_reply(&mut loop_) else {
        panic!("expected Mapped reply");
    };
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    let x11_id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let x11_id = server
            .windows()
            .find(|window| window.x11_window_id() == Some(xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&native_id, (0, 0).into()));
        assert!(server.place_window(&x11_id, (80, 0).into()));
        assert!(server.set_keyboard_focus(Some(&x11_id)));
        x11_id
    };
    until(&mut loop_, &source, |server| {
        !server.keyboard_handoff_pending()
    });
    assert!(!source.as_source_ref().server().keyboard_shortcuts_inhibited());

    // 1. Focused X11 window calling XGrabKeyboard inhibits compositor shortcuts and receives F6.
    cmd_tx.send(Cmd::Grab).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    until(&mut loop_, &source, |server| {
        server.keyboard_shortcuts_inhibited()
    });

    let send_evdev = |loop_: &mut EventLoop<Vec<WaylandEvent>>,
                      source: &Dispatcher<'static, WaylandSource, Vec<WaylandEvent>>,
                      evdev: u32,
                      time: u32| {
        {
            let mut guard = source.as_source_mut();
            let server = guard.server_mut();
            server.keyboard_key(
                Keycode::new(evdev + 8),
                KeyState::Pressed,
                InputTime::from_millis(time),
            );
            server.keyboard_key(
                Keycode::new(evdev + 8),
                KeyState::Released,
                InputTime::from_millis(time + 1),
            );
            server.flush().unwrap();
        }
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap();
    };

    let f6_evdev = 64u32;
    let f12_evdev = 88u32;
    send_evdev(&mut loop_, &source, f6_evdev, 1);
    cmd_tx
        .send(Cmd::WaitKeyRelease((f6_evdev + 8) as u8))
        .unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    assert_eq!(shortcut_hits.get(), 0, "F6 must reach grabbing X11 window");

    // 2. User override (ToggleShortcutInhibition via F12) disables X11 grab inhibition.
    send_evdev(&mut loop_, &source, f12_evdev, 3);
    assert!(
        !source.as_source_ref().server().keyboard_shortcuts_inhibited(),
        "F12 must toggle off X11 grab shortcut inhibition"
    );
    send_evdev(&mut loop_, &source, f6_evdev, 5);
    assert_eq!(shortcut_hits.get(), 1);

    // 3. Re-grabbing X11 keyboard does not override the user's surface toggle.
    cmd_tx.send(Cmd::Ungrab).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    until(&mut loop_, &source, |server| {
        !server.keyboard_shortcuts_inhibited()
    });
    cmd_tx.send(Cmd::Grab).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    loop_
        .dispatch(Duration::from_millis(20), &mut Vec::new())
        .unwrap();
    assert!(
        !source.as_source_ref().server().keyboard_shortcuts_inhibited(),
        "re-grabbing cannot bypass user override"
    );
    send_evdev(&mut loop_, &source, f6_evdev, 7);
    assert_eq!(shortcut_hits.get(), 2);

    // 4. Re-enabling via F12 restores inhibition, and moving focus to native clears it.
    send_evdev(&mut loop_, &source, f12_evdev, 9);
    assert!(source.as_source_ref().server().keyboard_shortcuts_inhibited());

    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&native_id))
    );
    loop_
        .dispatch(Duration::from_millis(5), &mut Vec::new())
        .unwrap();
    assert!(
        !source.as_source_ref().server().keyboard_shortcuts_inhibited(),
        "X11 grab must not inhibit shortcuts when focus moves to a native window"
    );
    assert_eq!(source.as_source_ref().server().keyboard_focus(), Some(&native_id));
    send_evdev(&mut loop_, &source, f6_evdev, 11);
    assert_eq!(shortcut_hits.get(), 3);

    // 5. Returning focus to the X11 window restores inhibition until XUngrabKeyboard.
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&x11_id))
    );
    until(&mut loop_, &source, |server| {
        !server.keyboard_handoff_pending() && server.keyboard_shortcuts_inhibited()
    });

    cmd_tx.send(Cmd::Ungrab).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    until(&mut loop_, &source, |server| {
        !server.keyboard_shortcuts_inhibited()
    });
    send_evdev(&mut loop_, &source, f6_evdev, 13);
    assert_eq!(shortcut_hits.get(), 4);

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_utility_window_position_and_configure_request_moves() {
    use smithay::{
        reexports::x11rb::{
            protocol::xproto::{
                AtomEnum, ConfigureWindowAux, CreateWindowAux, PropMode, WindowClass,
            },
            wrapper::ConnectionExt as _,
        },
        utils::Rectangle,
    };

    enum Cmd {
        Move(i32, i32),
        Sync(i32, i32),
        Stop,
    }
    enum Reply {
        Initial { normal: u32, utility: u32 },
        Coords { x: i32, y: i32 },
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (1280, 800).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();

    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let screen = &conn.setup().roots[0];

        let normal = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            normal,
            screen.root,
            0,
            0,
            80,
            60,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(0x223344),
        )
        .unwrap();
        conn.map_window(normal).unwrap();
        conn.clear_area(false, normal, 0, 0, 0, 0).unwrap();

        let utility = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            utility,
            screen.root,
            420,
            90,
            48,
            300,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(0x884422),
        )
        .unwrap();
        let window_type = atom(b"_NET_WM_WINDOW_TYPE");
        let utility_type = atom(b"_NET_WM_WINDOW_TYPE_UTILITY");
        conn.change_property32(
            PropMode::REPLACE,
            utility,
            window_type,
            AtomEnum::ATOM,
            &[utility_type],
        )
        .unwrap();
        conn.map_window(utility).unwrap();
        conn.clear_area(false, utility, 0, 0, 0, 0).unwrap();
        conn.flush().unwrap();

        reply_tx.send(Reply::Initial { normal, utility }).unwrap();

        let root_coords = |window: u32| {
            let reply = conn
                .translate_coordinates(window, screen.root, 0, 0)
                .unwrap()
                .reply()
                .unwrap();
            (i32::from(reply.dst_x), i32::from(reply.dst_y))
        };

        loop {
            match cmd_rx.recv() {
                Ok(Cmd::Move(x, y)) => {
                    conn.configure_window(utility, &ConfigureWindowAux::new().x(x).y(y))
                        .unwrap();
                    conn.flush().unwrap();
                    reply_tx
                        .send(Reply::Coords {
                            x: root_coords(utility).0,
                            y: root_coords(utility).1,
                        })
                        .unwrap();
                }
                Ok(Cmd::Sync(expected_x, expected_y)) => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let (x, y) = loop {
                        let coords = root_coords(utility);
                        if coords == (expected_x, expected_y) {
                            break coords;
                        }
                        if Instant::now() >= deadline {
                            break coords;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    reply_tx.send(Reply::Coords { x, y }).unwrap();
                }
                Ok(Cmd::Stop) | Err(_) => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(reply) = reply_rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < deadline, "X11 utility worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let Reply::Initial {
        normal: normal_xid,
        utility: utility_xid,
    } = wait_reply(&mut loop_)
    else {
        panic!("expected Initial reply");
    };

    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(normal_xid) && window.is_mapped())
            && server
                .windows()
                .any(|window| window.x11_window_id() == Some(utility_xid) && window.is_mapped())
    });

    let (utility_id, utility_size) = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let normal_win = server
            .windows()
            .find(|window| window.x11_window_id() == Some(normal_xid))
            .unwrap();
        assert!(!normal_win.prefers_floating());
        assert_eq!(normal_win.x11_requested_location(), None);

        let utility_win = server
            .windows()
            .find(|window| window.x11_window_id() == Some(utility_xid))
            .unwrap();
        assert!(utility_win.prefers_floating());
        assert_eq!(
            utility_win.x11_requested_location(),
            Some((420, 90).into())
        );
        let id = utility_win.id().clone();
        let size = utility_win.geometry().unwrap().size;
        assert!(server.place_window(&id, (420, 90).into()));
        (id, size)
    };

    // Moving a placed floating X11 window via ConfigureRequest updates compositor and X11 coords.
    cmd_tx.send(Cmd::Move(560, 140)).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Coords { .. }));
    until(&mut loop_, &source, |server| {
        server.window(&utility_id).and_then(Window::location) == Some((560, 140).into())
    });
    cmd_tx.send(Cmd::Sync(560, 140)).unwrap();
    assert!(matches!(
        wait_reply(&mut loop_),
        Reply::Coords { x: 560, y: 140 }
    ));

    // Out-of-bounds ConfigureRequest moves clamp to the reachable output work area.
    let clamped_x = 1280 - utility_size.w;
    cmd_tx.send(Cmd::Move(5000, -200)).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Coords { .. }));
    until(&mut loop_, &source, |server| {
        server.window(&utility_id).and_then(Window::location) == Some((clamped_x, 0).into())
    });
    cmd_tx.send(Cmd::Sync(clamped_x, 0)).unwrap();
    let Reply::Coords { x, y } = wait_reply(&mut loop_) else {
        panic!("expected Coords reply");
    };
    assert_eq!((x, y), (clamped_x, 0));

    // While tiled, client ConfigureRequest(x, y) cannot move the window away from its tile.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let mapping = server.window(&utility_id).unwrap().mapping().unwrap();
        assert!(
            server
                .arrange_windows(|_| {
                    vec![WindowPlacement::Tiled {
                        target: mapping,
                        geometry: Rectangle::new((0, 0).into(), (640, 800).into()),
                    }]
                })
                .is_ok()
        );
        assert_eq!(
            server.window(&utility_id).unwrap().location(),
            Some((0, 0).into())
        );
    }
    cmd_tx.send(Cmd::Sync(0, 0)).unwrap();
    let Reply::Coords { x, y } = wait_reply(&mut loop_) else {
        panic!("expected tiled Coords reply");
    };
    assert_eq!((x, y), (0, 0));

    cmd_tx.send(Cmd::Move(300, 200)).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Coords { .. }));
    for _ in 0..5 {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap();
    }
    assert_eq!(
        source
            .as_source_ref()
            .server()
            .window(&utility_id)
            .unwrap()
            .location(),
        Some((0, 0).into())
    );
    cmd_tx.send(Cmd::Sync(0, 0)).unwrap();
    let Reply::Coords { x, y } = wait_reply(&mut loop_) else {
        panic!("expected tiled Coords reply after blocked move");
    };
    assert_eq!((x, y), (0, 0));

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_override_redirect_renders_routes_pointer_moves_and_retires() {
    use smithay::{
        backend::input::{ButtonState, InputTime},
        reexports::x11rb::protocol::{
            Event,
            xproto::{ConfigureWindowAux, CreateWindowAux, EventMask, WindowClass},
        },
    };

    enum Cmd {
        MapOr,
        WaitButtonPress,
        MoveOr(i32, i32),
        UnmapOr,
        Stop,
    }
    enum Reply {
        MainMapped(u32),
        OrMapped(u32),
        ButtonPressAt(i16, i16),
        Done,
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (320, 240).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();

    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &conn.setup().roots[0];

        let main_xid = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            main_xid,
            screen.root,
            10,
            10,
            120,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(0x2244aa),
        )
        .unwrap();
        conn.map_window(main_xid).unwrap();
        conn.clear_area(false, main_xid, 0, 0, 0, 0).unwrap();
        conn.flush().unwrap();

        reply_tx.send(Reply::MainMapped(main_xid)).unwrap();
        let mut or_xid = None;

        loop {
            match cmd_rx.recv() {
                Ok(Cmd::MapOr) => {
                    let xid = conn.generate_id().unwrap();
                    conn.create_window(
                        screen.root_depth,
                        xid,
                        screen.root,
                        40,
                        30,
                        60,
                        40,
                        0,
                        WindowClass::INPUT_OUTPUT,
                        0,
                        &CreateWindowAux::new()
                            .override_redirect(1)
                            .background_pixel(0xee4422)
                            .event_mask(
                                EventMask::BUTTON_PRESS
                                    | EventMask::BUTTON_RELEASE
                                    | EventMask::POINTER_MOTION,
                            ),
                    )
                    .unwrap();
                    conn.map_window(xid).unwrap();
                    conn.clear_area(false, xid, 0, 0, 0, 0).unwrap();
                    conn.flush().unwrap();
                    or_xid = Some(xid);
                    reply_tx.send(Reply::OrMapped(xid)).unwrap();
                }
                Ok(Cmd::WaitButtonPress) => {
                    let xid = or_xid.unwrap();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let pos = loop {
                        if let Some(ev) = conn.poll_for_event().unwrap() {
                            if let Event::ButtonPress(bp) = ev
                                && bp.event == xid
                            {
                                break (bp.event_x, bp.event_y);
                            }
                            continue;
                        }
                        assert!(Instant::now() < deadline, "X11 OR ButtonPress timed out");
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    reply_tx.send(Reply::ButtonPressAt(pos.0, pos.1)).unwrap();
                }
                Ok(Cmd::MoveOr(x, y)) => {
                    let xid = or_xid.unwrap();
                    conn.configure_window(xid, &ConfigureWindowAux::new().x(x).y(y))
                        .unwrap();
                    conn.get_input_focus().unwrap().reply().unwrap();
                    reply_tx.send(Reply::Done).unwrap();
                }
                Ok(Cmd::UnmapOr) => {
                    let xid = or_xid.unwrap();
                    conn.unmap_window(xid).unwrap();
                    conn.get_input_focus().unwrap().reply().unwrap();
                    reply_tx.send(Reply::Done).unwrap();
                }
                Ok(Cmd::Stop) | Err(_) => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(reply) = reply_rx.try_recv() {
                return reply;
            }
            assert!(Instant::now() < deadline, "X11 OR worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let Reply::MainMapped(main_xid) = wait_reply(&mut loop_) else {
        panic!("expected MainMapped reply");
    };
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(main_xid) && window.is_mapped())
    });

    let main_id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let id = server
            .windows()
            .find(|window| window.x11_window_id() == Some(main_xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&id, (10, 10).into()));
        assert!(server.set_keyboard_focus(Some(&id)));
        id
    };
    until(&mut loop_, &source, |server| {
        !server.keyboard_handoff_pending() && server.keyboard_focus() == Some(&main_id)
    });

    cmd_tx.send(Cmd::MapOr).unwrap();
    let Reply::OrMapped(or_xid) = wait_reply(&mut loop_) else {
        panic!("expected OrMapped reply");
    };

    let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new().unwrap();
    until(&mut loop_, &source, |server| {
        scene_pixel_at(server, &mut renderer, (50, 40)) == 0xffee4422
    });
    assert!(
        source
            .as_source_ref()
            .server()
            .windows()
            .all(|window| window.x11_window_id() != Some(or_xid))
    );
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        assert_eq!(
            scene_pixel_at(server, &mut renderer, (15, 15)),
            0xff2244aa
        );
        server.pointer_motion((50., 40.).into(), InputTime::now());
        let focus = server.pointer_focus().unwrap();
        assert_ne!(
            focus, main_id.surface,
            "pointer over OR popup must target OR surface instead of main window"
        );
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.flush().unwrap();
    }

    cmd_tx.send(Cmd::WaitButtonPress).unwrap();
    let Reply::ButtonPressAt(bx, by) = wait_reply(&mut loop_) else {
        panic!("expected ButtonPressAt reply");
    };
    assert_eq!((bx, by), (10, 10));
    assert_eq!(
        source.as_source_ref().server().keyboard_focus(),
        Some(&main_id)
    );

    // Moving the OR window updates scene rendering and pointer hit-testing.
    cmd_tx.send(Cmd::MoveOr(140, 80)).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    until(&mut loop_, &source, |server| {
        scene_pixel_at(server, &mut renderer, (150, 90)) == 0xffee4422
    });
    assert_eq!(
        scene_pixel_at(
            source.as_source_mut().server_mut(),
            &mut renderer,
            (50, 40)
        ),
        0xff2244aa
    );

    // Unmapping removes the OR window cleanly and restores pointer focus underneath.
    cmd_tx.send(Cmd::UnmapOr).unwrap();
    assert!(matches!(wait_reply(&mut loop_), Reply::Done));
    until(&mut loop_, &source, |server| {
        scene_pixel_at(server, &mut renderer, (150, 90)) == 0xff000000
    });
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion((50., 40.).into(), InputTime::now());
        assert_eq!(server.pointer_focus(), Some(main_id.surface.clone()));
    }

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_net_wm_moveresize_moves_and_resizes_floating_windows() {
    use smithay::{
        backend::input::{ButtonState, InputTime},
        reexports::x11rb::protocol::{
            Event,
            xproto::{ClientMessageEvent, CreateWindowAux, EventMask, WindowClass},
        },
    };

    enum Cmd {
        SendMoveResize {
            x_root: u32,
            y_root: u32,
            direction: u32,
            button: u32,
        },
        WaitButtonPressAndSendMoveResize {
            x_root: u32,
            y_root: u32,
            direction: u32,
            button: u32,
        },
        Stop,
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (640, 480).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();

    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &conn.setup().roots[0];
        let moveresize_atom = conn
            .intern_atom(false, b"_NET_WM_MOVERESIZE")
            .unwrap()
            .reply()
            .unwrap()
            .atom;

        let xid = conn.generate_id().unwrap();
        conn.create_window(
            screen.root_depth,
            xid,
            screen.root,
            0,
            0,
            160,
            120,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(0x336699)
                .event_mask(
                    EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::STRUCTURE_NOTIFY,
                ),
        )
        .unwrap();
        conn.map_window(xid).unwrap();
        conn.flush().unwrap();
        reply_tx.send(xid).unwrap();

        let send_moveresize = |x_root: u32, y_root: u32, direction: u32, button: u32| {
            let msg = ClientMessageEvent::new(
                32,
                xid,
                moveresize_atom,
                [x_root, y_root, direction, button, 1],
            );
            conn.send_event(
                false,
                screen.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                msg,
            )
            .unwrap();
            conn.get_input_focus().unwrap().reply().unwrap();
        };

        loop {
            match cmd_rx.recv() {
                Ok(Cmd::SendMoveResize {
                    x_root,
                    y_root,
                    direction,
                    button,
                }) => {
                    send_moveresize(x_root, y_root, direction, button);
                    reply_tx.send(0).unwrap();
                }
                Ok(Cmd::WaitButtonPressAndSendMoveResize {
                    x_root,
                    y_root,
                    direction,
                    button,
                }) => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        if let Some(ev) = conn.poll_for_event().unwrap() {
                            if let Event::ButtonPress(bp) = ev
                                && bp.event == xid
                            {
                                break;
                            }
                            continue;
                        }
                        assert!(Instant::now() < deadline, "X11 ButtonPress timed out");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    send_moveresize(x_root, y_root, direction, button);
                    conn.flush().unwrap();
                    reply_tx.send(0).unwrap();
                }
                Ok(Cmd::Stop) | Err(_) => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(value) = reply_rx.try_recv() {
                return value;
            }
            assert!(Instant::now() < deadline, "X11 moveresize worker timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let xid = wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == Some(xid) && window.is_mapped())
    });
    let id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let id = server
            .windows()
            .find(|window| window.x11_window_id() == Some(xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&id, (100, 80).into()));
        id
    };

    // 1. Without a held pointer button, _NET_WM_MOVERESIZE must be rejected.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion((180., 140.).into(), InputTime::now());
        server.flush().unwrap();
    }
    cmd_tx
        .send(Cmd::SendMoveResize {
            x_root: 180,
            y_root: 140,
            direction: 8,
            button: 1,
        })
        .unwrap();
    wait_reply(&mut loop_);
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        assert!(!server.state.pointer_interacting());
        server.pointer_motion((220., 170.).into(), InputTime::now());
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((100, 80).into())
        );
    }

    // 2. Client-initiated move while holding button 1 moves the window.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion((180., 140.).into(), InputTime::now());
        assert_eq!(server.pointer_focus(), Some(id.surface.clone()));
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        server.flush().unwrap();
    }
    cmd_tx
        .send(Cmd::WaitButtonPressAndSendMoveResize {
            x_root: 180,
            y_root: 140,
            direction: 8,
            button: 1,
        })
        .unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.state.pointer_interacting()
    });
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion((260., 190.).into(), InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.flush().unwrap();
        assert!(!server.state.pointer_interacting());
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((180, 130).into())
        );
    }

    // 3. Client-initiated BottomRight resize while holding button 1 grows the window.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion((335., 245.).into(), InputTime::now());
        assert_eq!(server.pointer_focus(), Some(id.surface.clone()));
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        server.flush().unwrap();
    }
    cmd_tx
        .send(Cmd::WaitButtonPressAndSendMoveResize {
            x_root: 335,
            y_root: 245,
            direction: 4,
            button: 1,
        })
        .unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.state.pointer_interacting()
    });
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion((375., 275.).into(), InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.flush().unwrap();
        assert!(!server.state.pointer_interacting());
    }
    let mut renderer = smithay::backend::renderer::pixman::PixmanRenderer::new().unwrap();
    until(&mut loop_, &source, |server| {
        let _ = scene_pixel_at(server, &mut renderer, (190, 140));
        server
            .window(&id)
            .and_then(|window| window.geometry())
            .is_some_and(|geom| geom.size == (200, 150).into())
    });
    assert_eq!(
        source
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .location(),
        Some((180, 130).into())
    );

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_ewmh_minimize_modal_activation_and_attention_lifecycle() {
    use smithay::reexports::x11rb::{
        connection::Connection as _,
        protocol::xproto::{
            AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
            WindowClass,
        },
        rust_connection::RustConnection,
        wrapper::ConnectionExt as _,
    };

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (800, 600).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, xauthority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        other => panic!("unexpected startup event: {other:?}"),
    };
    let authentication = cookie(&xauthority);

    #[derive(Clone, Copy)]
    enum Target {
        Main,
        Sibling,
    }
    enum Cmd {
        MapModal,
        SendWmChangeState(Target, u32),
        SendActiveWindow(Target, Option<Target>),
        UnmapModal,
        ReadStates(Target),
        Stop,
    }
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (reply_tx, reply_rx) = mpsc::channel::<(Option<u32>, Vec<u32>)>();
    let (xids_tx, xids_rx) = mpsc::channel::<(u32, u32)>();

    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let connection = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &connection.setup().roots[0];
        let atom = |name: &[u8]| connection.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let wm_change_state = atom(b"WM_CHANGE_STATE");
        let wm_state_atom = atom(b"WM_STATE");
        let net_wm_state = atom(b"_NET_WM_STATE");
        let net_wm_state_hidden = atom(b"_NET_WM_STATE_HIDDEN");
        let net_wm_state_modal = atom(b"_NET_WM_STATE_MODAL");
        let net_wm_state_demands = atom(b"_NET_WM_STATE_DEMANDS_ATTENTION");
        let net_active_window = atom(b"_NET_ACTIVE_WINDOW");

        let main = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                main,
                screen.root,
                0,
                0,
                240,
                160,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(0x224466),
            )
            .unwrap();
        connection.map_window(main).unwrap();

        let sibling = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                sibling,
                screen.root,
                0,
                0,
                240,
                160,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(0x336644),
            )
            .unwrap();
        connection.map_window(sibling).unwrap();

        let modal = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                modal,
                screen.root,
                0,
                0,
                140,
                100,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(0x664422),
            )
            .unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                modal,
                AtomEnum::WM_TRANSIENT_FOR,
                AtomEnum::WINDOW,
                &[main],
            )
            .unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                modal,
                net_wm_state,
                AtomEnum::ATOM,
                &[net_wm_state_modal],
            )
            .unwrap();
        connection.flush().unwrap();
        xids_tx.send((main, sibling)).unwrap();
        xids_tx.send((modal, 0)).unwrap();

        let resolve = |target: Target| match target {
            Target::Main => main,
            Target::Sibling => sibling,
        };
        let send_root_client_message = |conn: &RustConnection, window: u32, type_: u32, data: [u32; 5]| {
            let event = ClientMessageEvent::new(32, window, type_, data);
            conn.send_event(
                false,
                screen.root,
                EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
                event,
            )
            .unwrap();
            conn.flush().unwrap();
        };

        for cmd in cmd_rx {
            match cmd {
                Cmd::MapModal => {
                    connection.map_window(modal).unwrap();
                    connection.flush().unwrap();
                    reply_tx.send((None, Vec::new())).unwrap();
                }
                Cmd::SendWmChangeState(target, state) => {
                    send_root_client_message(
                        &connection,
                        resolve(target),
                        wm_change_state,
                        [state, 0, 0, 0, 0],
                    );
                    reply_tx.send((None, Vec::new())).unwrap();
                }
                Cmd::SendActiveWindow(target, current) => {
                    let cur = current.map_or(0, resolve);
                    send_root_client_message(
                        &connection,
                        resolve(target),
                        net_active_window,
                        [1, 0, cur, 0, 0],
                    );
                    reply_tx.send((None, Vec::new())).unwrap();
                }
                Cmd::UnmapModal => {
                    connection.unmap_window(modal).unwrap();
                    connection.flush().unwrap();
                    reply_tx.send((None, Vec::new())).unwrap();
                }
                Cmd::ReadStates(target) => {
                    let w = resolve(target);
                    let wm = connection
                        .get_property(false, w, wm_state_atom, wm_state_atom, 0, 2)
                        .unwrap()
                        .reply()
                        .unwrap()
                        .value32()
                        .and_then(|mut it| it.next());
                    let net = connection
                        .get_property(false, w, net_wm_state, AtomEnum::ATOM, 0, 32)
                        .unwrap()
                        .reply()
                        .unwrap()
                        .value32()
                        .map(|it| it.collect::<Vec<_>>())
                        .unwrap_or_default();
                    let mut flags = Vec::new();
                    if net.contains(&net_wm_state_hidden) {
                        flags.push(1);
                    }
                    if net.contains(&net_wm_state_demands) {
                        flags.push(2);
                    }
                    if net.contains(&net_wm_state_modal) {
                        flags.push(3);
                    }
                    reply_tx.send((wm, flags)).unwrap();
                }
                Cmd::Stop => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| -> (Option<u32>, Vec<u32>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match reply_rx.try_recv() {
                Ok(val) => return val,
                Err(mpsc::TryRecvError::Empty) => (),
                Err(err) => panic!("worker channel error: {err}"),
            }
            assert!(Instant::now() < deadline);
            loop_.dispatch(Duration::from_millis(5), &mut Vec::new()).unwrap();
        }
    };

    let (main_xid, sibling_xid) = xids_rx.recv().unwrap();
    let (modal_xid, _) = xids_rx.recv().unwrap();
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|w| w.x11_window_id() == Some(main_xid) && w.is_mapped())
            && server
                .windows()
                .any(|w| w.x11_window_id() == Some(sibling_xid) && w.is_mapped())
    });

    let (main_id, sibling_id) = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let main_id = server
            .windows()
            .find(|w| w.x11_window_id() == Some(main_xid))
            .unwrap()
            .id()
            .clone();
        let sibling_id = server
            .windows()
            .find(|w| w.x11_window_id() == Some(sibling_xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&main_id, (20, 20).into()));
        assert!(server.place_window(&sibling_id, (320, 20).into()));
        assert!(server.set_keyboard_focus(Some(&main_id)));
        (main_id, sibling_id)
    };

    // 1. Client WM_CHANGE_STATE IconicState minimizes and sets _NET_WM_STATE_HIDDEN + WM_STATE=3.
    cmd_tx.send(Cmd::SendWmChangeState(Target::Main, 3)).unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.window(&main_id).is_some_and(Window::is_minimized)
    });
    cmd_tx.send(Cmd::ReadStates(Target::Main)).unwrap();
    let (wm_state, flags) = wait_reply(&mut loop_);
    assert_eq!(wm_state, Some(3));
    assert!(
        flags.contains(&1),
        "minimized window must advertise _NET_WM_STATE_HIDDEN"
    );

    // Restoring clears _NET_WM_STATE_HIDDEN and restores WM_STATE=1.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        assert!(server.set_window_minimized(&main_id, false));
        server.flush().unwrap();
    }
    until(&mut loop_, &source, |server| {
        server.window(&main_id).is_some_and(|w| !w.is_minimized())
    });
    cmd_tx.send(Cmd::ReadStates(Target::Main)).unwrap();
    let (wm_state, flags) = wait_reply(&mut loop_);
    assert_eq!(wm_state, Some(1));
    assert!(!flags.contains(&1));

    // 2. X11 modal child redirects focus from parent and restores parent focus when unmapped.
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&main_id))
    );
    cmd_tx.send(Cmd::MapModal).unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.windows().any(|w| {
            w.x11_window_id() == Some(modal_xid) && w.is_mapped() && w.parent() == Some(&main_id)
        })
    });
    let modal_id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let modal_id = server
            .windows()
            .find(|w| w.x11_window_id() == Some(modal_xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.window(&modal_id).unwrap().is_modal());
        assert!(server.place_window(&modal_id, (60, 60).into()));
        modal_id
    };
    until(&mut loop_, &source, |server| {
        server.keyboard_focus() == Some(&modal_id)
    });
    assert_eq!(
        source.as_source_ref().server().keyboard_focus_target(&main_id),
        Some(modal_id.clone())
    );
    cmd_tx.send(Cmd::UnmapModal).unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.keyboard_focus() == Some(&main_id)
    });

    // 3. Same-client _NET_ACTIVE_WINDOW queues activation; unfocused _NET_ACTIVE_WINDOW sets DEMANDS_ATTENTION.
    cmd_tx
        .send(Cmd::SendActiveWindow(Target::Sibling, Some(Target::Main)))
        .unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.state.activation.has_pending()
    });
    assert_eq!(
        source.as_source_mut().server_mut().take_activation_request(),
        Some(sibling_id.clone())
    );

    // Clear focus so an unsolicited _NET_ACTIVE_WINDOW is treated as background attention demand.
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(None)
    );
    cmd_tx.send(Cmd::SendActiveWindow(Target::Sibling, None)).unwrap();
    wait_reply(&mut loop_);
    until(&mut loop_, &source, |server| server.state.bell.active());
    assert!(!source.as_source_ref().server().state.activation.has_pending());
    cmd_tx.send(Cmd::ReadStates(Target::Sibling)).unwrap();
    let (_, flags) = wait_reply(&mut loop_);
    assert!(
        flags.contains(&2),
        "unfocused activation request must set _NET_WM_STATE_DEMANDS_ATTENTION"
    );

    // Focusing clears _NET_WM_STATE_DEMANDS_ATTENTION.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        assert!(server.set_keyboard_focus(Some(&sibling_id)));
        server.flush().unwrap();
    }
    cmd_tx.send(Cmd::ReadStates(Target::Sibling)).unwrap();
    let (_, flags) = wait_reply(&mut loop_);
    assert!(!flags.contains(&2));

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_net_wm_icon_lifecycle() {
    use smithay::reexports::x11rb::{
        connection::Connection as _,
        protocol::xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, PropMode,
            WindowClass,
        },
        rust_connection::RustConnection,
        wrapper::ConnectionExt as _,
    };

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.enable_desktop_observations();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (1280, 720).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, xauthority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        other => panic!("unexpected startup event: {other:?}"),
    };
    let authentication = cookie(&xauthority);

    enum Cmd {
        Repaint,
        RewriteSame,
        UpdateIcon,
        DeleteIcon,
        Stop,
    }
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (xid_tx, xid_rx) = mpsc::channel::<(u32, bool)>();

    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let connection = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let screen = &connection.setup().roots[0];
        let atom = |name: &[u8]| connection.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let net_supported = atom(b"_NET_SUPPORTED");
        let net_wm_icon = atom(b"_NET_WM_ICON");

        let supported = connection
            .get_property(false, screen.root, net_supported, AtomEnum::ATOM, 0, 128)
            .unwrap()
            .reply()
            .unwrap()
            .value32()
            .map(|it| it.collect::<Vec<_>>())
            .unwrap_or_default();
        let has_net_wm_icon = supported.contains(&net_wm_icon);

        let initial_icon: Vec<u32> = vec![
            // Frame 1: 2x2 with translucent, transparent, and opaque pixels
            2, 2, 0x80ff8040, 0x00ffffff, 0xff112233, 0xff445566,
            // Frame 2: 4x2 non-square frame
            4, 2, 0xff010101, 0xff020202, 0xff030303, 0xff040404, 0xff050505, 0xff060606,
            0xff070707, 0xff080808,
        ];
        let updated_icon: Vec<u32> = vec![2, 2, 0xffaa1122, 0xffbb3344, 0xffcc5566, 0xffdd7788];

        let win = connection.generate_id().unwrap();
        connection
            .create_window(
                screen.root_depth,
                win,
                screen.root,
                0,
                0,
                200,
                140,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().background_pixel(0x224466),
            )
            .unwrap();
        connection
            .change_property32(
                PropMode::REPLACE,
                win,
                net_wm_icon,
                AtomEnum::CARDINAL,
                &initial_icon,
            )
            .unwrap();
        connection.map_window(win).unwrap();
        connection.flush().unwrap();
        xid_tx.send((win, has_net_wm_icon)).unwrap();

        for cmd in cmd_rx {
            match cmd {
                Cmd::Repaint => {
                    connection
                        .change_window_attributes(
                            win,
                            &ChangeWindowAttributesAux::new().background_pixel(0x335577),
                        )
                        .unwrap();
                    connection.clear_area(false, win, 0, 0, 0, 0).unwrap();
                    connection.flush().unwrap();
                    done_tx.send(()).unwrap();
                }
                Cmd::RewriteSame => {
                    connection
                        .change_property32(
                            PropMode::REPLACE,
                            win,
                            net_wm_icon,
                            AtomEnum::CARDINAL,
                            &initial_icon,
                        )
                        .unwrap();
                    connection.flush().unwrap();
                    done_tx.send(()).unwrap();
                }
                Cmd::UpdateIcon => {
                    connection
                        .change_property32(
                            PropMode::REPLACE,
                            win,
                            net_wm_icon,
                            AtomEnum::CARDINAL,
                            &updated_icon,
                        )
                        .unwrap();
                    connection.flush().unwrap();
                    done_tx.send(()).unwrap();
                }
                Cmd::DeleteIcon => {
                    connection.delete_property(win, net_wm_icon).unwrap();
                    connection.flush().unwrap();
                    done_tx.send(()).unwrap();
                }
                Cmd::Stop => break,
            }
        }
    });

    let wait_done = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match done_rx.try_recv() {
                Ok(()) => return,
                Err(mpsc::TryRecvError::Empty) => (),
                Err(err) => panic!("worker channel error: {err}"),
            }
            assert!(Instant::now() < deadline);
            loop_.dispatch(Duration::from_millis(5), &mut Vec::new()).unwrap();
        }
    };

    let (xid, has_net_wm_icon) = xid_rx.recv().unwrap();
    assert!(has_net_wm_icon, "_NET_SUPPORTED must include _NET_WM_ICON");

    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|w| w.x11_window_id() == Some(xid) && w.is_mapped() && w.icon().is_some())
    });

    let (id, initial_icon_id) = {
        let guard = source.as_source_ref();
        let server = guard.server();
        let window = server
            .windows()
            .find(|w| w.x11_window_id() == Some(xid))
            .unwrap();
        let icon = window.icon().expect("_NET_WM_ICON must populate window icon");
        assert!(icon.name().is_none());
        assert_eq!(icon.images().len(), 2);
        assert_eq!((icon.images()[0].width(), icon.images()[0].height()), (2, 2));
        assert_eq!(
            icon.images()[0].pixels(),
            &[0x80804020, 0x00000000, 0xff112233, 0xff445566]
        );
        assert_eq!((icon.images()[1].width(), icon.images()[1].height()), (4, 2));
        let (rw, rh, bytes) = crate::wayland::desktop_icon::resolve_window_icon_argb(window, 32)
            .expect("X11 pixel icon must resolve to titlebar/switcher ARGB");
        assert_eq!((rw, rh), (32, 32));
        assert_eq!(bytes.len(), 32 * 32 * 4);
        (window.id().clone(), icon.id())
    };

    // Subsequent Wayland surface commits from X11 repaints must not clear the X11 icon.
    cmd_tx.send(Cmd::Repaint).unwrap();
    wait_done(&mut loop_);
    for _ in 0..10 {
        loop_.dispatch(Duration::from_millis(10), &mut Vec::new()).unwrap();
    }
    assert_eq!(
        source
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .icon()
            .map(|icon| icon.id()),
        Some(initial_icon_id),
        "Wayland surface commit on X11 window must preserve _NET_WM_ICON"
    );

    // Rewriting identical _NET_WM_ICON must keep the existing snapshot id.
    source
        .as_source_mut()
        .server_mut()
        .observe_desktop(|_, _| {});
    cmd_tx.send(Cmd::RewriteSame).unwrap();
    wait_done(&mut loop_);
    for _ in 0..10 {
        loop_.dispatch(Duration::from_millis(10), &mut Vec::new()).unwrap();
    }
    assert_eq!(
        source
            .as_source_ref()
            .server()
            .window(&id)
            .unwrap()
            .icon()
            .map(|icon| icon.id()),
        Some(initial_icon_id)
    );

    // Updating _NET_WM_ICON must replace pixels, advance id, and emit WindowChange::Full.
    source
        .as_source_mut()
        .server_mut()
        .observe_desktop(|_, _| {});
    cmd_tx.send(Cmd::UpdateIcon).unwrap();
    wait_done(&mut loop_);
    until(&mut loop_, &source, |server| {
        server
            .window(&id)
            .and_then(Window::icon)
            .is_some_and(|icon| icon.id() != initial_icon_id)
    });
    let updated_icon = source
        .as_source_ref()
        .server()
        .window(&id)
        .unwrap()
        .icon()
        .unwrap()
        .clone();
    assert_eq!(updated_icon.images().len(), 1);
    assert_eq!(
        updated_icon.images()[0].pixels(),
        &[0xffaa1122, 0xffbb3344, 0xffcc5566, 0xffdd7788]
    );
    source
        .as_source_mut()
        .server_mut()
        .observe_desktop(|_, changes| {
            assert!(matches!(changes.windows.get(&id), Some(WindowChange::Full)));
        });

    // Deleting _NET_WM_ICON must clear Window::icon() and emit WindowChange::Full.
    cmd_tx.send(Cmd::DeleteIcon).unwrap();
    wait_done(&mut loop_);
    until(&mut loop_, &source, |server| {
        server.window(&id).is_some_and(|w| w.icon().is_none())
    });
    source
        .as_source_mut()
        .server_mut()
        .observe_desktop(|_, changes| {
            assert!(matches!(changes.windows.get(&id), Some(WindowChange::Full)));
        });

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_stacking_order_routes_clicks_to_frontmost_overlapping_dialog_and_space() {
    use smithay::{
        backend::input::{ButtonState, InputTime},
        reexports::x11rb::{
            connection::Connection as _,
            protocol::{
                Event,
                xproto::{
                    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
                    WindowClass,
                },
            },
            rust_connection::RustConnection,
            wrapper::ConnectionExt as _,
        },
        utils::{Logical, Point},
    };

    enum Cmd {
        ReadStacking,
        WaitButtonPress,
        MapOther,
        Stop,
    }
    enum Reply {
        Stacking(Vec<u32>),
        ButtonPress { window: u32, x: i16, y: i16 },
        OtherMapped(u32),
    }

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.set_client_window_decorations(true);
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (900, 600).into(),
            scale: 1.5,
            location: (0, 0).into(),
        },
    );
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("not ready: {event:?}"),
    };
    let authentication = cookie(&authority);
    let (xids_tx, xids_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (reply_tx, reply_rx) = mpsc::channel::<Reply>();

    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let stream = DefaultStream::from_unix_stream(socket).unwrap().0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        let root = conn.setup().roots[0].root;
        let depth = conn.setup().roots[0].root_depth;
        let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let net_client_list_stacking = atom(b"_NET_CLIENT_LIST_STACKING");

        let create_mapped = |w: u16, h: u16, transient_for: Option<u32>| {
            let wid = conn.generate_id().unwrap();
            conn.create_window(
                depth,
                wid,
                root,
                0,
                0,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new()
                    .background_pixel(0x336699)
                    .event_mask(EventMask::BUTTON_PRESS | EventMask::EXPOSURE),
            )
            .unwrap();
            if let Some(parent) = transient_for {
                conn.change_property32(
                    PropMode::REPLACE,
                    wid,
                    AtomEnum::WM_TRANSIENT_FOR,
                    AtomEnum::WINDOW,
                    &[parent],
                )
                .unwrap();
            }
            conn.map_window(wid).unwrap();
            conn.flush().unwrap();
            wid
        };

        // Main window (300x240 X11 px = 200x160 logical at 1.5x) and transient child
        // (180x120 X11 px = 120x80 logical at 1.5x).
        let main_xid = create_mapped(300, 240, None);
        let dialog_xid = create_mapped(180, 120, Some(main_xid));
        xids_tx.send((main_xid, dialog_xid)).unwrap();

        loop {
            match cmd_rx.recv() {
                Ok(Cmd::ReadStacking) => {
                    let reply = conn
                        .get_property(
                            false,
                            root,
                            net_client_list_stacking,
                            AtomEnum::WINDOW,
                            0,
                            32,
                        )
                        .unwrap()
                        .reply()
                        .unwrap();
                    let list = reply
                        .value32()
                        .map(|iter| iter.collect::<Vec<_>>())
                        .unwrap_or_default();
                    reply_tx.send(Reply::Stacking(list)).unwrap();
                }
                Ok(Cmd::WaitButtonPress) => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let hit = loop {
                        let mut found = None;
                        while let Some(ev) = conn.poll_for_event().unwrap() {
                            if let Event::ButtonPress(bp) = ev {
                                found = Some((bp.event, bp.event_x, bp.event_y));
                                break;
                            }
                        }
                        if let Some(hit) = found {
                            break hit;
                        }
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for X11 ButtonPress"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    reply_tx
                        .send(Reply::ButtonPress {
                            window: hit.0,
                            x: hit.1,
                            y: hit.2,
                        })
                        .unwrap();
                }
                Ok(Cmd::MapOther) => {
                    let other_xid = create_mapped(240, 180, None);
                    reply_tx.send(Reply::OtherMapped(other_xid)).unwrap();
                }
                Ok(Cmd::Stop) | Err(_) => break,
            }
        }
    });

    let wait_reply = |loop_: &mut EventLoop<Vec<WaylandEvent>>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match reply_rx.try_recv() {
                Ok(reply) => return reply,
                Err(mpsc::TryRecvError::Empty) => (),
                Err(error) => panic!("X11 worker failed: {error}"),
            }
            assert!(Instant::now() < deadline, "X11 worker reply timed out");
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap();
        }
    };

    let (main_xid, dialog_xid) = xids_rx.recv().unwrap();
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|w| w.x11_window_id() == Some(main_xid) && w.is_mapped())
            && server.windows().any(|w| {
                w.x11_window_id() == Some(dialog_xid) && w.is_mapped() && w.parent().is_some()
            })
    });

    let (main_id, dialog_id) = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let main_id = server
            .windows()
            .find(|w| w.x11_window_id() == Some(main_xid))
            .unwrap()
            .id()
            .clone();
        let dialog_id = server
            .windows()
            .find(|w| w.x11_window_id() == Some(dialog_xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&main_id, (20, 20).into()));
        assert!(server.place_window(&dialog_id, (50, 50).into()));
        server.flush().unwrap();
        (main_id, dialog_id)
    };
    for _ in 0..10 {
        loop_.dispatch(Duration::from_millis(10), &mut Vec::new()).unwrap();
    }

    // 1. Overlapping transient dialog must be stacked ABOVE its parent in X11
    // (_NET_CLIENT_LIST_STACKING is bottom -> top) and must receive pointer clicks.
    cmd_tx.send(Cmd::ReadStacking).unwrap();
    let Reply::Stacking(stacking) = wait_reply(&mut loop_) else {
        panic!("expected Stacking reply");
    };
    let main_pos = stacking.iter().position(|&id| id == main_xid).unwrap();
    let dialog_pos = stacking.iter().position(|&id| id == dialog_xid).unwrap();
    assert!(
        dialog_pos > main_pos,
        "dialog ({dialog_xid:#x}) must sit above parent ({main_xid:#x}) in _NET_CLIENT_LIST_STACKING, got {stacking:?}"
    );

    let click_point: Point<f64, Logical> = {
        let guard = source.as_source_ref();
        let dialog = guard.server().window(&dialog_id).unwrap();
        let loc = dialog.location().unwrap();
        let geom = dialog.geometry().unwrap();
        // Aim squarely inside dialog content (below the SSD titlebar) while overlapping main.
        (
            f64::from(loc.x) + f64::from(geom.size.w) / 2.0,
            f64::from(loc.y) + f64::from(geom.size.h) - 20.0,
        )
            .into()
    };
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion(click_point, InputTime::now());
        assert_eq!(server.pointer_focus(), Some(dialog_id.surface.clone()));
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.flush().unwrap();
    }
    cmd_tx.send(Cmd::WaitButtonPress).unwrap();
    let Reply::ButtonPress { window, x, y } = wait_reply(&mut loop_) else {
        panic!("expected ButtonPress reply");
    };
    assert_eq!(
        window, dialog_xid,
        "click over overlapping dialog must reach dialog ({dialog_xid:#x}), not parent ({main_xid:#x}); got ({x}, {y})"
    );

    // 2. Minimizing the dialog must sink it below the parent in X11 so clicks reach main.
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        assert!(server.set_window_minimized(&dialog_id, true));
        server.flush().unwrap();
    }
    for _ in 0..10 {
        loop_.dispatch(Duration::from_millis(10), &mut Vec::new()).unwrap();
    }
    cmd_tx.send(Cmd::ReadStacking).unwrap();
    let Reply::Stacking(stacking) = wait_reply(&mut loop_) else {
        panic!("expected Stacking reply");
    };
    let main_pos = stacking.iter().position(|&id| id == main_xid).unwrap();
    let dialog_pos = stacking.iter().position(|&id| id == dialog_xid).unwrap();
    assert!(
        main_pos > dialog_pos,
        "minimized dialog must sink below visible parent in X11 stacking, got {stacking:?}"
    );
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion(click_point, InputTime::now());
        assert_eq!(server.pointer_focus(), Some(main_id.surface.clone()));
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.flush().unwrap();
    }
    cmd_tx.send(Cmd::WaitButtonPress).unwrap();
    let Reply::ButtonPress { window, .. } = wait_reply(&mut loop_) else {
        panic!("expected ButtonPress reply");
    };
    assert_eq!(
        window, main_xid,
        "click after minimizing dialog must reach parent ({main_xid:#x})"
    );

    // 3. Switching to another space must stack that space's X11 window above inactive-space windows.
    cmd_tx.send(Cmd::MapOther).unwrap();
    let Reply::OtherMapped(other_xid) = wait_reply(&mut loop_) else {
        panic!("expected OtherMapped reply");
    };
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|w| w.x11_window_id() == Some(other_xid) && w.is_mapped())
    });
    let other_id = {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        let other_id = server
            .windows()
            .find(|w| w.x11_window_id() == Some(other_xid))
            .unwrap()
            .id()
            .clone();
        assert!(server.place_window(&other_id, (20, 20).into()));
        let space2 = server.ensure_interactive_space(2).unwrap();
        assert!(server.move_window_to_space(&other_id, space2));
        assert!(server.set_window_minimized(&dialog_id, false));
        assert!(server.switch_space(space2));
        server.flush().unwrap();
        other_id
    };
    for _ in 0..10 {
        loop_.dispatch(Duration::from_millis(10), &mut Vec::new()).unwrap();
    }
    cmd_tx.send(Cmd::ReadStacking).unwrap();
    let Reply::Stacking(stacking) = wait_reply(&mut loop_) else {
        panic!("expected Stacking reply");
    };
    assert_eq!(
        stacking.last().copied(),
        Some(other_xid),
        "active-space X11 window must sit above inactive-space X11 windows, got {stacking:?}"
    );
    {
        let mut guard = source.as_source_mut();
        let server = guard.server_mut();
        server.pointer_motion(click_point, InputTime::now());
        assert_eq!(server.pointer_focus(), Some(other_id.surface.clone()));
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.flush().unwrap();
    }
    cmd_tx.send(Cmd::WaitButtonPress).unwrap();
    let Reply::ButtonPress { window, .. } = wait_reply(&mut loop_) else {
        panic!("expected ButtonPress reply");
    };
    assert_eq!(
        window, other_xid,
        "click on active space must reach space 2 X11 window ({other_xid:#x})"
    );

    cmd_tx.send(Cmd::Stop).unwrap();
    worker.join().unwrap();
    assert!(source.as_source_mut().server_mut().stop_xwayland().unwrap());
    let exited = next_event(&mut loop_, &source, &mut Vec::new());
    assert!(matches!(exited, XWaylandEvent::Exited { .. }));
}
