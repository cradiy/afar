use std::{process::Command, sync::mpsc, thread};

use afar_control::{Backend, Endpoint, Hello, Source, json};
use calloop::{EventLoop, ping::make_ping};

#[test]
fn cli_discovers_a_running_session_and_explicit_selection_overrides_the_environment() {
    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let session = endpoint.session().to_owned();
    let identity = session.clone();
    let (ready, receive) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                incoming.responder.respond(Ok(json!(Hello {
                    protocol: 1,
                    session: identity.clone(),
                    backend: Backend::Direct,
                    actions: Vec::new()
                })))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();
    let discovered = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .arg("hello")
        .env("XDG_RUNTIME_DIR", runtime.path())
        .env_remove("AFAR_CONTROL_SOCKET")
        .output()
        .unwrap();
    let explicit = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args(["--socket", path.to_str().unwrap(), "hello"])
        .env("AFAR_CONTROL_SOCKET", runtime.path().join("wrong.sock"))
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .unwrap();
    let empty_ambient = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .arg("hello")
        .env("XDG_RUNTIME_DIR", runtime.path())
        .env("AFAR_CONTROL_SOCKET", "")
        .output()
        .unwrap();
    stop.ping();
    worker.join().unwrap();
    for output in [discovered, explicit, empty_ambient] {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let hello: Hello = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(hello.session, session);
        assert_eq!(hello.backend, Backend::Direct);
    }
    assert!(!path.exists() && !path.parent().unwrap().exists());
}

#[test]
fn cli_executes_session_quit_without_extra_arguments() {
    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                assert_eq!(incoming.request.method, "command.execute");
                assert_eq!(
                    incoming.request.params.get("action").and_then(|v| v.as_str()),
                    Some("session.quit")
                );
                assert!(incoming.request.params.get("target").is_none());
                incoming
                    .responder
                    .respond(Ok(json!({"outcome": "accepted", "revision": "1"})))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args(["--socket", path.to_str().unwrap(), "command", "session.quit"])
        .output()
        .unwrap();
    stop.ping();
    worker.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["outcome"], "accepted");
}

#[test]
fn cli_executes_screenshot_commands_without_targets_or_extra_arguments() {
    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                assert_eq!(incoming.request.method, "command.execute");
                assert!(incoming.request.params.get("target").is_none());
                let action = incoming
                    .request
                    .params
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap()
                    .to_owned();
                recorded.lock().unwrap().push(action);
                incoming
                    .responder
                    .respond(Ok(json!({"outcome": "applied", "revision": "1"})))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();
    for action in ["screenshot", "screenshot.screen"] {
        let output = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
            .args(["--socket", path.to_str().unwrap(), "command", action])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["outcome"], "applied");
    }
    stop.ping();
    worker.join().unwrap();
    assert_eq!(*seen.lock().unwrap(), ["screenshot", "screenshot.screen"]);
}

#[test]
fn cli_executes_window_screenshot_with_optional_target_and_output_path() {
    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                assert_eq!(incoming.request.method, "window.screenshot");
                recorded
                    .lock()
                    .unwrap()
                    .push(serde_json::Value::Object(incoming.request.params));
                incoming.responder.respond(Ok(json!({
                    "window": "w3",
                    "path": "/tmp/w3.png",
                    "width": 320,
                    "height": 200,
                    "bytes": 128
                })))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args([
            "--socket",
            path.to_str().unwrap(),
            "window",
            "screenshot",
            "--target",
            "w3",
            "--output",
            "/tmp/w3.png",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["window"], "w3");
    assert_eq!(reply["path"], "/tmp/w3.png");
    stop.ping();
    worker.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [json!({"target": "w3", "path": "/tmp/w3.png"})]
    );
}

#[test]
fn cli_executes_agent_clipboard_get_and_set_with_text_and_stdin() {
    use std::io::Write as _;
    use std::process::Stdio;

    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                recorded.lock().unwrap().push((
                    incoming.request.method,
                    serde_json::Value::Object(incoming.request.params),
                ));
                incoming.responder.respond(Ok(json!({ "ok": true })))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();

    let set_text = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args([
            "--socket",
            path.to_str().unwrap(),
            "agent",
            "clipboard",
            "set",
            "--space",
            "s2",
            "--text",
            "hello",
        ])
        .output()
        .unwrap();
    assert!(set_text.status.success());

    let mut set_stdin_child = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args([
            "--socket",
            path.to_str().unwrap(),
            "agent",
            "clipboard",
            "set",
            "--space",
            "s2",
            "--stdin",
            "--mime",
            "text/plain",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    set_stdin_child
        .stdin
        .take()
        .unwrap()
        .write_all("多行\n文本".as_bytes())
        .unwrap();
    let set_stdin = set_stdin_child.wait_with_output().unwrap();
    assert!(set_stdin.status.success());

    let get_out = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args([
            "--socket",
            path.to_str().unwrap(),
            "agent",
            "clipboard",
            "get",
            "--space",
            "s2",
            "--mime",
            "text/plain",
        ])
        .output()
        .unwrap();
    assert!(get_out.status.success());

    stop.ping();
    worker.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (
                "agent.clipboard.set".into(),
                json!({ "space": "s2", "text": "hello" })
            ),
            (
                "agent.clipboard.set".into(),
                json!({ "space": "s2", "text": "多行\n文本", "mime": "text/plain" })
            ),
            (
                "agent.clipboard.get".into(),
                json!({ "space": "s2", "mime": "text/plain" })
            ),
        ]
    );
}

#[test]
fn cli_executes_agent_resize_and_window_commands() {
    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                recorded.lock().unwrap().push((
                    incoming.request.method,
                    serde_json::Value::Object(incoming.request.params),
                ));
                incoming.responder.respond(Ok(json!({ "ok": true })))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();

    for args in [
        vec![
            "agent", "resize", "--space", "s2", "--width", "1920", "--height", "1080", "--scale",
            "1.5",
        ],
        vec!["agent", "window", "close", "--space", "s2", "--window", "w3"],
        vec![
            "agent", "window", "move", "--space", "s2", "--window", "w3", "--x", "-10", "--y",
            "20",
        ],
        vec![
            "agent", "window", "resize", "--space", "s2", "--window", "w3", "--width", "800",
            "--height", "600",
        ],
        vec![
            "agent", "window", "mode", "--space", "s2", "--window", "w3", "--mode", "maximized",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
            .arg("--socket")
            .arg(&path)
            .args(&args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    stop.ping();
    worker.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (
                "agent.resize".into(),
                json!({ "space": "s2", "width": 1920, "height": 1080, "scale": 1.5 })
            ),
            (
                "agent.window".into(),
                json!({ "space": "s2", "window": "w3", "action": "close" })
            ),
            (
                "agent.window".into(),
                json!({ "space": "s2", "window": "w3", "action": "move", "x": -10, "y": 20 })
            ),
            (
                "agent.window".into(),
                json!({
                    "space": "s2",
                    "window": "w3",
                    "action": "resize",
                    "width": 800,
                    "height": 600
                })
            ),
            (
                "agent.window".into(),
                json!({ "space": "s2", "window": "w3", "action": "set_mode", "mode": "maximized" })
            ),
        ]
    );
}

#[test]
fn cli_executes_agent_click_count_drag_and_cropped_screenshot_commands() {
    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                recorded.lock().unwrap().push((
                    incoming.request.method,
                    serde_json::Value::Object(incoming.request.params),
                ));
                incoming.responder.respond(Ok(json!({ "ok": true })))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();

    for args in [
        vec![
            "agent", "click", "--space", "s2", "--x", "12", "--y", "34", "--count", "2",
        ],
        vec![
            "agent", "drag", "--space", "s2", "--from-x", "10", "--from-y", "20", "--to-x",
            "110", "--to-y", "220", "--button", "right", "--steps", "12",
        ],
        vec![
            "agent", "screenshot", "--space", "s2", "--output", "/tmp/w.png", "--window", "w3",
        ],
        vec![
            "agent", "screenshot", "--space", "s2", "--output", "/tmp/r.png", "--region",
            "5,10,80,60",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
            .arg("--socket")
            .arg(&path)
            .args(&args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    stop.ping();
    worker.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": { "type": "pointer_click", "x": 12.0, "y": 34.0, "button": "left", "count": 2 }
                })
            ),
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": {
                        "type": "pointer_drag",
                        "from_x": 10.0,
                        "from_y": 20.0,
                        "to_x": 110.0,
                        "to_y": 220.0,
                        "button": "right",
                        "steps": 12
                    }
                })
            ),
            (
                "agent.screenshot".into(),
                json!({
                    "space": "s2",
                    "path": "/tmp/w.png",
                    "advance_frame": false,
                    "window": "w3"
                })
            ),
            (
                "agent.screenshot".into(),
                json!({
                    "space": "s2",
                    "path": "/tmp/r.png",
                    "advance_frame": false,
                    "region": { "x": 5, "y": 10, "width": 80, "height": 60 }
                })
            ),
        ]
    );
}

#[test]
fn cli_executes_agent_relative_window_batch_and_wait_commands() {
    use std::io::Write as _;
    use std::process::Stdio;

    let runtime = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(runtime.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let (ready, receive) = mpsc::channel();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let worker = thread::spawn(move || {
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let signal = loop_.get_signal();
        let (stop, source) = make_ping().unwrap();
        loop_
            .handle()
            .insert_source(source, move |_, _, _| signal.stop())
            .unwrap();
        loop_
            .handle()
            .insert_source(Source::new(endpoint).unwrap(), move |incoming, _, _| {
                recorded.lock().unwrap().push((
                    incoming.request.method,
                    serde_json::Value::Object(incoming.request.params),
                ));
                incoming.responder.respond(Ok(json!({ "ok": true })))
            })
            .unwrap();
        ready.send(stop).unwrap();
        loop_.run(None, &mut (), |_| {}).unwrap();
    });
    let stop = receive.recv().unwrap();

    for args in [
        vec![
            "agent", "click", "--space", "s2", "--window", "w1", "--x", "15", "--y", "25",
        ],
        vec![
            "agent", "motion", "--space", "s2", "--window", "w1", "--x", "20", "--y", "30",
        ],
        vec![
            "agent", "drag", "--space", "s2", "--window", "w1", "--from-x", "5", "--from-y", "6",
            "--to-x", "15", "--to-y", "16",
        ],
        vec![
            "agent", "scroll", "--space", "s2", "--window", "w1", "--x", "10", "--y", "12",
            "--dy", "-10",
        ],
        vec![
            "agent",
            "batch",
            "--space",
            "s2",
            "--events-json",
            "[{\"type\":\"text\",\"text\":\"hi\"}]",
        ],
        vec![
            "agent",
            "wait",
            "--space",
            "s2",
            "--condition",
            "window_title",
            "--window",
            "w1",
            "--app-id",
            "*term*",
            "--title",
            "*Ready*",
            "--timeout-ms",
            "1500",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
            .arg("--socket")
            .arg(&path)
            .args(&args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_afar-ctl"))
        .args([
            "--socket",
            path.to_str().unwrap(),
            "agent",
            "batch",
            "--space",
            "s2",
            "--stdin",
            "--continue-on-error",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"[{\"type\":\"key_combo\",\"keys\":[\"ctrl\",\"l\"]}]")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    stop.ping();
    worker.join().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": { "type": "pointer_click", "window": "w1", "x": 15.0, "y": 25.0, "button": "left" }
                })
            ),
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": { "type": "pointer_motion", "window": "w1", "x": 20.0, "y": 30.0 }
                })
            ),
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": {
                        "type": "pointer_drag",
                        "window": "w1",
                        "from_x": 5.0,
                        "from_y": 6.0,
                        "to_x": 15.0,
                        "to_y": 16.0,
                        "button": "left",
                        "steps": 8
                    }
                })
            ),
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": { "type": "pointer_scroll", "window": "w1", "x": 10.0, "y": 12.0, "dx": 0.0, "dy": -10.0, "source": "wheel" }
                })
            ),
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": {
                        "type": "batch",
                        "events": [{ "type": "text", "text": "hi" }],
                        "stop_on_error": true
                    }
                })
            ),
            (
                "agent.wait".into(),
                json!({
                    "space": "s2",
                    "condition": "window_title",
                    "window": "w1",
                    "app_id": "*term*",
                    "title": "*Ready*",
                    "timeout_ms": 1500
                })
            ),
            (
                "agent.input".into(),
                json!({
                    "space": "s2",
                    "event": {
                        "type": "batch",
                        "events": [{ "type": "key_combo", "keys": ["ctrl", "l"] }],
                        "stop_on_error": false
                    }
                })
            ),
        ]
    );
}
