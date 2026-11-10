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
            loop_
                .handle()
                .insert_source(
                    Source::new(endpoint).unwrap(),
                    move |request, _, _| match request.method.as_str() {
                        "hello" if request.params.is_empty() => Ok(json!(Hello {
                            protocol: 1,
                            session: identity.clone(),
                            backend: Backend::Nested,
                            actions: Vec::new()
                        })),
                        "hello" => Err(Failure::new("invalid_params", "hello takes empty params")),
                        "large" => Ok(json!("x".repeat(900_000))),
                        "oversized" => Ok(json!("x".repeat(RESPONSE_LIMIT))),
                        _ => Err(Failure::new("unknown_method", "Unknown control method")),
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

    let stale = root.path().join(format!("elara-{}", "f".repeat(32)));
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
        if index == 3 {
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
        .insert_source(Source::new(endpoint).unwrap(), |_, _, count| {
            *count += 1;
            Ok(json!(null))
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
