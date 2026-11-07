use super::*;
use smithay::reexports::{
    calloop::{Dispatcher, EventLoop, PostAction},
    x11rb::{
        connection::Connection,
        errors::ConnectError,
        protocol::xproto::{ConnectionExt, WindowClass},
        rust_connection::{DefaultStream, RustConnection},
    },
};
use std::{
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    process::Stdio,
    sync::mpsc,
};

fn options(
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
fn next_event(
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
fn attach(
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

fn cookie(path: &std::path::Path) -> Vec<u8> {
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
    initialize_wm: bool,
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
                if initialize_wm {
                    // Rootless XWayland enables its ordinary listener only once
                    // the owner claims WM_S0. This unmapped support window does
                    // not manage or map application windows.
                    let screen = &connection.setup().roots[0];
                    let window = connection.generate_id().unwrap();
                    connection
                        .create_window(
                            screen.root_depth,
                            window,
                            screen.root,
                            0,
                            0,
                            1,
                            1,
                            0,
                            WindowClass::INPUT_OUTPUT,
                            0,
                            &Default::default(),
                        )
                        .unwrap()
                        .check()
                        .unwrap();
                    let atom = connection
                        .intern_atom(false, b"WM_S0")
                        .unwrap()
                        .reply()
                        .unwrap()
                        .atom;
                    connection
                        .set_selection_owner(window, atom, 0u32)
                        .unwrap()
                        .check()
                        .unwrap();
                }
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
#[ignore = "requires ELARA_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_xwayland_authentication_exit_and_shutdown_preserve_native_clients() {
    let executable = PathBuf::from(std::env::var_os("ELARA_XWAYLAND_EXECUTABLE").unwrap());
    let directory = tempfile::tempdir().unwrap();
    let log_path = directory.path().join("server.log");
    let mut server = WaylandServer::new().unwrap();
    server.configure_output(OutputConfiguration {
        size: (160, 90).into(),
        scale: 1.,
        location: (0, 0).into(),
    });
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
        let (display, authority, wm) = match next_event(&mut loop_, &source, &mut notifications) {
            XWaylandEvent::Ready {
                display,
                xauthority,
                xwm_connection,
            } => (display, xauthority, xwm_connection),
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
        let (accepted, wm) = query(&mut loop_, &mut notifications, wm, Vec::new(), true);
        assert!(accepted, "the dedicated XWM connection is privileged");
        // Keep the privileged connection alive while testing ordinary clients.
        assert!(
            !query(
                &mut loop_,
                &mut notifications,
                UnixStream::connect(&socket_path).unwrap(),
                Vec::new(),
                false
            )
            .0
        );
        assert!(
            !query(
                &mut loop_,
                &mut notifications,
                UnixStream::connect(&socket_path).unwrap(),
                vec![0; 16],
                false
            )
            .0
        );
        assert!(
            query(
                &mut loop_,
                &mut notifications,
                UnixStream::connect(&socket_path).unwrap(),
                cookie(&authority),
                false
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
                reason: XWaylandExit::Unexpected | XWaylandExit::ConnectionClosed,
                ..
            } if !matches!(termination, Termination::Stop) => (),
            event => panic!("incorrect exit: {event:?}"),
        }
        drop(wm);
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
    let (authority, wm) = match next_event(&mut loop_, &source, &mut notifications) {
        XWaylandEvent::Ready {
            xauthority,
            xwm_connection,
            ..
        } => (xauthority, xwm_connection),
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
    drop(wm);
}

#[test]
#[ignore = "requires ELARA_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn dropping_a_running_server_reaps_before_retiring_process_resources() {
    let executable = PathBuf::from(std::env::var_os("ELARA_XWAYLAND_EXECUTABLE").unwrap());
    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.configure_output(OutputConfiguration {
        size: (160, 90).into(),
        scale: 1.,
        location: (0, 0).into(),
    });
    server
        .start_xwayland(options(
            &executable,
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, authority, wm) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
            xwm_connection,
        } => (display, xauthority, xwm_connection),
        event => panic!("not ready: {event:?}"),
    };
    let number = display.strip_prefix(':').unwrap();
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
    // The caller still holds the privileged socket: server teardown itself
    // must terminate the child rather than relying on its XWM peer disappearing.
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
    drop(wm);
}
