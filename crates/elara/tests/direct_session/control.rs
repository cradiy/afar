use super::*;
use elara_control::{Client, ClientError, Value, json};
use std::path::Path;

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    control: &mut Client,
    socket: &Path,
    buffer: &wl_buffer::WlBuffer,
) {
    let (mut watcher, mut observed) = subscriptions::start();
    let return_focus = control.call("state.get", json!({})).unwrap()["focused_window"].clone();
    let return_surface = state.focus.unwrap();
    let qh = queue.handle();
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = state
        .xdg
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &qh, 0xffff_2000);
    let top = xdg.get_toplevel(&qh, ());
    top.set_title("Control lifetime".into());
    surface.commit();
    queue.roundtrip(state).unwrap();
    surface.attach(Some(buffer), 0, 0);
    surface.commit();
    queue.roundtrip(state).unwrap();
    let mapped = control.call("state.get", json!({})).unwrap();
    let window = mapped["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["title"] == "Control lifetime")
        .unwrap();
    let handle = window["id"].clone();
    let geometry = window["geometry"].clone();
    subscriptions::follow(&mut watcher, &mut observed, &mapped);
    let moved = watcher
        .call_with_events(
            "command.execute",
            json!({"action":"window.move","target":handle,"args":{"dx":12,"dy":8}}),
            |event| {
                subscriptions::apply(&mut observed, event);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        observed["revision"], moved["revision"],
        "response overtook its published mutation"
    );
    assert_eq!(moved["outcome"], "applied");
    let changed = control.call("state.get", json!({})).unwrap();
    assert_eq!(changed["revision"], moved["revision"]);
    subscriptions::follow(&mut watcher, &mut observed, &changed);
    let window = changed["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == handle)
        .unwrap();
    assert_eq!(
        window["geometry"]["x"].as_i64(),
        Some(geometry["x"].as_i64().unwrap() + 12)
    );
    assert_eq!(
        window["geometry"]["y"].as_i64(),
        Some(geometry["y"].as_i64().unwrap() + 8)
    );
    let accepted = control
        .call(
            "command.execute",
            json!({"action":"window.resize","target":handle,"args":{"dx":16,"dy":8}}),
        )
        .unwrap();
    assert_eq!(accepted["outcome"], "accepted");
    let pending = control.call("state.get", json!({})).unwrap();
    let window = pending["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == handle)
        .unwrap();
    assert_eq!(window["geometry"]["width"], 64);
    assert_eq!(window["pending"]["size"], json!({"width":80,"height":72}));
    queue.roundtrip(state).unwrap();
    surface.commit();
    queue.roundtrip(state).unwrap();
    let committed = control.call("state.get", json!({})).unwrap();
    let window = committed["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == handle)
        .unwrap();
    assert!(window["pending"].is_null());
    assert_eq!(
        window["geometry"]["width"], 64,
        "client-chosen size must remain authoritative"
    );
    if let Some(binary) = std::env::var_os("ELARA_NATIVE_CONTROL_BINARY") {
        let output = Command::new(binary)
            .args([
                "--socket",
                socket.to_str().unwrap(),
                "command",
                "--target",
                handle.as_str().unwrap(),
                "window.move",
                "--dx",
                "-12",
                "--dy",
                "-8",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: Value = std::str::from_utf8(&output.stdout)
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(reply["outcome"], "applied");
    }
    for minimized in [true, false] {
        let reply=control.call("command.execute",json!({"action":"window.set_minimized","target":handle,"args":{"minimized":minimized}})).unwrap();
        assert_eq!(reply["outcome"], "applied");
        let snapshot = control.call("state.get", json!({})).unwrap();
        let window = snapshot["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == handle)
            .unwrap();
        assert_eq!(window["minimized"], minimized);
    }
    control
        .call(
            "command.execute",
            json!({"action":"focus.cycle","target":handle,"args":{"previous":false}}),
        )
        .unwrap();
    control
        .call(
            "command.execute",
            json!({"action":"window.focus","target":handle,"args":{}}),
        )
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            control
                .call(
                    "command.execute",
                    json!({"action":"window.close","target":handle,"args":{}})
                )
                .unwrap()["outcome"],
            "accepted"
        );
    }
    assert!(
        control.call("state.get", json!({})).unwrap()["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|window| window["id"] == handle)
    );
    assert!(
        matches!(control.call("command.execute",json!({"action":"window.move","target":handle,"args":{"dx":2147483648_u64,"dy":0}})), Err(ClientError::Server(error)) if error.code=="invalid_params")
    );
    surface.attach(None, 0, 0);
    surface.commit();
    queue.roundtrip(state).unwrap();
    surface.commit();
    queue.roundtrip(state).unwrap();
    top.set_title("Control remap".into());
    surface.attach(Some(buffer), 0, 0);
    surface.commit();
    queue.roundtrip(state).unwrap();
    assert!(
        matches!(control.call("command.execute",json!({"action":"window.close","target":handle,"args":{}})), Err(ClientError::Server(error)) if error.code=="stale_target")
    );
    let remapped = control.call("state.get", json!({})).unwrap();
    subscriptions::follow(&mut watcher, &mut observed, &remapped);
    let window = remapped["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["title"] == "Control remap")
        .unwrap();
    assert_ne!(window["id"], handle);
    top.destroy();
    xdg.destroy();
    surface.destroy();
    queue.roundtrip(state).unwrap();
    control
        .call(
            "command.execute",
            json!({"action":"window.focus","target":return_focus,"args":{}}),
        )
        .unwrap();
    until(connection, queue, state, |state| {
        state.focus == Some(return_surface)
    });
    let final_state = control.call("state.get", json!({})).unwrap();
    subscriptions::follow(&mut watcher, &mut observed, &final_state);
    assert!(
        matches!(watcher.call_with_events("events.subscribe",json!({}), |_|Ok(())),Err(ClientError::Server(error)) if error.code=="invalid_params")
    );
    subscriptions::watch_cli(control, socket);
    println!(
        "native session: subscription replay matches state.get across mapping, mode intent, focus, minimization, unmap/remap and destruction; same-connection events precede command responses"
    );
    println!(
        "native session: command.execute and CLI share movement, asynchronous resize, focus, minimization and close; remapped handles are stale and operation errors preserve the connection"
    );
}

pub(super) fn locked() {
    let socket = elara_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let mut client = Client::connect(&socket).unwrap();
    let snapshot = client.call("state.get", json!({})).unwrap();
    assert_eq!(snapshot["locked"], true);
    assert!(snapshot["focused_window"].is_null());
    let target = snapshot["windows"][0]["id"].clone();
    assert!(target.is_string());
    for params in [
        json!({"action":"window.close","target":target,"args":{}}),
        json!({"action":"window.move","target":target,"args":{"dx":1,"dy":0}}),
        json!({"action":"focus.cycle","args":{"previous":false}}),
    ] {
        assert!(
            matches!(client.call("command.execute", params), Err(ClientError::Server(error)) if error.code == "locked")
        );
    }
    let prepared = client.call("config.reload", json!({})).unwrap();
    assert_eq!(prepared["outcome"], "deferred");
    assert_eq!(
        prepared["configuration_revision"],
        snapshot["configuration"]["revision"]
    );
    let deferred = client.call("state.get", json!({})).unwrap();
    assert_eq!(deferred["locked"], true);
    assert_eq!(deferred["configuration"]["pending"]["phase"], "deferred");
    assert_eq!(
        deferred["configuration"]["pending"]["candidate"],
        prepared["candidate"]
    );
    println!(
        "native session: config.reload prepares while locked and reports deferred without activating settings or unlocking the session"
    );
    assert_eq!(client.call("state.get", json!({})).unwrap()["locked"], true);
    println!(
        "native session: locked IPC rejects window mutations and navigation while retaining read-only state access"
    );
}
