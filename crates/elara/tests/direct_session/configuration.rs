use super::*;

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    window: (
        &wl_surface::WlSurface,
        &xdg_toplevel::XdgToplevel,
        &wl_buffer::WlBuffer,
    ),
    configuration: &std::path::Path,
    log: &std::path::Path,
) {
    let (mut watcher, mut observed) = subscriptions::start();
    let socket = elara_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let mut control = elara_control::Client::connect(&socket).unwrap();
    let mut finished = Vec::new();
    let configuration_before =
        control.call("state.get", elara_control::json!({})).unwrap()["configuration"].clone();
    assert_eq!(
        control
            .call("config.check", elara_control::json!({}))
            .unwrap(),
        elara_control::json!({"valid":true})
    );
    assert_eq!(
        control.call("state.get", elara_control::json!({})).unwrap()["configuration"],
        configuration_before
    );
    for method in ["config.check", "config.reload"] {
        assert!(
            matches!(control.call(method, elara_control::json!({"path":"unapproved.kdl"})), Err(elara_control::ClientError::Server(error)) if error.code == "invalid_params")
        );
    }
    assert_eq!(
        control.call("state.get", elara_control::json!({})).unwrap()["configuration"],
        configuration_before
    );
    let unchanged = request_reload(&mut watcher, &mut observed, &mut finished).unwrap();
    assert_eq!(unchanged["outcome"], "unchanged");
    assert_eq!(
        unchanged["configuration_revision"],
        configuration_before["revision"]
    );
    if let Some(binary) = std::env::var_os("ELARA_NATIVE_CONTROL_BINARY") {
        let checked = Command::new(binary)
            .args(["--socket", socket.to_str().unwrap(), "config", "check"])
            .output()
            .unwrap();
        assert!(
            checked.status.success(),
            "{}",
            String::from_utf8_lossy(&checked.stderr)
        );
        assert_eq!(
            String::from_utf8(checked.stdout)
                .unwrap()
                .parse::<elara_control::Value>()
                .unwrap(),
            elara_control::json!({"valid":true})
        );
        let reloaded = Command::new(std::env::var_os("ELARA_NATIVE_CONTROL_BINARY").unwrap())
            .args(["--socket", socket.to_str().unwrap(), "config", "reload"])
            .output()
            .unwrap();
        assert!(
            reloaded.status.success(),
            "{}",
            String::from_utf8_lossy(&reloaded.stderr)
        );
        let result: elara_control::Value =
            String::from_utf8(reloaded.stdout).unwrap().parse().unwrap();
        assert_eq!(result["outcome"], "unchanged");
        assert_eq!(
            result["configuration_revision"],
            configuration_before["revision"]
        );
    }
    let (surface, top, original) = window;
    let top_id = top.id().protocol_id();
    let target = surface.id().protocol_id();
    let old = std::fs::read_to_string(configuration).unwrap();
    let updates = || {
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .filter(|line| line.ends_with("] Configuration reloaded"))
            .count()
    };
    let before = updates();
    let updated = old.replacen(
        "bindings {",
        "bindings {\n    bind \"Super+Z\" { window.toggle_maximized; }",
        1,
    );
    let temporary = configuration.with_extension("new");
    std::fs::write(&temporary, updated).unwrap();
    std::fs::rename(&temporary, configuration).unwrap();
    until(connection, queue, state, |_| updates() > before);
    let keys = state.keys.len();
    let releases = state.key_releases.len();
    marker("CONFIG_MAXIMIZE");
    until(connection, queue, state, |s| {
        let (w, h, resizing) = s.window_configurations[&top_id];
        w > 64 && h > 64 && !resizing
    });
    queue.roundtrip(state).unwrap();
    let (width, height, _) = state.window_configurations[&top_id];
    let mut file = File::from(memfd_create("native-config-reload", MemfdFlags::CLOEXEC).unwrap());
    let bytes: Vec<_> = std::iter::repeat_n(0xff0000ffu32.to_ne_bytes(), (width * height) as usize)
        .flatten()
        .collect();
    file.write_all(&bytes).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    maximized_move::present(connection, queue, state, qh, surface, &buffer, 0xfff7_0000);
    marker("CONFIG_RESTORE");
    until(connection, queue, state, |s| {
        s.window_configurations[&top_id] == (64, 64, false)
    });
    queue.roundtrip(state).unwrap();
    maximized_move::present(connection, queue, state, qh, surface, original, 0xfff7_0001);
    assert_eq!(state.focus, Some(target));
    for events in [&state.keys[keys..], &state.key_releases[releases..]] {
        assert!(
            !events.contains(&(target, 44)),
            "the configured Super+Z leaked into application input"
        );
    }
    let stable = control.call("state.get", elara_control::json!({})).unwrap();
    finished.extend(subscriptions::follow(&mut watcher, &mut observed, &stable));
    let rejected_before = std::fs::read_to_string(log)
        .unwrap()
        .matches("Configuration reload rejected:")
        .count();
    std::fs::write(configuration, "pointer { edge-threshold -1; }").unwrap();
    until(connection, queue, state, |_| {
        std::fs::read_to_string(log)
            .unwrap()
            .matches("Configuration reload rejected:")
            .count()
            > rejected_before
    });
    assert!(
        matches!(control.call("config.check", elara_control::json!({})), Err(elara_control::ClientError::Server(error)) if error.code == "invalid_config" && error.data.as_ref().unwrap()["path"] == configuration.to_string_lossy().as_ref())
    );
    assert!(
        matches!(request_reload(&mut watcher, &mut observed, &mut finished), Err(elara_control::ClientError::Server(error)) if error.code == "invalid_config")
    );
    let rejected = control.call("state.get", elara_control::json!({})).unwrap();
    assert_eq!(
        rejected["configuration"]["revision"],
        stable["configuration"]["revision"]
    );
    finished.extend(subscriptions::follow(
        &mut watcher,
        &mut observed,
        &rejected,
    ));
    assert!(
        finished
            .iter()
            .any(|event| event["outcome"] == "rejected"
                && event["error"]["code"] == "invalid_config")
    );
    let before = updates();
    std::fs::write(configuration, &old).unwrap();
    until(connection, queue, state, |_| updates() > before);
    let restored = control.call("state.get", elara_control::json!({})).unwrap();
    finished.extend(subscriptions::follow(
        &mut watcher,
        &mut observed,
        &restored,
    ));
    let last = finished
        .iter()
        .map(|event| event["candidate"].as_str().unwrap().parse::<u64>().unwrap())
        .max()
        .unwrap();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(state.compositor_pid.unwrap() as i32).unwrap(),
        rustix::process::Signal::HUP,
    )
    .unwrap();
    queue.roundtrip(state).unwrap();
    loop {
        let events = subscriptions::apply(&mut observed, watcher.next_event().unwrap());
        let done = events
            .iter()
            .any(|event| event["candidate"].as_str().unwrap().parse::<u64>().unwrap() > last);
        finished.extend(events);
        if done {
            break;
        }
    }
    let snapshot = control.call("state.get", elara_control::json!({})).unwrap();
    finished.extend(subscriptions::follow(
        &mut watcher,
        &mut observed,
        &snapshot,
    ));
    {
        use std::io::{Seek, SeekFrom};
        let mut writer = File::options()
            .write(true)
            .truncate(true)
            .open(configuration)
            .unwrap();
        writer
            .write_all(format!("{old}\nkeyboard {{ operation {{ fine-step 7; }} }}\n").as_bytes())
            .unwrap();
        let applied = request_reload(&mut watcher, &mut observed, &mut finished).unwrap();
        assert_eq!(applied["outcome"], "applied");
        assert_eq!(
            observed["configuration"]["revision"],
            applied["configuration_revision"]
        );
        assert!(observed["configuration"]["pending"].is_null());
        writer.set_len(0).unwrap();
        writer.seek(SeekFrom::Start(0)).unwrap();
        writer.write_all(old.as_bytes()).unwrap();
        let restored = request_reload(&mut watcher, &mut observed, &mut finished).unwrap();
        assert_eq!(restored["outcome"], "applied");
        assert_eq!(
            observed["configuration"]["revision"],
            restored["configuration_revision"]
        );
    }
    let snapshot = control.call("state.get", elara_control::json!({})).unwrap();
    finished.extend(subscriptions::follow(
        &mut watcher,
        &mut observed,
        &snapshot,
    ));
    let mut candidates = std::collections::HashSet::new();
    assert!(
        finished
            .iter()
            .all(|event| candidates.insert(event["candidate"].as_str().unwrap().to_owned())),
        "configuration candidate completed twice"
    );
    assert!(finished.iter().any(|event| event["outcome"] == "applied"));
    assert!(finished.iter().any(|event| event["outcome"] == "unchanged"));
    println!(
        "native session: configuration subscriptions retain applied, rejected and unchanged completions and reproduce the active configuration state"
    );
    println!(
        "native session: config.check and CLI validate the selected file asynchronously without changing active or pending configuration; invalid KDL reports invalid_config"
    );
    println!(
        "native session: config.reload and CLI report applied or unchanged results after ordered publication; invalid parameters and KDL preserve active configuration"
    );
    buffer.destroy();
    pool.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: atomically replaced KDL installs a Super binding, committed maximize/restore content presents without leaking keys, and SIGHUP preserves the session"
    );
}

fn request_reload(
    client: &mut elara_control::Client,
    observed: &mut elara_control::Value,
    finished: &mut Vec<elara_control::Value>,
) -> Result<elara_control::Value, elara_control::ClientError> {
    client.call_with_events("config.reload", elara_control::json!({}), |event| {
        finished.extend(subscriptions::apply(observed, event));
        Ok(())
    })
}
