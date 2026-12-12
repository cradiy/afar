use super::*;
use crate::{Backend, Client, Hello, select_endpoint};
use calloop::{
    EventLoop,
    ping::{Ping, make_ping},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    net::Shutdown,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct Harness {
    path: PathBuf,
    session: String,
    stop: Ping,
    worker: Option<thread::JoinHandle<()>>,
    turns: Arc<AtomicUsize>,
}

impl Harness {
    fn start(runtime: &Path, explicit: Option<&Path>) -> Self {
        let endpoint = Endpoint::bind(Some(runtime), explicit).unwrap();
        let path = endpoint.path().to_owned();
        let session = endpoint.session().to_owned();
        let identity = session.clone();
        let turns = Arc::new(AtomicUsize::new(0));
        let iterations = turns.clone();
        let (ready, received) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut loop_ = EventLoop::<()>::try_new().unwrap();
            let signal = loop_.get_signal();
            let (stop, source) = make_ping().unwrap();
            loop_
                .handle()
                .insert_source(source, move |_, _, _| signal.stop())
                .unwrap();
            let source = Source::new(endpoint).unwrap();
            let publisher = source.publisher();
            let mut revision = 1_u64;
            loop_
                .handle()
                .insert_source(
                    source,
                    move |incoming, _, _| {
                        let crate::Incoming { request, mut responder } = incoming;
                        let reply = (|| match request.method.as_str() {
                        "hello" if request.params.is_empty() => Ok(json!(Hello {
                            protocol: 1,
                            session: identity.clone(),
                            backend: Backend::Nested,
                            actions: Vec::new()
                        })),
                        "hello" => Err(Failure::new("invalid_params", "hello takes empty params")),
                        "events.subscribe" | "oversized-subscribe" => {
                            responder.subscribe()?;
                            Ok(if request.method == "oversized-subscribe" { json!({"revision":revision.to_string(),"large":"x".repeat(RESPONSE_LIMIT)}) }
                                else { json!({"revision":revision.to_string(),"windows":[]}) })
                        }
                        "publish" | "large-event" | "oversized-event" => {
                            revision += 1;
                            let title = "x".repeat(match request.method.as_str() { "large-event"=>900_000,"oversized-event"=>RESPONSE_LIMIT,_=>0 });
                            publisher.publish(&json!({"v":1,"event":"desktop.changed","data":{"revision":revision.to_string(),"changes":[{"type":"window.upsert","window":{"title":title}}]}})).unwrap();
                            Ok(json!({"revision":revision.to_string()}))
                        }
                        "large" => Ok(json!("x".repeat(900_000))),
                        "oversized" => Ok(json!("x".repeat(RESPONSE_LIMIT))),
                        _ => Err(Failure::new("unknown_method", "Unknown control method")),
                        })();
                        responder.respond(reply)
                    },
                )
                .unwrap();
            ready.send(stop).unwrap();
            loop_
                .run(None, &mut (), |_| {
                    iterations.fetch_add(1, Ordering::Relaxed);
                })
                .unwrap();
        });
        Self {
            path,
            session,
            stop: received.recv().unwrap(),
            worker: Some(worker),
            turns,
        }
    }
    fn raw(&self) -> BufReader<UnixStream> {
        let stream = UnixStream::connect(&self.path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        BufReader::new(stream)
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.stop.ping();
        self.worker.take().unwrap().join().unwrap();
    }
}

fn read(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn live_discovery_and_endpoint_lifetimes_do_not_overwrite_user_paths() {
    let root = tempfile::tempdir().unwrap();
    let first = Harness::start(root.path(), None);
    let path = first.path.clone();
    let found = select_endpoint(None, None, Some(root.path().into())).unwrap();
    let hello = Client::connect(&found).unwrap().hello().unwrap();
    assert_eq!(hello.session, first.session);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(path.parent().unwrap()).unwrap().mode() & 0o777,
        0o700
    );

    let stale = root.path().join(format!("afar-{}", "f".repeat(32)));
    fs::create_dir(&stale).unwrap();
    let stale_socket = std::os::unix::net::UnixListener::bind(stale.join("control.sock")).unwrap();
    drop(stale_socket);
    assert_eq!(
        select_endpoint(None, None, Some(root.path().into())).unwrap(),
        path
    );
    let second = Harness::start(root.path(), None);
    let error = select_endpoint(None, None, Some(root.path().into()))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(path.to_str().unwrap()) && error.contains(second.path.to_str().unwrap())
    );
    assert_eq!(
        select_endpoint(Some(path.clone()), Some(second.path.clone()), None).unwrap(),
        path
    );
    drop(second);
    drop(first);
    assert!(!path.exists() && !path.parent().unwrap().exists());

    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let explicit = root.path().join("chosen.sock");
    fs::write(&explicit, b"keep").unwrap();
    assert!(Endpoint::bind(None, Some(&explicit)).is_err());
    assert_eq!(fs::read(&explicit).unwrap(), b"keep");
    fs::remove_file(&explicit).unwrap();
    let server = Harness::start(root.path(), Some(&explicit));
    let mut client = Client::connect(&explicit).unwrap();
    fs::remove_file(&explicit).unwrap();
    fs::write(&explicit, b"replacement").unwrap();
    client.hello().unwrap();
    drop(server);
    assert_eq!(fs::read(&explicit).unwrap(), b"replacement");
    assert_eq!(fs::metadata(root.path()).unwrap().mode() & 0o777, 0o755);

    // Direct session directory (where runtime itself holds control.sock) and empty env values resolve cleanly.
    let direct_session = Endpoint::bind(Some(root.path()), None).unwrap();
    let direct_dir = direct_session.path().parent().unwrap().to_path_buf();
    assert_eq!(
        select_endpoint(
            None,
            Some(PathBuf::new()),
            Some(direct_dir.clone())
        )
        .unwrap(),
        direct_session.path()
    );
    drop(direct_session);

    // Unconnectable socket with 0000 permissions reports PermissionDenied instead of NotFound.
    if rustix::process::geteuid().as_raw() != 0 {
        let locked = root.path().join(format!("afar-{}", "a".repeat(32)));
        fs::create_dir(&locked).unwrap();
        let locked_sock = locked.join("control.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&locked_sock).unwrap();
        fs::set_permissions(&locked_sock, fs::Permissions::from_mode(0o000)).unwrap();
        let err = select_endpoint(None, None, Some(root.path().into())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        fs::set_permissions(&locked_sock, fs::Permissions::from_mode(0o600)).unwrap();
        drop(_listener);
        let _ = fs::remove_file(&locked_sock);
        let _ = fs::remove_dir(&locked);
    }
}

#[test]
fn fragmented_and_pipelined_requests_preserve_framing_and_error_recovery() {
    let root = tempfile::tempdir().unwrap();
    let server = Harness::start(root.path(), None);
    let mut stream = server.raw();
    stream
        .get_mut()
        .write_all(b"{\"v\":1,\"id\":\"a\",\"method\":\"hello\",\"params\":{}")
        .unwrap();
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(30)))
        .unwrap();
    assert!(matches!(
        stream.fill_buf().unwrap_err().kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ));
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.get_mut().write_all(b"}\n{\"v\":1,\"id\":\"b\",\"method\":\"unknown\",\"params\":{}}\n{\"v\":1,\"id\":\"c\",\"method\":\"hello\",\"params\":{\"extra\":true}}\n").unwrap();
    let first = read(&mut stream);
    assert_eq!(first["id"], "a");
    assert_eq!(first["result"]["session"], server.session);
    assert_eq!(read(&mut stream)["error"]["code"], "unknown_method");
    assert_eq!(read(&mut stream)["error"]["code"], "invalid_params");
    for _ in 0..30 {
        stream
            .get_mut()
            .write_all(b"{\"v\":1,\"id\":\"again\",\"method\":\"hello\",\"params\":{}}\n")
            .unwrap();
    }
    for _ in 0..30 {
        assert_eq!(read(&mut stream)["result"]["session"], server.session);
    }
}

#[test]
fn malformed_and_oversized_frames_close_only_their_own_connection() {
    let root = tempfile::tempdir().unwrap();
    let server = Harness::start(root.path(), None);
    for (frame, code) in [
        (
            b"{\"v\":1,\"id\":\"a\",\"method\":\"hello\",\"params\":{\"x\":1,\"x\":2}}\n"
                .as_slice(),
            "invalid_request",
        ),
        (
            b"{\"v\":2,\"id\":\"a\",\"method\":\"hello\",\"params\":{}}\n".as_slice(),
            "unsupported_version",
        ),
        (
            b"{\"v\":1.0,\"id\":\"a\",\"method\":\"hello\",\"params\":{}}\n".as_slice(),
            "invalid_request",
        ),
        (
            b"{\"v\":1,\"id\":\"a\",\"method\":\"hello\",\"params\":{},\"extra\":1}\n".as_slice(),
            "invalid_request",
        ),
        (b"\xff\n".as_slice(), "invalid_request"),
    ] {
        let mut stream = server.raw();
        stream.get_mut().write_all(frame).unwrap();
        assert_eq!(read(&mut stream)["error"]["code"], code);
        assert!(stream.fill_buf().unwrap().is_empty());
    }
    let mut stream = server.raw();
    stream
        .get_mut()
        .write_all(&vec![b'x'; REQUEST_LIMIT])
        .unwrap();
    assert_eq!(read(&mut stream)["error"]["code"], "resource_limit");
    assert!(stream.fill_buf().unwrap().is_empty());
    Client::connect(&server.path).unwrap().hello().unwrap();
}

#[test]
fn response_size_and_connection_limits_preserve_existing_clients() {
    let root = tempfile::tempdir().unwrap();
    let server = Harness::start(root.path(), None);
    let mut client = Client::connect(&server.path).unwrap();
    let crate::ClientError::Server(error) = client.call("oversized", json!({})).unwrap_err() else {
        panic!("oversized response was not replaced by a complete error frame");
    };
    assert_eq!(error.code, "resource_limit");
    client.hello().unwrap();
    let mut clients = vec![client];
    for _ in 1..CONNECTION_LIMIT {
        let mut client = Client::connect(&server.path).unwrap();
        client.hello().unwrap();
        clients.push(client);
    }
    let mut excess = server.raw();
    let rejection = read(&mut excess);
    assert_eq!(rejection["id"], Value::Null);
    assert_eq!(rejection["error"]["code"], "resource_limit");
    assert!(excess.fill_buf().unwrap().is_empty());
    clients[0].hello().unwrap();
}

#[test]
fn client_rejects_mismatched_and_ambiguous_responses_and_reports_uncorrelated_errors() {
    let root = tempfile::tempdir().unwrap();
    for (index, reply) in [
        "{\"v\":1,\"id\":\"wrong\",\"result\":null}\n",
        "{\"v\":1,\"id\":\"1\",\"id\":\"1\",\"result\":null}\n",
        "{\"v\":1,\"id\":\"1\",\"error\":{\"code\":\"internal_error\",\"message\":\"failed\"}}\n",
        "{\"v\":1,\"id\":\"1\",\"result\":null,\"error\":{\"code\":\"internal_error\",\"message\":\"failed\",\"data\":null}}\n",
        "{\"v\":1,\"id\":\"1\",\"extra\":true}\n",
        "{\"v\":1,\"id\":null,\"error\":{\"code\":\"resource_limit\",\"message\":\"full\",\"data\":null}}\n",
    ].into_iter().enumerate() {
        let path = root.path().join(format!("reply-{index}.sock"));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            reader.get_mut().write_all(reply.as_bytes()).unwrap();
        });
        let error = Client::connect(&path).unwrap().call("hello", json!({})).unwrap_err();
        worker.join().unwrap();
        if index == 5 {
            let crate::ClientError::Server(error) = error else { panic!("uncorrelated server error was discarded"); };
            assert_eq!(error.code, "resource_limit");
        } else {
            let crate::ClientError::Transport(error) = error else { panic!("malformed response was trusted"); };
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }
}

#[test]
fn a_half_closed_slow_reader_does_not_spin_or_block_other_clients() {
    let root = tempfile::tempdir().unwrap();
    let server = Harness::start(root.path(), None);
    let mut slow = server.raw();
    slow.get_mut()
        .write_all(b"{\"v\":1,\"id\":\"slow\",\"method\":\"large\",\"params\":{}}\n")
        .unwrap();
    slow.get_ref().shutdown(Shutdown::Write).unwrap();
    thread::sleep(Duration::from_millis(50));
    let before = server.turns.load(Ordering::Relaxed);
    thread::sleep(Duration::from_millis(50));
    assert!(
        server.turns.load(Ordering::Relaxed) - before < 100,
        "read-half closure kept idle epoll readiness spinning"
    );
    Client::connect(&server.path).unwrap().hello().unwrap();
    assert_eq!(read(&mut slow)["result"].as_str().unwrap().len(), 900_000);
    assert!(slow.fill_buf().unwrap().is_empty());

    let mut flood = server.raw();
    flood
        .get_mut()
        .write_all(&b"{\"v\":1,\"id\":\"large\",\"method\":\"large\",\"params\":{}}\n".repeat(8))
        .unwrap();
    let mut discarded = Vec::new();
    flood.read_to_end(&mut discarded).unwrap();
    Client::connect(&server.path).unwrap().hello().unwrap();
}

#[test]
fn requests_cannot_starve_other_owner_sources_and_unterminated_eof_is_discarded() {
    let root = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(root.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    loop_
        .handle()
        .insert_source(Source::new(endpoint).unwrap(), |incoming, _, count| {
            *count += 1;
            incoming.responder.respond(Ok(json!(null)))
        })
        .unwrap();
    let mut stream = UnixStream::connect(path).unwrap();
    let pipeline: String = (0..100)
        .map(|i| format!("{{\"v\":1,\"id\":\"{i}\",\"method\":\"hello\",\"params\":{{}}}}\n"))
        .collect();
    stream.write_all(pipeline.as_bytes()).unwrap();
    stream.write_all(b"{\"v\":").unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut count = 0;
    loop_.dispatch(Duration::from_secs(1), &mut count).unwrap();
    loop_.dispatch(Duration::from_secs(1), &mut count).unwrap();
    assert!(count > 0 && count <= REQUEST_BUDGET);
    let (ping, source) = make_ping().unwrap();
    let hit = Arc::new(AtomicUsize::new(0));
    let flag = hit.clone();
    loop_
        .handle()
        .insert_source(source, move |_, _, _| {
            flag.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
    ping.ping();
    for _ in 0..3 {
        loop_.dispatch(Duration::ZERO, &mut count).unwrap();
    }
    assert_eq!(hit.load(Ordering::Relaxed), 1);
    assert!(
        count < 100,
        "one owner turn consumed an unbounded request pipeline"
    );
    stream.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut replies = Vec::new();
    while count < 100 {
        assert!(Instant::now() < deadline, "request pipeline stalled");
        loop_
            .dispatch(Duration::from_millis(10), &mut count)
            .unwrap();
        let mut bytes = [0; 8192];
        loop {
            match stream.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => replies.extend_from_slice(&bytes[..n]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("read responses: {error}"),
            }
        }
    }
    assert_eq!(count, 100);
    let replies: Vec<Value> = std::str::from_utf8(&replies)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 100);
    assert!(
        replies
            .iter()
            .all(|reply| reply.get("result") == Some(&Value::Null))
    );
}

#[test]
fn subscriptions_queue_events_before_responses_and_failed_snapshots_do_not_subscribe() {
    let runtime = tempfile::tempdir().unwrap();
    let harness = Harness::start(runtime.path(), None);
    let mut client = Client::connect(&harness.path).unwrap();
    assert_eq!(client.subscribe().unwrap()["revision"], "1");
    let mut events = Vec::new();
    let reply = client
        .call_with_events("publish", json!({}), |event| {
            events.push(event);
            Ok(())
        })
        .unwrap();
    assert_eq!(reply["revision"], "2");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].revision, "2");
    assert!(
        matches!(client.call_with_events("events.subscribe", json!({}), |_|Ok(())), Err(crate::ClientError::Server(error)) if error.code=="invalid_params")
    );
    let mut other = Client::connect(&harness.path).unwrap();
    assert!(
        matches!(other.call("oversized-subscribe", json!({})), Err(crate::ClientError::Server(error)) if error.code=="resource_limit")
    );
    other.call("publish", json!({})).unwrap();
    assert_eq!(client.next_event().unwrap().revision, "3");
    other.hello().unwrap();
    let snapshot = other.subscribe().unwrap();
    assert_eq!(snapshot["revision"], "3");
    other
        .call_with_events("publish", json!({}), |_| Ok(()))
        .unwrap();
    assert_eq!(client.next_event().unwrap().revision, "4");
}

#[test]
fn half_closed_subscribers_receive_events_and_slow_or_oversized_streams_retire_only_their_peers() {
    let runtime = tempfile::tempdir().unwrap();
    let harness = Harness::start(runtime.path(), None);
    let mut slow = harness.raw();
    slow.get_mut()
        .write_all(b"{\"v\":1,\"id\":\"s\",\"method\":\"events.subscribe\",\"params\":{}}\n")
        .unwrap();
    slow.get_ref().shutdown(Shutdown::Write).unwrap();
    assert_eq!(read(&mut slow)["result"]["revision"], "1");
    let mut producer = Client::connect(&harness.path).unwrap();
    producer.call("publish", json!({})).unwrap();
    assert_eq!(read(&mut slow)["data"]["revision"], "2");
    let mut fast = Client::connect(&harness.path).unwrap();
    fast.subscribe().unwrap();
    for revision in 3..=10 {
        producer.call("large-event", json!({})).unwrap();
        assert_eq!(fast.next_event().unwrap().revision, revision.to_string());
    }
    let mut remaining = Vec::new();
    slow.read_to_end(&mut remaining).unwrap();
    producer.hello().unwrap();
    producer.call("oversized-event", json!({})).unwrap();
    assert!(fast.next_event().is_err());
    producer.hello().unwrap();
    // Closing an otherwise idle subscriber must not leave HUP spinning the source.
    let mut idle = Client::connect(&harness.path).unwrap();
    idle.subscribe().unwrap();
    drop(idle);
    thread::sleep(Duration::from_millis(50));
    let turns = harness.turns.load(Ordering::Relaxed);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(harness.turns.load(Ordering::Relaxed), turns);
}

#[test]
fn subscribed_clients_reject_revision_gaps_repeats_and_ambiguous_event_envelopes() {
    for frame in [
        json!({"v":1,"event":"desktop.changed","data":{"revision":"1","changes":[{}]}}),
        json!({"v":1,"event":"desktop.changed","data":{"revision":"3","changes":[{}]}}),
        json!({"v":1,"event":"desktop.changed","data":{"revision":"02","changes":[{}]}}),
        json!({"v":1,"event":"desktop.changed","data":{"revision":"2","changes":[]}}),
        json!({"v":1,"id":"1","event":"desktop.changed","data":{"revision":"2","changes":[{}]}}),
        json!({"v":1,"event":"desktop.changed","result":{},"data":{"revision":"2","changes":[{}]}}),
    ] {
        let runtime = tempfile::tempdir().unwrap();
        let path = runtime.path().join("peer.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut peer = BufReader::new(stream);
            let request = read(&mut peer);
            writeln!(
                peer.get_mut(),
                "{}",
                json!({"v":1,"id":request["id"],"result":{"revision":"1"}})
            )
            .unwrap();
            writeln!(peer.get_mut(), "{frame}").unwrap();
        });
        let mut client = Client::connect(&path).unwrap();
        client.subscribe().unwrap();
        assert!(client.next_event().is_err());
        worker.join().unwrap();
    }
}

#[test]
fn client_accepts_additive_fields_in_responses_handshakes_errors_and_events() {
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("additive.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let worker = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut peer = BufReader::new(stream);

        let hello_req = read(&mut peer);
        writeln!(
            peer.get_mut(),
            "{}",
            json!({
                "v": 1,
                "id": hello_req["id"],
                "extra_envelope": true,
                "result": {
                    "protocol": 1,
                    "session": "0123456789abcdef0123456789abcdef",
                    "backend": "nested",
                    "actions": ["window.focus"],
                    "extra_hello": 1
                }
            })
        )
        .unwrap();

        let err_req = read(&mut peer);
        writeln!(
            peer.get_mut(),
            "{}",
            json!({
                "v": 1,
                "id": err_req["id"],
                "extra_envelope": 1,
                "error": {
                    "code": "invalid_params",
                    "message": "bad",
                    "data": null,
                    "extra_error": true
                }
            })
        )
        .unwrap();

        let sub_req = read(&mut peer);
        writeln!(
            peer.get_mut(),
            "{}",
            json!({"v":1,"id":sub_req["id"],"result":{"revision":"1","extra_sub":true}})
        )
        .unwrap();

        for frame in [
            json!({
                "v": 1,
                "event": "desktop.changed",
                "extra_frame": true,
                "data": {"revision": "2", "changes": [{"kind": "window"}], "extra_data": "ok"}
            }),
            json!({
                "v": 1,
                "event": "shortcut.activated",
                "extra_frame": true,
                "data": {"id": "sc1", "timestamp": "42", "extra_shortcut": 1}
            }),
            json!({
                "v": 1,
                "event": "shortcut.revoked",
                "extra_frame": true,
                "data": {"id": "sc1", "reason": "configuration_conflict", "extra_revoke": 1}
            }),
            json!({
                "v": 1,
                "event": "switcher.changed",
                "extra_frame": true,
                "data": {
                    "extra_data": true,
                    "session": {
                        "id": "7",
                        "output": "eDP-1",
                        "windows": ["w1", "w2"],
                        "selected": "w2",
                        "extra_session": "ignored"
                    }
                }
            }),
        ] {
            writeln!(peer.get_mut(), "{frame}").unwrap();
        }
    });

    let mut client = Client::connect(&path).unwrap();
    let hello = client.hello().unwrap();
    assert_eq!(hello.protocol, 1);
    assert_eq!(hello.backend, Backend::Nested);
    assert_eq!(hello.actions, vec!["window.focus"]);

    let crate::ClientError::Server(failure) = client.call("bad.method", json!({})).unwrap_err() else {
        panic!("expected server failure with additive fields");
    };
    assert_eq!(failure.code, "invalid_params");
    assert_eq!(failure.message, "bad");

    client.subscribe().unwrap();
    let desktop = client.next_event().unwrap();
    assert_eq!(desktop.revision, "2");
    assert_eq!(desktop.changes, vec![json!({"kind": "window"})]);

    assert_eq!(
        client.next_shortcut_event().unwrap(),
        crate::ShortcutEvent::Activated {
            id: "sc1".into(),
            timestamp: "42".into(),
        }
    );
    assert_eq!(
        client.next_shortcut_event().unwrap(),
        crate::ShortcutEvent::Revoked {
            id: "sc1".into(),
            reason: "configuration_conflict".into(),
        }
    );

    let crate::Notification::Switcher(switcher) = client.next_notification().unwrap() else {
        panic!("expected switcher notification");
    };
    let session = switcher.session.unwrap();
    assert_eq!(session.id, "7");
    assert_eq!(session.output, "eDP-1");
    assert_eq!(session.windows, vec!["w1", "w2"]);
    assert_eq!(session.selected, "w2");

    worker.join().unwrap();
}

#[test]
fn deferred_replies_preserve_correlation_limits_half_close_and_connection_retirement() {
    let directory = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::bind(Some(directory.path()), None).unwrap();
    let path = endpoint.path().to_owned();
    let mut loop_ = EventLoop::<Vec<crate::Responder>>::try_new().unwrap();
    loop_
        .handle()
        .insert_source(Source::new(endpoint).unwrap(), |incoming, _, pending| {
            match incoming.request.method.as_str() {
                "hold" => pending.push(incoming.responder),
                "finish" => {
                    for (index, responder) in pending.drain(..).enumerate().rev() {
                        responder.respond(Ok(json!(index)))?;
                    }
                    incoming.responder.respond(Ok(json!(true)))?;
                }
                _ => unreachable!(),
            }
            Ok(())
        })
        .unwrap();
    let stream = UnixStream::connect(&path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut peer = BufReader::new(stream);
    let pipeline: String = (0..65)
        .map(|id| {
            format!(
                "{}\n",
                json!({"v":1,"id":id.to_string(),"method":"hold","params":{}})
            )
        })
        .collect();
    peer.get_mut().write_all(pipeline.as_bytes()).unwrap();
    let mut pending = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while pending.len() < 64 {
        assert!(Instant::now() < deadline);
        loop_
            .dispatch(Duration::from_millis(10), &mut pending)
            .unwrap();
    }
    // Process the 65th request without completing any admitted work.
    for _ in 0..4 {
        loop_.dispatch(Duration::ZERO, &mut pending).unwrap();
    }
    let error = read(&mut peer);
    assert_eq!(error["id"], "64");
    assert_eq!(error["error"]["code"], "resource_limit");
    peer.get_mut().shutdown(Shutdown::Write).unwrap();
    let mut finish = UnixStream::connect(&path).unwrap();
    finish
        .write_all(b"{\"v\":1,\"id\":\"finish\",\"method\":\"finish\",\"params\":{}}\n")
        .unwrap();
    while !pending.is_empty() {
        assert!(Instant::now() < deadline);
        loop_
            .dispatch(Duration::from_millis(10), &mut pending)
            .unwrap();
    }
    for _ in 0..8 {
        loop_.dispatch(Duration::ZERO, &mut pending).unwrap();
    }
    for id in (0..64).rev() {
        let reply = read(&mut peer);
        assert_eq!(reply["id"], id.to_string());
        assert_eq!(reply["result"], id);
    }
    assert!(peer.fill_buf().unwrap().is_empty());
    let mut reused = BufReader::new(UnixStream::connect(&path).unwrap());
    reused
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    reused.get_mut().write_all(b"{\"v\":1,\"id\":\"duplicate\",\"method\":\"hold\",\"params\":{}}\n{\"v\":1,\"id\":\"duplicate\",\"method\":\"hold\",\"params\":{}}\n").unwrap();
    for _ in 0..8 {
        loop_.dispatch(Duration::ZERO, &mut pending).unwrap();
    }
    assert_eq!(read(&mut reused)["error"]["code"], "invalid_request");
    assert!(reused.fill_buf().unwrap().is_empty());
    assert_eq!(pending.len(), 1);
    // Completion after rejection/disconnect must not resurrect a retired socket.
    pending.pop().unwrap().respond(Ok(json!(true))).unwrap();
}

#[test]
fn spawn_contract_preserves_argument_vectors_and_rejects_invalid_programs_and_window_targets() {
    let value = json!({"action":"app.spawn","args":{"argv":["a program","two words","$(touch marker)","", "--flag"]}});
    let invocation = crate::Invocation::parse(value.as_object().unwrap().clone()).unwrap();
    assert_eq!(invocation.params(), value);
    for params in [
        json!({"action":"app.spawn","args":{"argv":[]}}),
        json!({"action":"app.spawn","args":{"argv":[""]}}),
        json!({"action":"app.spawn","args":{"argv":["app","bad\u{0}argument"]}}),
        json!({"action":"app.spawn","args":{"argv":["app",1]}}),
        json!({"action":"app.spawn","args":{"argv":["app"]},"target":"focused"}),
        json!({"action":"app.spawn","args":{"argv":["app"]},"target":"w1"}),
    ] {
        assert_eq!(
            crate::Invocation::parse(params.as_object().unwrap().clone())
                .unwrap_err()
                .code,
            "invalid_params"
        );
    }
}

#[test]
fn session_quit_contract_rejects_window_targets_and_unknown_args() {
    assert!(crate::ACTIONS.contains(&"session.quit"));
    let value = json!({"action": "session.quit", "args": {}});
    let invocation = crate::Invocation::parse(value.as_object().unwrap().clone()).unwrap();
    assert_eq!(invocation.params(), value);
    for params in [
        json!({"action": "session.quit", "target": "focused", "args": {}}),
        json!({"action": "session.quit", "target": "w1", "args": {}}),
        json!({"action": "session.quit", "args": {"force": true}}),
    ] {
        assert_eq!(
            crate::Invocation::parse(params.as_object().unwrap().clone())
                .unwrap_err()
                .code,
            "invalid_params"
        );
    }
}

#[test]
fn screenshot_contracts_reject_window_targets_and_unknown_args() {
    for action in ["screenshot", "screenshot.screen"] {
        assert!(crate::ACTIONS.contains(&action));
        let value = json!({"action": action, "args": {}});
        let invocation = crate::Invocation::parse(value.as_object().unwrap().clone()).unwrap();
        assert_eq!(invocation.params(), value);
        for params in [
            json!({"action": action, "target": "focused", "args": {}}),
            json!({"action": action, "target": "w1", "args": {}}),
            json!({"action": action, "args": {"output": "DP-1"}}),
        ] {
            assert_eq!(
                crate::Invocation::parse(params.as_object().unwrap().clone())
                    .unwrap_err()
                    .code,
                "invalid_params"
            );
        }
    }

    assert!(crate::ACTIONS.contains(&"screenshot.window"));
    for value in [
        json!({"action": "screenshot.window", "args": {}}),
        json!({"action": "screenshot.window", "target": "focused", "args": {}}),
        json!({"action": "screenshot.window", "target": "w3", "args": {}}),
    ] {
        let invocation = crate::Invocation::parse(value.as_object().unwrap().clone()).unwrap();
        assert_eq!(invocation.params(), value);
    }
    assert_eq!(
        crate::Invocation::parse(
            json!({"action": "screenshot.window", "args": {"target": "w1"}})
                .as_object()
                .unwrap()
                .clone()
        )
        .unwrap_err()
        .code,
        "invalid_params"
    );
}

#[test]
fn spawn_gpu_option_is_backwards_compatible_and_gpu_rpcs_frame_cleanly() {
    // Legacy app.spawn without gpu continues to parse and omit gpu on serialization.
    let legacy = json!({"action": "app.spawn", "args": {"argv": ["foot"]}});
    let parsed_legacy =
        crate::Invocation::parse(legacy.as_object().unwrap().clone()).unwrap();
    assert_eq!(parsed_legacy.params(), legacy);

    // Explicit gpu override round-trips cleanly.
    let with_gpu =
        json!({"action": "app.spawn", "args": {"argv": ["vkcube"], "gpu": "discrete"}});
    let parsed_gpu = crate::Invocation::parse(with_gpu.as_object().unwrap().clone()).unwrap();
    assert_eq!(parsed_gpu.params(), with_gpu);

    // Invalid gpu value is rejected.
    assert_eq!(
        crate::Invocation::parse(
            json!({"action": "app.spawn", "args": {"argv": ["vkcube"], "gpu": "turbo"}})
                .as_object()
                .unwrap()
                .clone()
        )
        .unwrap_err()
        .code,
        "invalid_params"
    );

    // Real Unix-socket Client::gpu_get and Client::gpu_set_mode framing.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("control.sock");
    let endpoint = crate::Endpoint::bind(None, Some(&socket)).unwrap();
    let source = crate::Source::new(endpoint).unwrap();
    let mut event_loop = calloop::EventLoop::<Vec<crate::Request>>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(source, |incoming, _, received| {
            let method = incoming.request.method.clone();
            let params = incoming.request.params.clone();
            received.push(incoming.request);
            let reply = Ok(json!({
                "echo_method": method,
                "echo_params": params,
            }));
            incoming.responder.respond(reply)
        })
        .unwrap();

    let client_path = socket.clone();
    let client_thread = std::thread::spawn(move || {
        let mut client = crate::Client::connect(&client_path).unwrap();
        let got = client.gpu_get().unwrap();
        let set_discrete = client
            .gpu_set_mode(
                crate::GpuMode::Discrete,
                true,
                Some(Some(std::path::Path::new("/dev/dri/renderD129"))),
            )
            .unwrap();
        let clear_override = client
            .gpu_set_mode(crate::GpuMode::Hybrid, false, Some(None))
            .unwrap();
        (got, set_discrete, clear_override)
    });

    let mut received = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while received.len() < 3 {
        assert!(std::time::Instant::now() < deadline);
        event_loop
            .dispatch(std::time::Duration::from_millis(20), &mut received)
            .unwrap();
    }
    let (got, set_discrete, clear_override) = client_thread.join().unwrap();
    assert_eq!(got["echo_method"], "gpu.get");
    assert_eq!(got["echo_params"], json!({}));
    assert_eq!(set_discrete["echo_method"], "gpu.set_mode");
    assert_eq!(
        set_discrete["echo_params"],
        json!({"mode": "discrete", "persist": true, "render_device": "/dev/dri/renderD129"})
    );
    assert_eq!(clear_override["echo_method"], "gpu.set_mode");
    assert_eq!(
        clear_override["echo_params"],
        json!({"mode": "hybrid", "persist": false, "render_device": null})
    );
}
