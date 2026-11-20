mod support;

use futures_lite::{StreamExt, future::block_on};
use std::{
    collections::HashMap,
    fs::{self, File},
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
type Dict = HashMap<String, OwnedValue>;
type Choices = Vec<(String, String, Vec<(String, String)>, String)>;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn process(command: &mut Command, log: &Path) -> Process {
    let file = File::create(log).unwrap();
    Process(
        command
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .spawn()
            .unwrap(),
    )
}
fn value<T: Into<Value<'static>>>(value: T) -> OwnedValue {
    value.into().try_to_owned().unwrap()
}

struct Access {
    calls: Arc<AtomicU32>,
    response: Arc<AtomicU32>,
    entered: async_channel::Sender<()>,
    closed: async_channel::Sender<()>,
    close_reply: async_channel::Receiver<()>,
}
struct Dialog {
    cancel: async_channel::Sender<()>,
    reply: Option<async_channel::Receiver<()>>,
}
#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Dialog {
    async fn close(&self) {
        self.cancel.close();
        if let Some(reply) = &self.reply {
            reply.recv().await.unwrap();
        }
    }
}
#[zbus::interface(name = "org.freedesktop.impl.portal.Access")]
impl Access {
    #[allow(clippy::too_many_arguments)]
    async fn access_dialog(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        _parent: String,
        _title: String,
        _subtitle: String,
        _body: String,
        options: Dict,
        #[zbus(connection)] connection: &Connection,
    ) -> (u32, Dict) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let choices = Choices::try_from(options["choices"].try_clone().unwrap()).unwrap();
        let selected: Vec<(String, String)> = if choices[0].2.is_empty() {
            choices
                .iter()
                .map(|(id, _, _, _)| (id.clone(), "true".to_owned()))
                .collect()
        } else {
            let source = choices[0]
                .2
                .iter()
                .find(|(_, label)| label.contains("Selected window"))
                .unwrap_or(&choices[0].2[0]);
            vec![("source".to_owned(), source.0.clone())]
        };
        let response = self.response.load(Ordering::SeqCst);
        if response == 2 || response == 3 {
            let (cancel, cancelled) = async_channel::bounded(1);
            connection
                .object_server()
                .at(
                    &handle,
                    Dialog {
                        cancel,
                        reply: (response == 3).then(|| self.close_reply.clone()),
                    },
                )
                .await
                .unwrap();
            self.entered.send(()).await.unwrap();
            assert!(cancelled.recv().await.is_err());
            self.closed.send(()).await.unwrap();
            connection
                .object_server()
                .remove::<Dialog, _>(&handle)
                .await
                .unwrap();
            return (1, Dict::new());
        }
        if response == 4 {
            return (2, Dict::new());
        }
        (
            response,
            HashMap::from([("choices".into(), value(selected))]),
        )
    }
}

fn wait_node_removed(node: u32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let output = Command::new("pw-cli")
            .args(["info", &node.to_string()])
            .output()
            .unwrap();
        if !output.status.success()
            || String::from_utf8_lossy(&output.stderr).contains("unknown global")
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "PipeWire node survived session closure"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

async fn wait_bus(connection: &Connection, name: &str) {
    let bus = zbus::fdo::DBusProxy::new(connection).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !bus.name_has_owner(name.try_into().unwrap()).await.unwrap() {
        assert!(
            Instant::now() < deadline,
            "D-Bus service {name} did not start"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
async fn request(
    portal: &Proxy<'_>,
    method: &str,
    session: Option<&OwnedObjectPath>,
    mut options: Dict,
    token: &str,
) -> (u32, Dict) {
    let connection = portal.connection();
    let sender = connection
        .unique_name()
        .unwrap()
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await
    .unwrap();
    let mut response = request.receive_signal("Response").await.unwrap();
    options.insert("handle_token".into(), value(token.to_owned()));
    let returned: OwnedObjectPath = match method {
        "CreateSession" => portal.call(method, &(options,)).await.unwrap(),
        "SelectSources" => portal
            .call(method, &(session.unwrap(), options))
            .await
            .unwrap(),
        "Start" => portal
            .call(method, &(session.unwrap(), "", options))
            .await
            .unwrap(),
        _ => unreachable!(),
    };
    assert_eq!(returned.as_str(), path);
    response.next().await.unwrap().body().deserialize().unwrap()
}
async fn selected_session(
    portal: &Proxy<'_>,
    token: &str,
    types: u32,
    multiple: bool,
) -> OwnedObjectPath {
    let (code, result) = request(
        portal,
        "CreateSession",
        None,
        HashMap::from([("session_handle_token".into(), value(token.to_owned()))]),
        &format!("{token}_create"),
    )
    .await;
    assert_eq!(code, 0);
    let session = OwnedObjectPath::try_from(
        String::try_from(result["session_handle"].try_clone().unwrap()).unwrap(),
    )
    .unwrap();
    let (code, _) = request(
        portal,
        "SelectSources",
        Some(&session),
        HashMap::from([
            ("types".into(), value(types)),
            ("multiple".into(), value(multiple)),
            ("cursor_mode".into(), value(1u32)),
        ]),
        &format!("{token}_select"),
    )
    .await;
    assert_eq!(code, 0);
    session
}

async fn consume(
    portal: &Proxy<'_>,
    session: &OwnedObjectPath,
    node: u32,
    root: &Path,
    label: &str,
    count: usize,
) -> Vec<u8> {
    let remote: zbus::zvariant::OwnedFd = portal
        .call("OpenPipeWireRemote", &(&session, Dict::new()))
        .await
        .unwrap();
    let remote: OwnedFd = remote.into();
    rustix::io::fcntl_setfd(&remote, rustix::io::FdFlags::empty()).unwrap();
    let pixels = root.join(format!("{label}.bgra"));
    let mut consumer = process(
        Command::new("gst-launch-1.0")
            .env("GST_DEBUG", "pipewire*:5")
            .args([
                "-q",
                "pipewiresrc",
                &format!("fd={}", remote.as_raw_fd()),
                &format!("path={node}"),
                &format!("num-buffers={count}"),
                "!",
                "video/x-raw,format=BGRA",
                "!",
                "filesink",
                &format!("location={}", pixels.display()),
            ]),
        &root.join("consumer.log"),
    );
    drop(remote);
    // The private daemon has no session manager. Link only its test nodes.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let outputs = Command::new("pw-link").arg("-o").output().unwrap();
        let inputs = Command::new("pw-link").arg("-i").output().unwrap();
        let outputs = String::from_utf8(outputs.stdout).unwrap();
        let inputs = String::from_utf8(inputs.stdout).unwrap();
        if let (Some(output), Some(input)) = (
            outputs
                .lines()
                .find(|line| line.contains("afar-screencast")),
            inputs.lines().next(),
        ) {
            assert!(
                Command::new("pw-link")
                    .args([output.trim(), input.trim()])
                    .status()
                    .unwrap()
                    .success()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "video ports not ready: {outputs:?} {inputs:?}; see consumer.log"
        );
        thread::sleep(Duration::from_millis(25));
    }
    loop {
        if let Some(status) = consumer.0.try_wait().unwrap() {
            assert!(status.success(), "see consumer.log");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "consumer stalled; see consumer.log"
        );
        thread::sleep(Duration::from_millis(25));
    }
    fs::read(&pixels).unwrap()
}

// Requires an isolated D-Bus/PipeWire session and a real GLES render node.
// Catches incorrect source pixels, resize renegotiation, blocked cancellation, and leaked streams.
#[test]
#[ignore = "requires private desktop portal and PipeWire daemons, GStreamer, and AFAR_TEST_RENDER_NODE"]
fn portal_selects_window_and_streams_pixels() {
    if support::isolated("portal_selects_window_and_streams_pixels") {
        return;
    }
    let root = std::env::var_os("AFAR_PORTAL_TEST_ROOT").expect("private test root is required");
    let root = Path::new(&root);
    let mut pipewire = process(&mut Command::new("pipewire"), &root.join("pipewire.log"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !root.join("runtime/pipewire-0").exists() {
        assert!(
            Instant::now() < deadline,
            "private PipeWire daemon did not start"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let socket = root.join("wayland");
    let _server = support::Server::new(&socket);
    let mut window = support::Window::new(&socket);
    block_on(async {
        let (entered, entering) = async_channel::bounded(1);
        let (closed, closing) = async_channel::bounded(1);
        let (close_reply, close_gate) = async_channel::bounded(1);
        let calls = Arc::new(AtomicU32::new(0));
        let response = Arc::new(AtomicU32::new(0));
        let access = zbus::connection::Builder::session()
            .unwrap()
            .name("org.afar.TestAccess")
            .unwrap()
            .serve_at(
                "/org/freedesktop/portal/desktop",
                Access {
                    calls: calls.clone(),
                    response: response.clone(),
                    entered,
                    closed,
                    close_reply: close_gate,
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::session()
            .unwrap()
            .method_timeout(Duration::from_secs(3))
            .build()
            .await
            .unwrap();
        let _backend = process(
            Command::new(env!("CARGO_BIN_EXE_afar-portal"))
                .env("RUST_LOG", "warn,afar_portal=debug")
                .args(["--wayland-socket"])
                .arg(&socket),
            &root.join("backend.log"),
        );
        wait_bus(
            &client,
            "org.freedesktop.impl.portal.desktop.afar.screencast",
        )
        .await;
        let _frontend = process(
            Command::new("/usr/libexec/xdg-desktop-portal").arg("--verbose"),
            &root.join("frontend.log"),
        );
        wait_bus(&client, "org.freedesktop.portal.Desktop").await;
        let portal = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
        )
        .await
        .unwrap();
        let session = selected_session(&portal, "share", 2, false).await;
        let (code, result) =
            request(&portal, "Start", Some(&session), Dict::new(), "share_start").await;
        assert_eq!(code, 0, "see backend.log");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let streams = Vec::<(u32, Dict)>::try_from(result["streams"].try_clone().unwrap()).unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(u32::try_from(&streams[0].1["source_type"]).unwrap(), 2);
        let node = streams[0].0;
        assert_eq!(
            consume(&portal, &session, node, root, "window", 3).await,
            support::Window::pixels().repeat(3)
        );
        let remote: zbus::zvariant::OwnedFd = portal
            .call("OpenPipeWireRemote", &(&session, Dict::new()))
            .await
            .unwrap();
        let receiver = support::video::Receiver::new(remote.into(), node);
        receiver.expect((4, 2), &support::Window::pixels());
        for (size, color) in [
            ((7, 5), 0xff123456u32),
            ((2, 3), 0xffabcdef),
            ((6, 4), 0xff654321),
        ] {
            let pixels = vec![color.to_ne_bytes(); (size.0 * size.1) as usize].concat();
            window.paint(size, &pixels);
            receiver.expect((size.0 as u32, size.1 as u32), &pixels);
        }
        window.paint((4, 2), &support::Window::pixels());
        receiver.expect((4, 2), &support::Window::pixels());
        drop(receiver);
        let session_proxy = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            session.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        session_proxy.call::<_, _, ()>("Close", &()).await.unwrap();
        wait_node_removed(node);
        let monitor = selected_session(&portal, "monitor", 1, false).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&monitor),
            Dict::new(),
            "monitor_start",
        )
        .await;
        assert_eq!(code, 0);
        let streams = Vec::<(u32, Dict)>::try_from(result["streams"].try_clone().unwrap()).unwrap();
        assert_eq!(u32::try_from(&streams[0].1["source_type"]).unwrap(), 1);
        let mut expected = [0xff000000u32.to_ne_bytes(); 8 * 6].concat();
        let window_pixels = support::Window::pixels();
        expected[..16].copy_from_slice(&window_pixels[..16]);
        expected[32..48].copy_from_slice(&window_pixels[16..]);
        assert_eq!(
            consume(&portal, &monitor, streams[0].0, root, "monitor", 1).await,
            expected
        );
        let remote: zbus::zvariant::OwnedFd = portal
            .call("OpenPipeWireRemote", &(&monitor, Dict::new()))
            .await
            .unwrap();
        let receiver = support::video::Receiver::new(remote.into(), streams[0].0);
        receiver.expect((8, 6), &expected);
        drop(receiver);
        let monitor = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            monitor.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        monitor.call::<_, _, ()>("Close", &()).await.unwrap();
        wait_node_removed(streams[0].0);
        let simultaneous = selected_session(&portal, "simultaneous", 3, true).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&simultaneous),
            Dict::new(),
            "simultaneous_start",
        )
        .await;
        assert_eq!(code, 0);
        let streams = Vec::<(u32, Dict)>::try_from(result["streams"].try_clone().unwrap()).unwrap();
        assert_eq!(streams.len(), 2);
        let mut receivers = Vec::new();
        for (node, data) in &streams {
            let remote: zbus::zvariant::OwnedFd = portal
                .call("OpenPipeWireRemote", &(&simultaneous, Dict::new()))
                .await
                .unwrap();
            let receiver = support::video::Receiver::new(remote.into(), *node);
            match u32::try_from(&data["source_type"]).unwrap() {
                1 => receiver.expect((8, 6), &expected),
                2 => receiver.expect((4, 2), &support::Window::pixels()),
                _ => unreachable!(),
            }
            receivers.push(receiver);
        }
        let independent = selected_session(&portal, "independent", 1, false).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&independent),
            Dict::new(),
            "independent_start",
        )
        .await;
        assert_eq!(code, 0);
        let independent_streams =
            Vec::<(u32, Dict)>::try_from(result["streams"].try_clone().unwrap()).unwrap();
        let independent_node = independent_streams[0].0;
        let remote: zbus::zvariant::OwnedFd = portal
            .call("OpenPipeWireRemote", &(&independent, Dict::new()))
            .await
            .unwrap();
        let independent_receiver = support::video::Receiver::new(remote.into(), independent_node);
        independent_receiver.expect((8, 6), &expected);
        let published = independent_receiver.published_nodes();
        let over_limit = selected_session(&portal, "over_limit", 3, true).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&over_limit),
            Dict::new(),
            "over_limit_start",
        )
        .await;
        assert_eq!(code, 2);
        assert!(!result.contains_key("streams"));
        assert_eq!(
            independent_receiver.published_nodes(),
            published,
            "over-limit selection must not publish a partial stream"
        );
        let simultaneous_proxy = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            simultaneous.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        simultaneous_proxy
            .call::<_, _, ()>("Close", &())
            .await
            .unwrap();
        for (node, _) in &streams {
            wait_node_removed(*node);
        }
        drop(receivers);
        let recovered = selected_session(&portal, "released_capacity", 3, true).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&recovered),
            Dict::new(),
            "released_capacity_start",
        )
        .await;
        assert_eq!(
            code, 0,
            "released capacity must admit a new multi-source session"
        );
        let recovered_streams =
            Vec::<(u32, Dict)>::try_from(result["streams"].try_clone().unwrap()).unwrap();
        assert_eq!(recovered_streams.len(), 2);
        let recovered = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            recovered.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        recovered.call::<_, _, ()>("Close", &()).await.unwrap();
        for (node, _) in &recovered_streams {
            wait_node_removed(*node);
        }
        let changed = [0xff445566u32.to_ne_bytes(); 8].concat();
        window.paint((4, 2), &changed);
        let mut changed_output = expected.clone();
        changed_output[..16].copy_from_slice(&changed[..16]);
        changed_output[32..48].copy_from_slice(&changed[16..]);
        independent_receiver.expect((8, 6), &changed_output);
        window.paint((4, 2), &support::Window::pixels());
        independent_receiver.expect((8, 6), &expected);
        drop(independent_receiver);
        let independent = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            independent.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        independent.call::<_, _, ()>("Close", &()).await.unwrap();
        wait_node_removed(independent_node);
        response.store(1, Ordering::SeqCst);
        let cancelled = selected_session(&portal, "deny", 2, false).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&cancelled),
            Dict::new(),
            "deny_start",
        )
        .await;
        assert_eq!(code, 1);
        assert!(!result.contains_key("streams"));
        assert_eq!(calls.load(Ordering::SeqCst), 7);
        response.store(2, Ordering::SeqCst);
        let waiting = selected_session(&portal, "waiting", 2, false).await;
        let handle: OwnedObjectPath = portal
            .call(
                "Start",
                &(
                    &waiting,
                    "",
                    HashMap::from([("handle_token".to_owned(), value("waiting_start".to_owned()))]),
                ),
            )
            .await
            .unwrap();
        entering.recv().await.unwrap();
        let pending = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            handle.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await
        .unwrap();
        pending.call::<_, _, ()>("Close", &()).await.unwrap();
        closing.recv().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 8);
        response.store(4, Ordering::SeqCst);
        let failed = selected_session(&portal, "selector_failure", 1, false).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&failed),
            Dict::new(),
            "selector_failure_start",
        )
        .await;
        assert_eq!(
            code, 2,
            "selector failure must not be reported as user cancellation"
        );
        assert!(!result.contains_key("streams"));
        response.store(3, Ordering::SeqCst);
        let waiting_close = selected_session(&portal, "waiting_close", 2, false).await;
        let _: OwnedObjectPath = portal
            .call("Start", &(&waiting_close, "", Dict::new()))
            .await
            .unwrap();
        entering.recv().await.unwrap();
        let waiting_close = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            waiting_close.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        waiting_close.call::<_, _, ()>("Close", &()).await.unwrap();
        close_reply.send(()).await.unwrap();
        closing.recv().await.unwrap();

        response.store(0, Ordering::SeqCst);
        let removal = selected_session(&portal, "removal", 2, false).await;
        let (code, result) = request(
            &portal,
            "Start",
            Some(&removal),
            Dict::new(),
            "removal_start",
        )
        .await;
        assert_eq!(code, 0);
        let streams = Vec::<(u32, Dict)>::try_from(result["streams"].try_clone().unwrap()).unwrap();
        let removal = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            removal.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        let mut ended = removal.receive_signal("Closed").await.unwrap();
        drop(window);
        ended
            .next()
            .await
            .expect("source removal closes the public portal session");
        wait_node_removed(streams[0].0);
        let loss = selected_session(&portal, "pipewire_loss", 1, false).await;
        let (code, _) = request(
            &portal,
            "Start",
            Some(&loss),
            Dict::new(),
            "pipewire_loss_start",
        )
        .await;
        assert_eq!(code, 0);
        let loss = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            loss.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        let mut closed = loss.receive_signal("Closed").await.unwrap();
        pipewire.0.kill().unwrap();
        pipewire.0.wait().unwrap();
        closed
            .next()
            .await
            .expect("PipeWire loss closes the public portal session");
        drop(access);
    });
}

// A peer that accepts Wayland connections but never replies must not hold a
// cancelled portal session or its discovery worker alive until the handshake timeout.
#[test]
#[ignore = "requires dbus-run-session and xdg-desktop-portal"]
fn cancelling_discovery_closes_the_wayland_connection() {
    if support::isolated("cancelling_discovery_closes_the_wayland_connection") {
        return;
    }
    use std::{io::Read, os::unix::net::UnixListener};
    let root = std::env::var_os("AFAR_PORTAL_TEST_ROOT").unwrap();
    let root = Path::new(&root);
    let path = root.join("unresponsive-wayland");
    let listener = UnixListener::bind(&path).unwrap();
    block_on(async {
        let client = zbus::connection::Builder::session()
            .unwrap()
            .method_timeout(Duration::from_secs(1))
            .build()
            .await
            .unwrap();
        let _backend = process(
            Command::new(env!("CARGO_BIN_EXE_afar-portal"))
                .arg("--wayland-socket")
                .arg(&path),
            &root.join("backend.log"),
        );
        wait_bus(
            &client,
            "org.freedesktop.impl.portal.desktop.afar.screencast",
        )
        .await;
        let _frontend = process(
            Command::new("/usr/libexec/xdg-desktop-portal").arg("--verbose"),
            &root.join("frontend.log"),
        );
        wait_bus(&client, "org.freedesktop.portal.Desktop").await;
        let portal = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
        )
        .await
        .unwrap();
        let session = selected_session(&portal, "discovery_cancel", 1, false).await;
        let _: OwnedObjectPath = portal
            .call("Start", &(&session, "", Dict::new()))
            .await
            .unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut bytes = [0; 1024];
        assert!(
            peer.read(&mut bytes).unwrap() > 0,
            "Wayland discovery must be in progress before cancellation"
        );
        let session = Proxy::new(
            &client,
            "org.freedesktop.portal.Desktop",
            session.as_str(),
            "org.freedesktop.portal.Session",
        )
        .await
        .unwrap();
        session
            .call::<_, _, ()>("Close", &())
            .await
            .expect("cancellation must not wait for compositor replies");
        while peer
            .read(&mut bytes)
            .expect("cancelled discovery must release its Wayland connection")
            != 0
        {}
    });
}
