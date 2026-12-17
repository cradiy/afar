use super::switching::{Keys, key};
use super::*;
use afar_control::{
    Client as ControlClient, ClientError, Endpoint, Notification, Publisher, ShortcutEvent, Source,
    SwitcherEvent, Value, json,
};
use calloop::EventLoop;
use std::{path::PathBuf, sync::mpsc, thread};

struct Owner {
    server: WaylandServer,
    policy: DesktopPolicy,
    publisher: Publisher,
}
struct Harness {
    loop_: EventLoop<'static, Owner>,
    owner: Owner,
    path: PathBuf,
    _directory: tempfile::TempDir,
}
impl Harness {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let endpoint = Endpoint::bind(Some(directory.path()), None).unwrap();
        let path = endpoint.path().to_owned();
        let source = Source::new(endpoint).unwrap();
        let publisher = source.publisher();
        let mut server = WaylandServer::new().unwrap();
        let policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
        output(&mut server, (800, 600), 1.);
        let loop_ = EventLoop::<Owner>::try_new().unwrap();
        loop_
            .handle()
            .insert_source(source, |incoming, _, owner| {
                if incoming.request.method.starts_with("switcher.") {
                    let reply = owner.policy.switcher_request(
                        &mut owner.server,
                        &owner.publisher,
                        incoming.responder.connection(),
                        incoming.request,
                    );
                    return incoming.responder.respond(reply);
                }
                owner
                    .policy
                    .shortcut_request(incoming.request, incoming.responder)
            })
            .unwrap();
        Self {
            loop_,
            owner: Owner {
                server,
                policy,
                publisher,
            },
            path,
            _directory: directory,
        }
    }
    fn turn(&mut self) {
        self.loop_
            .dispatch(Duration::from_millis(5), &mut self.owner)
            .unwrap();
        self.owner
            .policy
            .publish_shortcuts(&self.owner.server, &self.owner.publisher)
            .unwrap();
        self.owner
            .policy
            .publish_window_switcher(&mut self.owner.server, &self.owner.publisher)
            .unwrap();
    }
    fn exchange<T: Send + 'static>(
        &mut self,
        mut client: ControlClient,
        work: impl FnOnce(&mut ControlClient) -> T + Send + 'static,
    ) -> (ControlClient, T) {
        let (send, recv) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = work(&mut client);
            let _ = send.send((client, result));
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(result) = recv.try_recv() {
                worker.join().unwrap();
                return result;
            }
            assert!(Instant::now() < deadline, "shortcut exchange stalled");
            self.turn();
        }
    }
    fn call(
        &mut self,
        client: ControlClient,
        method: &'static str,
        params: Value,
    ) -> (ControlClient, Result<Value, ClientError>) {
        self.exchange(client, move |client| client.call(method, params))
    }
    fn check(&mut self, client: ControlClient, trigger: &str, expected: bool) -> ControlClient {
        let (client, reply) = self.call(client, "shortcuts.check", json!({"trigger":trigger}));
        assert_eq!(reply.unwrap()["occupied"], expected);
        client
    }
    fn key(&mut self, code: u32, state: KeyState) {
        key(&mut self.owner.server, &mut self.owner.policy, code, state);
        self.turn();
    }
    fn event(&mut self, client: ControlClient) -> (ControlClient, ShortcutEvent) {
        let (client, result) = self.exchange(client, |client| client.next_shortcut_event());
        (client, result.unwrap())
    }

    fn switcher_event(&mut self, client: ControlClient) -> (ControlClient, SwitcherEvent) {
        let (client, result) = self.exchange(client, ControlClient::next_notification);
        let Notification::Switcher(event) = result.unwrap() else {
            panic!("Expected a switcher notification");
        };
        (client, event)
    }
}
fn error(reply: Result<Value, ClientError>) -> String {
    match reply.unwrap_err() {
        ClientError::Server(error) => error.code,
        other => panic!("{other}"),
    }
}

#[test]
fn shell_switcher_uses_foreign_identifiers_and_falls_back_when_its_owner_leaves() {
    let mut h = Harness::new();
    let mut apps = Client::new(&mut h.owner.server);
    let a = apps.window(&mut h.owner.server, (100, 80));
    let b = apps.window(&mut h.owner.server, (100, 80));
    let c = apps.window(&mut h.owner.server, (100, 80));
    h.owner.policy.reconcile_windows(&mut h.owner.server, true);
    for window in [&a, &b, &c] {
        commands::execute(&mut h.owner.server, Command::Focus(window.id.clone()));
        h.owner
            .policy
            .dispatch_shortcuts(&mut h.owner.server)
            .unwrap();
    }
    let identifiers = [&a, &b, &c].map(|window| {
        h.owner
            .server
            .window(&window.id)
            .unwrap()
            .foreign_identifier()
            .unwrap()
    });
    let shell = ControlClient::connect(&h.path).unwrap();
    let other = ControlClient::connect(&h.path).unwrap();
    let (shell, enabled) = h.call(shell, "switcher.set_presenter", json!({"enabled":true}));
    assert_eq!(enabled.unwrap(), json!({"enabled":true}));
    let (other, occupied) = h.call(other, "switcher.set_presenter", json!({"enabled":true}));
    assert_eq!(error(occupied), "busy");

    h.key(56, KeyState::Pressed);
    h.key(15, KeyState::Pressed);
    h.key(15, KeyState::Released);
    let (shell, event) = h.switcher_event(shell);
    let session = event.session.unwrap();
    assert_eq!(
        session.windows,
        [
            identifiers[2].clone(),
            identifiers[1].clone(),
            identifiers[0].clone()
        ]
    );
    assert_eq!(session.selected, identifiers[1]);
    assert_eq!(h.owner.server.keyboard_focus(), Some(&c.id));
    let (_, rejected) = h.call(
        other,
        "switcher.action",
        json!({"session":session.id,"action":"cancel"}),
    );
    assert_eq!(error(rejected), "not_presenter");
    let (shell, rejected) = h.call(
        shell,
        "switcher.action",
        json!({"session":session.id,"action":"confirm","window":"unknown"}),
    );
    assert_eq!(error(rejected), "stale_target");
    let (shell, confirmed) = h.call(
        shell,
        "switcher.action",
        json!({"session":session.id,"action":"confirm","window":identifiers[0]}),
    );
    assert_eq!(confirmed.unwrap(), json!({}));
    assert_eq!(h.owner.server.keyboard_focus(), Some(&a.id));
    let (shell, event) = h.switcher_event(shell);
    assert!(event.session.is_none());
    h.key(56, KeyState::Released);
    assert_eq!(h.owner.server.keyboard_focus(), Some(&a.id));

    h.key(56, KeyState::Pressed);
    h.key(15, KeyState::Pressed);
    h.key(15, KeyState::Released);
    let (shell, event) = h.switcher_event(shell);
    assert_eq!(event.session.unwrap().selected, identifiers[2]);
    let owner = &mut h.owner;
    owner
        .server
        .pointer_motion((550.0, 300.0).into(), InputTime::now());
    assert!(!owner.server.window_switcher_press(0x110));
    drop(shell);
    h.turn();
    assert_eq!(h.owner.server.keyboard_focus(), Some(&a.id));
    assert!(
        h.owner
            .policy
            .pointer_press(&mut h.owner.server, 0x110, InputTime::now())
    );
    h.owner
        .policy
        .dispatch_shortcuts(&mut h.owner.server)
        .unwrap();
    assert_eq!(h.owner.server.keyboard_focus(), Some(&b.id));
    h.key(56, KeyState::Released);

    h.owner.server.enable_session_lock();
    let global = super::spawn::LockGlobal::default();
    let _registry = apps
        .connection
        .display()
        .get_registry(&apps.queue.handle(), global.clone());
    apps.sync(&mut h.owner.server);
    let shell = ControlClient::connect(&h.path).unwrap();
    let (shell, enabled) = h.call(shell, "switcher.set_presenter", json!({"enabled":true}));
    enabled.unwrap();
    h.key(56, KeyState::Pressed);
    h.key(15, KeyState::Pressed);
    h.key(15, KeyState::Released);
    let (shell, event) = h.switcher_event(shell);
    let session = event.session.unwrap();
    let _lock = global
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .lock(&apps.queue.handle(), ());
    apps.sync(&mut h.owner.server);
    assert!(h.owner.server.session_locked());
    h.owner.policy.reconcile_windows(&mut h.owner.server, true);
    let (shell, event) = h.switcher_event(shell);
    assert!(event.session.is_none());
    let (_, reply) = h.call(
        shell,
        "switcher.action",
        json!({"session":session.id,"action":"confirm"}),
    );
    assert_eq!(error(reply), "stale_target");
    assert!(h.owner.server.keyboard_focus().is_none());
}

fn isolated_bus(test: &str, marker: &str) -> bool {
    if std::env::var_os(marker).is_some() {
        return false;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new("dbus-run-session");
    command
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(marker, "1")
        .env("XDG_RUNTIME_DIR", directory.path());
    for name in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
    ] {
        let path = directory.path().join(name);
        std::fs::create_dir(&path).unwrap();
        command.env(name, path);
    }
    assert!(command.status().unwrap().success());
    true
}

#[test]
fn runtime_registration_checks_normalized_occupancy_and_retires_only_its_owners_bindings() {
    let mut h = Harness::new();
    let mut a = ControlClient::connect(&h.path).unwrap();
    let mut b = ControlClient::connect(&h.path).unwrap();
    a = h.check(a, "Super+F", true);
    a = h.check(a, "Super+Space", false);
    b = h.check(b, "Super+space", false);
    let mut reply;
    (a, reply) = h.call(
        a,
        "shortcuts.register",
        json!({"id":"launcher","trigger":"Super+Space"}),
    );
    assert_eq!(
        reply.unwrap(),
        json!({"id":"launcher","trigger":"Super+Space"})
    );
    b = h.check(b, "Super+space", true);
    (b, reply) = h.call(
        b,
        "shortcuts.register",
        json!({"id":"other","trigger":"Super+space"}),
    );
    assert_eq!(error(reply), "shortcut_conflict");
    (a, reply) = h.call(
        a,
        "shortcuts.register",
        json!({"id":"launcher","trigger":"Super+F12"}),
    );
    assert_eq!(error(reply), "duplicate_shortcut");
    (b, reply) = h.call(b, "shortcuts.unregister", json!({"id":"launcher"}));
    assert_eq!(error(reply), "not_found");
    for params in [
        json!({"id":"","trigger":"Super+F12"}),
        json!({"id":"a","trigger":"Super+Unknown"}),
        json!({"id":"a","trigger":"Super+F12","extra":true}),
    ] {
        (b, reply) = h.call(b, "shortcuts.register", params);
        assert_eq!(error(reply), "invalid_params");
    }
    drop(a);
    // The losing client can register after the owner's actual socket disconnect.
    for _ in 0..3 {
        h.turn();
    }
    b = h.check(b, "Super+Space", false);
    (b, reply) = h.call(
        b,
        "shortcuts.register",
        json!({"id":"launcher","trigger":"Super+Space"}),
    );
    reply.unwrap();
    (b, reply) = h.call(b, "shortcuts.unregister", json!({"id":"launcher"}));
    reply.unwrap();
    let _ = h.check(b, "Super+Space", false);
}

#[test]
fn physical_shortcuts_pair_events_across_focus_changes_and_configuration_revocation_without_stealing_text()
 {
    let mut h = Harness::new();
    let mut client = Client::new(&mut h.owner.server);
    let a = client.window(&mut h.owner.server, (120, 80));
    let b = client.window(&mut h.owner.server, (120, 80));
    h.owner.policy.reconcile_windows(&mut h.owner.server, true);
    h.owner.server.set_keyboard_focus(Some(&a.id));
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut h.owner.server);
    let mut control = ControlClient::connect(&h.path).unwrap();
    let reply;
    (control, reply) = h.call(
        control,
        "shortcuts.register",
        json!({"id":"launcher","trigger":"Super+Space"}),
    );
    reply.unwrap();
    h.key(125, KeyState::Pressed);
    h.key(57, KeyState::Pressed);
    let first;
    (control, first) = h.event(control);
    assert!(matches!(first,ShortcutEvent::Activated{id,..} if id=="launcher"));
    h.owner.server.set_keyboard_focus(Some(&b.id));
    h.key(57, KeyState::Released);
    h.key(125, KeyState::Released);
    let second;
    (control, second) = h.event(control);
    assert!(matches!(second,ShortcutEvent::Deactivated{id,..} if id=="launcher"));
    client.sync(&mut h.owner.server);
    assert!(!keys.lock().unwrap().iter().any(|(code, _)| *code == 57));
    h.key(36, KeyState::Pressed);
    h.key(36, KeyState::Released);
    client.sync(&mut h.owner.server);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 36)
            .count(),
        2
    );
    h.key(125, KeyState::Pressed);
    h.key(57, KeyState::Pressed);
    (control, _) = h.event(control);
    let replacement = Settings::parse(
        std::path::Path::new("reload.kdl"),
        r#"bindings { bind "Super+Space" { app.spawn "test-app"; } }"#,
    )
    .unwrap();
    assert!(
        h.owner
            .policy
            .offer_configuration(&mut h.owner.server, replacement)
            .unwrap()
    );
    h.turn();
    let deactivated;
    (control, deactivated) = h.event(control);
    assert!(matches!(deactivated, ShortcutEvent::Deactivated { .. }));
    let revoked;
    (control, revoked) = h.event(control);
    assert_eq!(
        revoked,
        ShortcutEvent::Revoked {
            id: "launcher".into(),
            reason: "configuration_conflict".into()
        }
    );
    h.key(57, KeyState::Released);
    h.key(125, KeyState::Released);
    client.sync(&mut h.owner.server);
    assert!(!keys.lock().unwrap().iter().any(|(code, _)| *code == 57));
    let _ = h.check(control, "Super+Space", true);
}

#[test]
#[ignore = "requires dbus-run-session; uses an isolated bus"]
fn portal_backend_shares_occupancy_with_ipc_pairs_signals_and_cleans_up_sessions() {
    const TEST: &str = "policy::tests::global_shortcuts::portal_backend_shares_occupancy_with_ipc_pairs_signals_and_cleans_up_sessions";
    if isolated_bus(TEST, "AFAR_PORTAL_TEST_CHILD") {
        return;
    }

    use std::collections::HashMap;
    use zbus::{
        blocking::{Connection as Bus, Proxy as BusProxy},
        zvariant::{OwnedObjectPath, OwnedValue, Value as BusValue},
    };
    type Dict = HashMap<String, OwnedValue>;
    let mut h = Harness::new();
    let service = crate::portal::install(
        &h.loop_.handle(),
        h.owner.policy.runtime_shortcuts(),
        h.owner.policy.shortcut_settings(),
        |owner, inhibited| owner.server.set_external_idle_inhibited(inhibited),
    )
    .unwrap();
    let (send, phases) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let bus = Bus::session().unwrap();
        let dbus = zbus::blocking::fdo::DBusProxy::new(&bus).unwrap();
        let name =
            zbus::names::BusName::try_from("org.freedesktop.impl.portal.desktop.afar").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dbus.name_has_owner(name.clone()).unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let proxy = BusProxy::new(
            &bus,
            "org.freedesktop.impl.portal.desktop.afar",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.impl.portal.GlobalShortcuts",
        )
        .unwrap();
        assert_eq!(proxy.get_property::<u32>("version").unwrap(), 1);
        let mut activated = proxy.receive_signal("Activated").unwrap();
        let mut deactivated = proxy.receive_signal("Deactivated").unwrap();
        let path =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/test").unwrap();
        let create = |path: &OwnedObjectPath, token: &str| {
            let request = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/{token}"
            ))
            .unwrap();
            let result: (u32, Dict) = proxy
                .call(
                    "CreateSession",
                    &(request, path, "org.example.Launcher", Dict::new()),
                )
                .unwrap();
            assert_eq!(result.0, 0);
        };
        let bind = |path: &OwnedObjectPath, token: &str| {
            let request = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/{token}"
            ))
            .unwrap();
            let shortcuts = vec![(
                "launcher",
                HashMap::from([
                    ("description", BusValue::from("Open launcher")),
                    ("preferred_trigger", BusValue::from("LOGO+space")),
                ]),
            )];
            let result: (u32, Dict) = proxy
                .call(
                    "BindShortcuts",
                    &(request, path, shortcuts, "", Dict::new()),
                )
                .unwrap();
            assert_eq!(result.0, 0);
            let bound: Vec<(String, Dict)> = result
                .1
                .get("shortcuts")
                .unwrap()
                .try_clone()
                .unwrap()
                .try_into()
                .unwrap();
            assert_eq!(bound.len(), 1);
        };
        create(&path, "create");
        bind(&path, "bind");
        send.send("bound").unwrap();
        let event = activated.next().unwrap();
        let (session, id, _, _): (OwnedObjectPath, String, u64, Dict) =
            event.body().deserialize().unwrap();
        assert_eq!(session, path);
        assert_eq!(id, "launcher");
        send.send("activated").unwrap();
        let event = deactivated.next().unwrap();
        let (_, id, _, _): (OwnedObjectPath, String, u64, Dict) =
            event.body().deserialize().unwrap();
        assert_eq!(id, "launcher");
        let session = BusProxy::new(
            &bus,
            "org.freedesktop.impl.portal.desktop.afar",
            path.as_str(),
            "org.freedesktop.impl.portal.Session",
        )
        .unwrap();
        let _: () = session.call("Close", &()).unwrap();
        send.send("closed").unwrap();
        wait.recv().unwrap();
        let path = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/reconnected")
            .unwrap();
        create(&path, "recreate");
        bind(&path, "rebind");
        send.send("rebound").unwrap();
        wait.recv().unwrap();
    });
    let until = |h: &mut Harness, expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Ok(phase) = phases.try_recv() {
                assert_eq!(phase, expected);
                break;
            }
            assert!(Instant::now() < deadline, "portal phase {expected} stalled");
            h.turn();
        }
    };
    until(&mut h, "bound");
    let mut query = ControlClient::connect(&h.path).unwrap();
    query = h.check(query, "Super+Space", true);
    let (q, reply) = h.call(
        query,
        "shortcuts.register",
        json!({"id":"ipc","trigger":"Super+Space"}),
    );
    query = q;
    assert_eq!(error(reply), "shortcut_conflict");
    h.key(125, KeyState::Pressed);
    h.key(57, KeyState::Pressed);
    until(&mut h, "activated");
    h.key(57, KeyState::Released);
    h.key(125, KeyState::Released);
    until(&mut h, "closed");
    query = h.check(query, "Super+Space", false);
    resume.send(()).unwrap();
    until(&mut h, "rebound");
    query = h.check(query, "Super+Space", true);
    resume.send(()).unwrap();
    worker.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (q, reply) = h.call(query, "shortcuts.check", json!({"trigger":"Super+Space"}));
        query = q;
        if reply.unwrap()["occupied"] == false {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "portal caller disconnect retained its shortcuts"
        );
    }
    drop(service);
}

#[test]
fn inhibition_inactive_input_and_session_lock_suppress_runtime_shortcuts_but_keep_reservations() {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
    };
    let mut h = Harness::new();
    h.owner.server.enable_session_lock();
    let mut client = Client::new(&mut h.owner.server);
    let window = client.window(&mut h.owner.server, (120, 80));
    h.owner.policy.reconcile_windows(&mut h.owner.server, true);
    let mut raw = BufReader::new(UnixStream::connect(&h.path).unwrap());
    raw.get_mut().write_all(b"{\"v\":1,\"id\":\"register\",\"method\":\"shortcuts.register\",\"params\":{\"id\":\"launcher\",\"trigger\":\"Super+Space\"}}\n").unwrap();
    for _ in 0..5 {
        h.turn();
    }
    let mut reply = String::new();
    raw.read_line(&mut reply).unwrap();
    assert_eq!(reply.parse::<Value>().unwrap()["result"]["id"], "launcher");
    let inhibited = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut h.owner.server);
    for state in [KeyState::Pressed, KeyState::Released] {
        h.key(125, state);
        h.key(57, state);
    }
    inhibited.destroy();
    client.sync(&mut h.owner.server);
    h.owner.server.set_input_active(false);
    for state in [KeyState::Pressed, KeyState::Released] {
        h.key(125, state);
        h.key(57, state);
    }
    h.owner.server.set_input_active(true);
    let global = super::spawn::LockGlobal::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(&mut h.owner.server);
    let _lock = global
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .lock(&client.queue.handle(), ());
    client.sync(&mut h.owner.server);
    assert!(h.owner.server.session_locked());
    for state in [KeyState::Pressed, KeyState::Released] {
        h.key(125, state);
        h.key(57, state);
    }
    for _ in 0..5 {
        h.turn();
    }
    let mut fds = [PollFd::new(raw.get_ref(), PollFlags::IN)];
    assert_eq!(
        poll(&mut fds, Some(&Timespec::default())).unwrap(),
        0,
        "blocked runtime shortcut emitted an event"
    );
    let query = ControlClient::connect(&h.path).unwrap();
    let _ = h.check(query, "Super+Space", true);
}

#[test]
#[ignore = "requires dbus-run-session and /usr/libexec/xdg-desktop-portal; uses an isolated bus"]
fn standard_portal_frontend_delivers_shortcuts_and_releases_client_sessions() {
    const TEST: &str = "policy::tests::global_shortcuts::standard_portal_frontend_delivers_shortcuts_and_releases_client_sessions";
    if isolated_bus(TEST, "AFAR_PORTAL_FRONTEND_CHILD") {
        return;
    }

    use std::collections::HashMap;
    use zbus::{
        blocking::{Connection as Bus, Proxy as BusProxy},
        zvariant::{OwnedObjectPath, OwnedValue, Value as BusValue},
    };
    type Dict = HashMap<String, OwnedValue>;
    struct Process(std::process::Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn request(bus: &Bus, token: &str, call: impl FnOnce() -> OwnedObjectPath) -> Dict {
        let sender = bus
            .unique_name()
            .unwrap()
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let request = BusProxy::new(
            bus,
            "org.freedesktop.portal.Desktop",
            path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .unwrap();
        let mut response = request.receive_signal("Response").unwrap();
        assert_eq!(call().as_str(), path);
        let (code, results): (u32, Dict) = response.next().unwrap().body().deserialize().unwrap();
        assert_eq!(code, 0);
        results
    }
    let mut h = Harness::new();
    let service = crate::portal::install(
        &h.loop_.handle(),
        h.owner.policy.runtime_shortcuts(),
        h.owner.policy.shortcut_settings(),
        |owner, inhibited| owner.server.set_external_idle_inhibited(inhibited),
    )
    .unwrap();
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data")
        .canonicalize()
        .unwrap();
    let config = h._directory.path().join("config");
    std::fs::create_dir_all(config.join("xdg-desktop-portal")).unwrap();
    std::fs::copy(
        data.join("afar-portals.conf"),
        config.join("xdg-desktop-portal/afar-portals.conf"),
    )
    .unwrap();
    let data_home = h._directory.path().join("data");
    std::fs::create_dir_all(data_home.join("applications")).unwrap();
    std::fs::write(
        data_home.join("applications/org.example.AfarShortcutTest.desktop"),
        "[Desktop Entry]\nType=Application\nName=Afar Shortcut Test\nExec=/usr/bin/true\n",
    )
    .unwrap();
    let log = h._directory.path().join("portal.log");
    let (send, phases) = mpsc::channel();
    let (daemon_send, daemon_recv) = mpsc::channel();
    let worker = thread::spawn(move || {
        let bus = Bus::session().unwrap();
        let dbus = zbus::blocking::fdo::DBusProxy::new(&bus).unwrap();
        let wait_name = |name: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !dbus.name_has_owner(name.try_into().unwrap()).unwrap() {
                assert!(
                    Instant::now() < deadline,
                    "portal startup: {}",
                    std::fs::read_to_string(&log).unwrap_or_default()
                );
                thread::sleep(Duration::from_millis(2));
            }
        };
        wait_name("org.freedesktop.impl.portal.desktop.afar");
        let daemon = std::process::Command::new("/usr/libexec/xdg-desktop-portal")
            .env("XDG_DESKTOP_PORTAL_DIR", &data)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_DATA_HOME", &data_home)
            .env("XDG_CURRENT_DESKTOP", "Afar")
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        assert!(daemon_send.send(Process(daemon)).is_ok());
        wait_name("org.freedesktop.portal.Desktop");
        let registry = BusProxy::new(
            &bus,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.host.portal.Registry",
        )
        .unwrap();
        let _: () = registry
            .call("Register", &("org.example.AfarShortcutTest", Dict::new()))
            .unwrap();
        let proxy = BusProxy::new(
            &bus,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.GlobalShortcuts",
        )
        .unwrap();
        let create = HashMap::from([
            ("handle_token", BusValue::from("create")),
            ("session_handle_token", BusValue::from("launcher")),
        ]);
        let result = request(&bus, "create", || {
            proxy.call("CreateSession", &(create,)).unwrap()
        });
        let path = OwnedObjectPath::try_from(
            String::try_from(result.get("session_handle").unwrap().try_clone().unwrap()).unwrap(),
        )
        .unwrap();
        let mut activated = proxy.receive_signal("Activated").unwrap();
        let mut deactivated = proxy.receive_signal("Deactivated").unwrap();
        let shortcuts = vec![(
            "launcher",
            HashMap::from([
                ("description", BusValue::from("Open launcher")),
                ("preferred_trigger", BusValue::from("LOGO+F12")),
            ]),
        )];
        let result = request(&bus, "bind", || {
            proxy
                .call(
                    "BindShortcuts",
                    &(
                        &path,
                        shortcuts,
                        "",
                        HashMap::from([("handle_token", BusValue::from("bind"))]),
                    ),
                )
                .unwrap()
        });
        let bound: Vec<(String, Dict)> = result
            .get("shortcuts")
            .unwrap()
            .try_clone()
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(bound.len(), 1);
        send.send("bound").unwrap();
        let (session, id, _, _): (OwnedObjectPath, String, u64, Dict) =
            activated.next().unwrap().body().deserialize().unwrap();
        assert_eq!(session, path);
        assert_eq!(id, "launcher");
        send.send("activated").unwrap();
        let (_, id, _, _): (OwnedObjectPath, String, u64, Dict) =
            deactivated.next().unwrap().body().deserialize().unwrap();
        assert_eq!(id, "launcher");
    });
    let wait = |h: &mut Harness, expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Ok(phase) = phases.try_recv() {
                assert_eq!(phase, expected);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "standard portal phase {expected} stalled"
            );
            h.turn();
        }
    };
    wait(&mut h, "bound");
    let _daemon = daemon_recv.recv().unwrap();
    let query = ControlClient::connect(&h.path).unwrap();
    let mut query = h.check(query, "Super+F12", true);
    h.key(125, KeyState::Pressed);
    h.key(88, KeyState::Pressed);
    wait(&mut h, "activated");
    h.key(88, KeyState::Released);
    h.key(125, KeyState::Released);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "standard portal release stalled");
        h.turn();
    }
    worker.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (q, reply) = h.call(query, "shortcuts.check", json!({"trigger":"Super+F12"}));
        query = q;
        if reply.unwrap()["occupied"] == false {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "standard portal client exit retained a binding"
        );
    }
    drop(service);
}

#[test]
fn an_owner_cannot_exceed_its_runtime_binding_budget_or_displace_accepted_shortcuts() {
    let mut h = Harness::new();
    let mut client = ControlClient::connect(&h.path).unwrap();
    for index in 0..64 {
        let trigger = if index < 35 {
            format!("Ctrl+Alt+F{}", index + 1)
        } else {
            format!("Ctrl+Super+F{}", index - 34)
        };
        let (next, reply) = h.call(
            client,
            "shortcuts.register",
            json!({"id":format!("action-{index}"),"trigger":trigger}),
        );
        client = next;
        reply.unwrap();
    }
    let (client, reply) = h.call(
        client,
        "shortcuts.register",
        json!({"id":"overflow","trigger":"Ctrl+Super+F30"}),
    );
    assert_eq!(error(reply), "resource_limit");
    let client = h.check(client, "Ctrl+Super+F30", false);
    let _ = h.check(client, "Ctrl+Alt+F1", true);
}

#[test]
#[ignore = "requires dbus-run-session; uses an isolated bus"]
fn settings_portal_reads_appearance_and_emits_setting_changed_on_live_reload() {
    const TEST: &str = "policy::tests::global_shortcuts::settings_portal_reads_appearance_and_emits_setting_changed_on_live_reload";
    if isolated_bus(TEST, "AFAR_PORTAL_SETTINGS_TEST_CHILD") {
        return;
    }

    use std::collections::HashMap;
    use zbus::{
        blocking::{Connection as Bus, Proxy as BusProxy},
        zvariant::OwnedValue,
    };

    let mut h = Harness::new();
    let service = crate::portal::install(
        &h.loop_.handle(),
        h.owner.policy.runtime_shortcuts(),
        h.owner.policy.shortcut_settings(),
        |owner, inhibited| owner.server.set_external_idle_inhibited(inhibited),
    )
    .unwrap();
    let (phase_tx, phase_rx) = mpsc::channel();
    let (reload_tx, reload_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let bus = Bus::session().unwrap();
        let dbus = zbus::blocking::fdo::DBusProxy::new(&bus).unwrap();
        let name =
            zbus::names::BusName::try_from("org.freedesktop.impl.portal.desktop.afar").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dbus.name_has_owner(name.clone()).unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let proxy = BusProxy::new(
            &bus,
            "org.freedesktop.impl.portal.desktop.afar",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.impl.portal.Settings",
        )
        .unwrap();
        assert_eq!(proxy.get_property::<u32>("version").unwrap(), 1);
        let mut changed = proxy.receive_signal("SettingChanged").unwrap();

        let all: HashMap<String, HashMap<String, OwnedValue>> = proxy
            .call("ReadAll", &(vec!["org.freedesktop.*"],))
            .unwrap();
        let appearance = &all["org.freedesktop.appearance"];
        assert_eq!(u32::try_from(&appearance["color-scheme"]).unwrap(), 1);
        assert_eq!(u32::try_from(&appearance["contrast"]).unwrap(), 0);
        assert_eq!(u32::try_from(&appearance["reduced-motion"]).unwrap(), 0);

        let err = proxy
            .call::<_, _, OwnedValue>("Read", &("org.freedesktop.appearance", "missing"))
            .unwrap_err();
        assert!(
            err.to_string().contains("org.freedesktop.portal.Error.NotFound"),
            "unexpected error: {err}"
        );

        phase_tx.send("ready").unwrap();
        reload_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let mut seen = HashMap::new();
        while seen.len() < 4 {
            let signal = changed.next().unwrap();
            let (ns, key, value): (String, String, OwnedValue) =
                signal.body().deserialize().unwrap();
            assert_eq!(ns, "org.freedesktop.appearance");
            seen.insert(key, value);
        }
        assert_eq!(u32::try_from(&seen["color-scheme"]).unwrap(), 2);
        assert_eq!(u32::try_from(&seen["contrast"]).unwrap(), 1);
        assert_eq!(u32::try_from(&seen["reduced-motion"]).unwrap(), 1);
        let (r, g, b): (f64, f64, f64) = seen["accent-color"].try_clone().unwrap().try_into().unwrap();
        assert!((r - (0x22 as f64 / 255.0)).abs() < 1e-6);
        assert!((g - (0x88 as f64 / 255.0)).abs() < 1e-6);
        assert!((b - (0xee as f64 / 255.0)).abs() < 1e-6);

        let updated: OwnedValue = proxy
            .call("Read", &("org.freedesktop.appearance", "color-scheme"))
            .unwrap();
        assert_eq!(u32::try_from(&updated).unwrap(), 2);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if phase_rx.try_recv().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "settings portal readiness stalled");
        h.turn();
    }

    let next = Settings::parse(
        std::path::Path::new("settings-portal.kdl"),
        r##"
        animations {
            enabled #false
        }
        appearance {
            color-scheme "light"
            accent-color "#2288ee"
            contrast "high"
        }
        "##,
    )
    .unwrap();
    assert!(
        h.owner
            .policy
            .offer_configuration(&mut h.owner.server, next)
            .unwrap()
    );
    reload_tx.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "settings portal worker stalled");
        h.turn();
    }
    worker.join().unwrap();
    drop(service);
}

#[test]
#[ignore = "requires dbus-run-session; uses an isolated bus"]
fn inhibit_portal_suppresses_idle_releases_on_close_and_disconnect_and_monitors_lock() {
    const TEST: &str = "policy::tests::global_shortcuts::inhibit_portal_suppresses_idle_releases_on_close_and_disconnect_and_monitors_lock";
    if isolated_bus(TEST, "AFAR_PORTAL_INHIBIT_TEST_CHILD") {
        return;
    }

    use std::collections::HashMap;
    use zbus::{
        blocking::{Connection as Bus, Proxy as BusProxy},
        zvariant::{OwnedObjectPath, OwnedValue, Value as BusValue},
    };
    type Dict = HashMap<String, OwnedValue>;

    let mut h = Harness::new();
    let service = crate::portal::install(
        &h.loop_.handle(),
        h.owner.policy.runtime_shortcuts(),
        h.owner.policy.shortcut_settings(),
        |owner, inhibited| owner.server.set_external_idle_inhibited(inhibited),
    )
    .unwrap();
    let (phase_tx, phase_rx) = mpsc::channel();
    let (step_tx, step_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let bus = Bus::session().unwrap();
        let dbus = zbus::blocking::fdo::DBusProxy::new(&bus).unwrap();
        let name =
            zbus::names::BusName::try_from("org.freedesktop.impl.portal.desktop.afar").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dbus.name_has_owner(name.clone()).unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let proxy = BusProxy::new(
            &bus,
            "org.freedesktop.impl.portal.desktop.afar",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.impl.portal.Inhibit",
        )
        .unwrap();

        // 1. Unsupported non-idle flags are rejected honestly.
        assert!(
            proxy
                .call::<_, _, ()>(
                    "Inhibit",
                    &(
                        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bad")
                            .unwrap(),
                        "org.example.App",
                        "",
                        1_u32,
                        Dict::new(),
                    ),
                )
                .is_err()
        );

        // 2. Idle inhibition activates external idle inhibition in WaylandServer.
        let req1 =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inhibit1").unwrap();
        let mut opts = Dict::new();
        opts.insert(
            "reason".into(),
            BusValue::from("Video playback").try_to_owned().unwrap(),
        );
        proxy
            .call::<_, _, ()>("Inhibit", &(&req1, "org.example.Player", "", 8_u32, opts))
            .unwrap();
        phase_tx.send("inhibited").unwrap();
        step_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // 3. Second connection adds overlapping inhibition; closing req1 keeps idle inhibited.
        let bus2 = Bus::session().unwrap();
        let proxy2 = BusProxy::new(
            &bus2,
            "org.freedesktop.impl.portal.desktop.afar",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.impl.portal.Inhibit",
        )
        .unwrap();
        let req2 =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inhibit2").unwrap();
        proxy2
            .call::<_, _, ()>("Inhibit", &(&req2, "org.example.Meet", "", 12_u32, Dict::new()))
            .unwrap();

        let req1_proxy = BusProxy::new(
            &bus,
            "org.freedesktop.impl.portal.desktop.afar",
            req1.as_str(),
            "org.freedesktop.impl.portal.Request",
        )
        .unwrap();
        req1_proxy.call::<_, _, ()>("Close", &()).unwrap();
        phase_tx.send("still_inhibited").unwrap();
        step_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // 4. Dropping bus2 releases the remaining inhibitor automatically via NameOwnerChanged.
        drop(proxy2);
        drop(bus2);
        phase_tx.send("released").unwrap();
        step_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        // 5. CreateMonitor emits initial unlocked state and then screensaver-active=true on lock.
        let mut state_signals = proxy.receive_signal("StateChanged").unwrap();
        let mon_req =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/mon1").unwrap();
        let mon_sess =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/mon1").unwrap();
        let code: u32 = proxy
            .call("CreateMonitor", &(&mon_req, &mon_sess, "org.example.App", ""))
            .unwrap();
        assert_eq!(code, 0);
        let first = state_signals.next().unwrap();
        let (path, state): (OwnedObjectPath, Dict) = first.body().deserialize().unwrap();
        assert_eq!(path, mon_sess);
        assert_eq!(bool::try_from(&state["screensaver-active"]).unwrap(), false);
        assert_eq!(u32::try_from(&state["session-state"]).unwrap(), 1);
        proxy
            .call::<_, _, ()>("QueryEndResponse", &(&mon_sess,))
            .unwrap();

        phase_tx.send("monitor_ready").unwrap();
        step_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let locked_sig = state_signals.next().unwrap();
        let (path, state): (OwnedObjectPath, Dict) = locked_sig.body().deserialize().unwrap();
        assert_eq!(path, mon_sess);
        assert_eq!(bool::try_from(&state["screensaver-active"]).unwrap(), true);
        assert_eq!(u32::try_from(&state["session-state"]).unwrap(), 1);

        let sess_proxy = BusProxy::new(
            &bus,
            "org.freedesktop.impl.portal.desktop.afar",
            mon_sess.as_str(),
            "org.freedesktop.impl.portal.Session",
        )
        .unwrap();
        sess_proxy.call::<_, _, ()>("Close", &()).unwrap();
    });

    let wait_phase = |h: &mut Harness, expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(phase) = phase_rx.try_recv() {
                assert_eq!(phase, expected);
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {expected}");
            h.turn();
        }
    };

    wait_phase(&mut h, "inhibited");
    assert!(h.owner.server.idle_inhibited());
    step_tx.send(()).unwrap();

    wait_phase(&mut h, "still_inhibited");
    assert!(h.owner.server.idle_inhibited());
    step_tx.send(()).unwrap();

    wait_phase(&mut h, "released");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.owner.server.idle_inhibited() {
        assert!(Instant::now() < deadline, "disconnect did not clear idle inhibition");
        h.turn();
    }
    step_tx.send(()).unwrap();

    wait_phase(&mut h, "monitor_ready");
    h.owner.server.enable_session_lock();
    let mut apps = Client::new(&mut h.owner.server);
    let global = super::spawn::LockGlobal::default();
    let _registry = apps
        .connection
        .display()
        .get_registry(&apps.queue.handle(), global.clone());
    apps.sync(&mut h.owner.server);
    let _lock = global
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .lock(&apps.queue.handle(), ());
    apps.sync(&mut h.owner.server);
    assert!(h.owner.server.session_locked());
    h.owner.policy.reconcile_windows(&mut h.owner.server, true);
    step_tx.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "inhibit portal worker stalled");
        h.turn();
    }
    worker.join().unwrap();
    drop(service);
}

#[derive(Default)]
struct HyprShortcutGlobal {
    manager: Option<
        afar_protocols::hyprland_global_shortcuts::client::hyprland_global_shortcuts_manager_v1::HyprlandGlobalShortcutsManagerV1,
    >,
}
type SharedHyprShortcutGlobal = std::sync::Arc<std::sync::Mutex<HyprShortcutGlobal>>;
type HyprShortcutEvents = std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>;

wayland_client::delegate_noop!(
    super::Probe:
    afar_protocols::hyprland_global_shortcuts::client::hyprland_global_shortcuts_manager_v1::HyprlandGlobalShortcutsManagerV1
);

impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, SharedHyprShortcutGlobal>
    for super::Probe
{
    fn event(
        _: &mut Self,
        registry: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        data: &SharedHyprShortcutGlobal,
        _: &wayland_client::Connection,
        queue: &wayland_client::QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "hyprland_global_shortcuts_manager_v1"
        {
            assert_eq!(version, 1);
            data.lock().unwrap().manager = Some(registry.bind(name, 1, queue, ()));
        }
    }
}

impl
    wayland_client::Dispatch<
        afar_protocols::hyprland_global_shortcuts::client::hyprland_global_shortcut_v1::HyprlandGlobalShortcutV1,
        HyprShortcutEvents,
    > for super::Probe
{
    fn event(
        _: &mut Self,
        _: &afar_protocols::hyprland_global_shortcuts::client::hyprland_global_shortcut_v1::HyprlandGlobalShortcutV1,
        event: afar_protocols::hyprland_global_shortcuts::client::hyprland_global_shortcut_v1::Event,
        log: &HyprShortcutEvents,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        use afar_protocols::hyprland_global_shortcuts::client::hyprland_global_shortcut_v1::Event;
        match event {
            Event::Pressed { .. } => log.lock().unwrap().push("pressed"),
            Event::Released { .. } => log.lock().unwrap().push("released"),
            _ => {}
        }
    }
}

#[test]
fn hyprland_global_shortcuts_binds_triggers_and_kdl_actions_with_paired_press_release() {
    let mut server = WaylandServer::new().unwrap();
    let cfg = Settings::parse(
        std::path::Path::new("hypr-shortcuts.kdl"),
        r#"
bindings {
    bind "Super+Alt+Y" { shortcut.trigger app-id="org.example.Pot" id="ocr"; }
}
"#,
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, cfg).unwrap();
    output(&mut server, (800, 600), 1.);

    let mut client = Client::new(&mut server);
    let global = SharedHyprShortcutGlobal::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(&mut server);
    let mgr = global.lock().unwrap().manager.clone().unwrap();

    // 1. Automatic trigger_description binding (XDG syntax CTRL+ALT+T -> Ctrl+Alt+T).
    let auto_log = HyprShortcutEvents::default();
    let auto_sc = mgr.register_shortcut(
        "translate".into(),
        "org.example.Pot".into(),
        "Translate selection".into(),
        "CTRL+ALT+T".into(),
        &client.queue.handle(),
        auto_log.clone(),
    );
    // 2. Explicit KDL shortcut.trigger binding with empty trigger_description.
    let kdl_log = HyprShortcutEvents::default();
    let kdl_sc = mgr.register_shortcut(
        "ocr".into(),
        "org.example.Pot".into(),
        "OCR region".into(),
        "".into(),
        &client.queue.handle(),
        kdl_log.clone(),
    );
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);

    // Press and release Ctrl+Alt+T (evdev 29=LCtrl, 56=LAlt, 20=T).
    key(&mut server, &mut policy, 29, KeyState::Pressed);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    key(&mut server, &mut policy, 20, KeyState::Pressed);
    client.sync(&mut server);
    assert_eq!(*auto_log.lock().unwrap(), ["pressed"]);

    key(&mut server, &mut policy, 20, KeyState::Released);
    key(&mut server, &mut policy, 56, KeyState::Released);
    key(&mut server, &mut policy, 29, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(*auto_log.lock().unwrap(), ["pressed", "released"]);

    // Press and release Super+Alt+Y (evdev 125=LSuper, 56=LAlt, 21=Y).
    key(&mut server, &mut policy, 125, KeyState::Pressed);
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    key(&mut server, &mut policy, 21, KeyState::Pressed);
    client.sync(&mut server);
    assert_eq!(*kdl_log.lock().unwrap(), ["pressed"]);

    key(&mut server, &mut policy, 21, KeyState::Released);
    key(&mut server, &mut policy, 56, KeyState::Released);
    key(&mut server, &mut policy, 125, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(*kdl_log.lock().unwrap(), ["pressed", "released"]);

    // Destroying shortcuts frees their bindings cleanly.
    auto_sc.destroy();
    kdl_sc.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(policy.runtime_shortcuts().borrow().is_empty());
}
