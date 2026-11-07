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
    let (_native, _image, id, text, log) = app(&mut app_client, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    app_client.sync(&mut server);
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
    for (index, code) in [49, 23, 35, 30, 24, 57].into_iter().enumerate() {
        keyboard::key(&mut server, code, KeyState::Pressed, index as u32 * 2 + 1);
        keyboard::key(&mut server, code, KeyState::Released, index as u32 * 2 + 2);
        server.flush().unwrap();
        wait(
            &mut app_client,
            &mut server,
            &mut process,
            &log_path,
            |_| {
                let wire = log.wire.lock().unwrap();
                if code == 57 {
                    wire.iter()
                        .any(|event| matches!(event,Event::Commit(text) if !text.is_empty()))
                } else {
                    wire.iter()
                        .filter(
                            |event| matches!(event,Event::Preedit(text,_,_) if !text.is_empty()),
                        )
                        .count()
                        > index
                }
            },
        );
    }
    let events = take(&log);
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
    let (_keyboard, keys) = keyboard::bind(&mut app_client, &mut server);
    keyboard::take(&keys);
    keyboard::key(&mut server, 63, KeyState::Pressed, 20);
    keyboard::key(&mut server, 63, KeyState::Released, 21);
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
                .filter(|event| matches!(event, keyboard::Event::Key(63, _, _, _)))
                .count()
                == 2
        },
    );
}
