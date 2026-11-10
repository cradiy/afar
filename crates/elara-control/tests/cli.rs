use std::{process::Command, sync::mpsc, thread};

use calloop::{EventLoop, ping::make_ping};
use elara_control::{Backend, Endpoint, Hello, Source, json};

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
    let discovered = Command::new(env!("CARGO_BIN_EXE_elara-ctl"))
        .arg("hello")
        .env("XDG_RUNTIME_DIR", runtime.path())
        .env_remove("ELARA_CONTROL_SOCKET")
        .output()
        .unwrap();
    let explicit = Command::new(env!("CARGO_BIN_EXE_elara-ctl"))
        .args(["--socket", path.to_str().unwrap(), "hello"])
        .env("ELARA_CONTROL_SOCKET", runtime.path().join("wrong.sock"))
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .unwrap();
    stop.ping();
    worker.join().unwrap();
    for output in [discovered, explicit] {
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
