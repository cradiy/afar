use std::{
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
};

use super::*;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        // The test owns this process group, including any engine subprocesses.
        let _ = Command::new("/usr/bin/kill")
            .args(["-KILL", "--", &format!("-{}", self.0.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.0.wait();
    }
}

fn wait(
    client: &mut TestClient,
    server: &mut WaylandServer,
    process: &mut Process,
    path: &std::path::Path,
    predicate: impl Fn(&WaylandServer) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !predicate(server) {
        client.sync(server);
        assert!(
            process.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "Mirix acceptance failed: {}",
            fs::read_to_string(path).unwrap()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn compose(
    app_client: &mut TestClient,
    server: &mut WaylandServer,
    process: &mut Process,
    log_path: &std::path::Path,
    log: &Log,
) {
    take(log);
    for (index, code) in [49, 23, 35, 30, 24, 57].into_iter().enumerate() {
        keyboard::key(server, code, KeyState::Pressed, index as u32 * 2 + 1);
        keyboard::key(server, code, KeyState::Released, index as u32 * 2 + 2);
        server.flush().unwrap();
        wait(app_client, server, process, log_path, |_| {
            let wire = log.wire.lock().unwrap();
            if code == 57 {
                wire.iter()
                    .any(|event| matches!(event,Event::Commit(text) if !text.is_empty()))
            } else {
                wire.iter()
                    .filter(|event| matches!(event,Event::Preedit(text,_,_) if !text.is_empty()))
                    .count()
                    > index
            }
        });
    }
    let events = take(log);
    assert!(
        events
            .iter()
            .any(|event| matches!(event,Event::Preedit(text,_,_) if !text.is_empty()))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event,Event::Commit(text) if text.contains("你好"))),
        "events={events:?}"
    );
}

fn switch_through_x11(
    client: &mut TestClient,
    server: &mut WaylandServer,
    process: &mut Process,
    log_path: &std::path::Path,
    directory: &std::path::Path,
    native: (&WindowId, &zwp_text_input_v3::ZwpTextInputV3),
    executable: std::ffi::OsString,
) {
    let (native, text) = native;
    use smithay::reexports::x11rb::{
        connection::Connection as _,
        protocol::{
            Event as XEvent,
            xproto::{ConnectionExt, CreateWindowAux, EventMask, WindowClass},
        },
        rust_connection::{DefaultStream, RustConnection},
    };
    use std::sync::mpsc;
    server
        .start_xwayland(XWaylandOptions {
            executable: executable.into(),
            runtime_directory: directory.into(),
            startup_timeout: Duration::from_secs(5),
            stderr: Stdio::from(File::create(directory.join("xwayland.log")).unwrap()),
        })
        .unwrap();
    wait(client, server, process, log_path, |server| {
        server.xwayland_status() == XWaylandStatus::Ready
    });
    let (display, authority) = match server.take_xwayland_event().unwrap() {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("XWayland failed: {event:?}"),
    };
    let auth = crate::wayland::tests::xwayland::cookie(&authority);
    let (created, receive) = mpsc::channel();
    let (typed, received) = mpsc::channel();
    let (stop, stopped) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let socket = UnixStream::connect(format!(
            "/tmp/.X11-unix/X{}",
            display.trim_start_matches(':')
        ))
        .unwrap();
        let conn = RustConnection::connect_to_stream_with_auth_info(
            DefaultStream::from_unix_stream(socket).unwrap().0,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            auth,
        )
        .unwrap();
        let window = conn.generate_id().unwrap();
        conn.create_window(
            0,
            window,
            conn.setup().roots[0].root,
            0,
            0,
            40,
            30,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(0x224466)
                .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )
        .unwrap();
        conn.map_window(window).unwrap();
        conn.flush().unwrap();
        created.send(window).unwrap();
        loop {
            if let XEvent::KeyRelease(event) = conn.wait_for_event().unwrap() {
                assert_eq!(
                    event.detail, 44,
                    "a physical j must reach X11 while Mirix is suspended"
                );
                typed.send(()).unwrap();
                break;
            }
        }
        stopped.recv().unwrap();
    });
    let xid = std::cell::Cell::new(None);
    wait(client, server, process, log_path, |_| {
        if let Ok(id) = receive.try_recv() {
            xid.set(Some(id));
        }
        xid.get().is_some()
    });
    wait(client, server, process, log_path, |server| {
        server
            .windows()
            .any(|window| window.x11_window_id() == xid.get() && window.is_mapped())
    });
    let id = server
        .windows()
        .find(|window| window.x11_window_id() == xid.get())
        .unwrap()
        .id()
        .clone();
    assert!(server.place_window(&id, (20, 20).into()));
    assert!(server.state.input_method_grabbed());
    assert!(server.set_keyboard_focus(Some(&id)));
    wait(client, server, process, log_path, |server| {
        server.state.x11_keys.is_none()
    });
    assert!(!server.state.input_method_grabbed());
    keyboard::key(server, 36, KeyState::Pressed, 30);
    keyboard::key(server, 36, KeyState::Released, 31);
    server.flush().unwrap();
    wait(client, server, process, log_path, |_| {
        received.try_recv().is_ok()
    });
    assert!(server.set_keyboard_focus(Some(native)));
    enable(text);
    client.sync(server);
    wait(client, server, process, log_path, |server| {
        server.state.input_method_grabbed()
    });
    stop.send(()).unwrap();
    worker.join().unwrap();
    server.stop_xwayland().unwrap();
    wait(client, server, process, log_path, |server| {
        server.xwayland_status() == XWaylandStatus::Stopped
    });
    assert!(matches!(
        server.take_xwayland_event(),
        Some(XWaylandEvent::Exited { .. })
    ));
}

#[test]
#[ignore = "requires ELARA_MIRIX_EXECUTABLE and ELARA_MIRIX_METHODS; run with --test-threads=1"]
fn installed_mirix_composes_chinese_over_an_isolated_authorized_connection() {
    let executable =
        std::env::var_os("ELARA_MIRIX_EXECUTABLE").expect("set ELARA_MIRIX_EXECUTABLE");
    let methods = std::env::var_os("ELARA_MIRIX_METHODS").expect("set ELARA_MIRIX_METHODS");
    let directory = tempfile::Builder::new()
        .prefix("elara-ime-mirix-")
        .tempdir()
        .unwrap();
    let mut server = server();
    let mut app_client = TestClient::connect(&mut server);
    let (native, _image, id, text, log) = app(&mut app_client, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    app_client.sync(&mut server);
    let (_inhibitor, _) =
        super::super::shortcut_inhibit::inhibit(&mut app_client, &mut server, &native.surface);
    let shortcuts = std::rc::Rc::new(std::cell::Cell::new(0));
    let captured = shortcuts.clone();
    server.set_keyboard_filter(move |_, symbol, _, inhibited, _| {
        if !inhibited
            && symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_F6
        {
            captured.set(captured.get() + 1);
            KeyboardAction::Consume
        } else {
            KeyboardAction::Forward
        }
    });
    let (server_socket, socket) = UnixStream::pair().unwrap();
    server.insert_input_method_client(server_socket).unwrap();
    rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::empty()).unwrap();
    let log_path = directory.path().join("mirix.log");
    let output = File::create(&log_path).unwrap();
    let mut command = Command::new(executable);
    command
        .args(["--engine", "pinyin", "--no-panel", "--no-xim", "--socket"])
        .arg(directory.path().join("mirix.sock"))
        .arg("--input-method-dir")
        .arg(methods)
        .env("WAYLAND_SOCKET", socket.as_raw_fd().to_string())
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env("XDG_RUNTIME_DIR", directory.path())
        .env("XDG_DATA_HOME", directory.path().join("data"))
        .env("XDG_CONFIG_HOME", directory.path().join("config"))
        .env("XDG_CACHE_HOME", directory.path().join("cache"))
        .env("XDG_STATE_HOME", directory.path().join("state"))
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output))
        .process_group(0);
    let mut process = Process(command.spawn().unwrap());
    drop(socket);
    wait(
        &mut app_client,
        &mut server,
        &mut process,
        &log_path,
        |_| {
            log.wire
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, Event::Enter(_)))
        },
    );
    enable(&text);
    app_client.sync(&mut server);
    wait(
        &mut app_client,
        &mut server,
        &mut process,
        &log_path,
        |server| server.state.input_method_grabbed(),
    );
    compose(&mut app_client, &mut server, &mut process, &log_path, &log);
    if let Some(xwayland) = std::env::var_os("ELARA_XWAYLAND_EXECUTABLE") {
        switch_through_x11(
            &mut app_client,
            &mut server,
            &mut process,
            &log_path,
            directory.path(),
            (&id, &text),
            xwayland,
        );
        compose(&mut app_client, &mut server, &mut process, &log_path, &log);
    }
    let (_keyboard, keys) = keyboard::bind(&mut app_client, &mut server);
    keyboard::take(&keys);
    keyboard::key(&mut server, 64, KeyState::Pressed, 20);
    keyboard::key(&mut server, 64, KeyState::Released, 21);
    server.flush().unwrap();
    wait(
        &mut app_client,
        &mut server,
        &mut process,
        &log_path,
        |_| {
            keys.lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, keyboard::Event::Key(64, _, _, _)))
                .count()
                == 2
        },
    );
    assert_eq!(
        shortcuts.get(),
        0,
        "an inhibited key must survive both physical dispatch and Mirix replay"
    );
}
