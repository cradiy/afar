use std::os::{
    fd::AsFd,
    unix::net::{UnixListener, UnixStream},
};
use std::sync::{Arc, Mutex};

use afar_protocols::hyprland_global_shortcuts::client::{
    hyprland_global_shortcut_v1::{self as shortcut, HyprlandGlobalShortcutV1},
    hyprland_global_shortcuts_manager_v1::{self as manager, HyprlandGlobalShortcutsManagerV1},
};
use wayland_client::protocol::wl_registry;
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;

use super::*;
use crate::wayland::WaylandGlobalShortcutEvent;

#[derive(Default)]
struct ShortcutRegistry {
    manager: Option<HyprlandGlobalShortcutsManagerV1>,
    sec_manager: Option<WpSecurityContextManagerV1>,
    interfaces: Vec<String>,
}

type SharedShortcutRegistry = Arc<Mutex<ShortcutRegistry>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortcutSignal {
    Pressed(u64),
    Released(u64),
}

type SignalLog = Arc<Mutex<Vec<ShortcutSignal>>>;

delegate_noop!(Probe: HyprlandGlobalShortcutsManagerV1);

impl Dispatch<wl_registry::WlRegistry, SharedShortcutRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedShortcutRegistry,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut reg = data.lock().unwrap();
            reg.interfaces.push(interface.clone());
            if interface == "hyprland_global_shortcuts_manager_v1" {
                assert_eq!(version, 1);
                reg.manager = Some(registry.bind(name, 1, queue, ()));
            } else if interface == "wp_security_context_manager_v1" {
                reg.sec_manager = Some(registry.bind(name, 1, queue, ()));
            }
        }
    }
}

impl Dispatch<HyprlandGlobalShortcutV1, SignalLog> for Probe {
    fn event(
        _: &mut Self,
        _: &HyprlandGlobalShortcutV1,
        event: shortcut::Event,
        log: &SignalLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let combine = |hi: u32, lo: u32, nsec: u32| {
            let secs = ((hi as u64) << 32) | (lo as u64);
            secs * 1_000_000_000 + nsec as u64
        };
        match event {
            shortcut::Event::Pressed {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                log.lock()
                    .unwrap()
                    .push(ShortcutSignal::Pressed(combine(tv_sec_hi, tv_sec_lo, tv_nsec)));
            }
            shortcut::Event::Released {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                log.lock()
                    .unwrap()
                    .push(ShortcutSignal::Released(combine(tv_sec_hi, tv_sec_lo, tv_nsec)));
            }
            _ => {}
        }
    }
}

fn bind_shortcuts(client: &mut TestClient, server: &mut WaylandServer) -> SharedShortcutRegistry {
    let reg = SharedShortcutRegistry::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), reg.clone());
    client.sync(server);
    reg
}

#[test]
fn hyprland_global_shortcuts_delivers_signals_enforces_uniqueness_and_hides_from_sandboxes() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let reg = bind_shortcuts(&mut client, &mut server);
    let mgr = reg.lock().unwrap().manager.clone().unwrap();
    let sec_mgr = reg.lock().unwrap().sec_manager.clone().unwrap();

    let log = SignalLog::default();
    let sc = mgr.register_shortcut(
        "translate".into(),
        "org.example.Pot".into(),
        "Translate selection".into(),
        "Super+Alt+T".into(),
        &client.queue.handle(),
        log.clone(),
    );
    // Destroying the manager must leave registered shortcuts valid.
    mgr.destroy();
    client.sync(&mut server);

    let events = server.drain_global_shortcut_events();
    assert_eq!(events.len(), 1);
    let handle = match &events[0] {
        WaylandGlobalShortcutEvent::Registered(info) => {
            assert_eq!(&*info.app_id, "org.example.Pot");
            assert_eq!(&*info.id, "translate");
            assert_eq!(&*info.description, "Translate selection");
            assert_eq!(&*info.trigger_description, "Super+Alt+T");
            info.handle
        }
        other => panic!("unexpected event {other:?}"),
    };

    // High-precision timestamps split across hi/lo/nsec roundtrip faithfully.
    let ts_press = 5_000_000_001_u64 * 1_000_000_000 + 123_456_789;
    let ts_release = ts_press + 42_000_000;
    assert!(server.send_global_shortcut_pressed(handle, ts_press));
    assert!(server.send_global_shortcut_released(handle, ts_release));
    client.sync(&mut server);
    assert_eq!(
        *log.lock().unwrap(),
        [
            ShortcutSignal::Pressed(ts_press),
            ShortcutSignal::Released(ts_release)
        ]
    );

    // A second client attempting duplicate (app_id, id) receives already_taken protocol error.
    let bad = TestClient::connect(&mut server);
    let mut bad = bad;
    let bad_mgr = bind_shortcuts(&mut bad, &mut server)
        .lock()
        .unwrap()
        .manager
        .clone()
        .unwrap();
    let _dup = bad_mgr.register_shortcut(
        "translate".into(),
        "org.example.Pot".into(),
        "Duplicate".into(),
        "".into(),
        &bad.queue.handle(),
        SignalLog::default(),
    );
    bad.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = bad.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(read.read().is_err());
    let err = bad.connection.protocol_error().unwrap();
    assert_eq!(err.object_interface, "hyprland_global_shortcuts_manager_v1");
    assert_eq!(err.code, manager::Error::AlreadyTaken as u32);

    // Destroying the shortcut unregisters it and frees the (app_id, id) pair.
    sc.destroy();
    client.sync(&mut server);
    assert_eq!(
        server.drain_global_shortcut_events(),
        [WaylandGlobalShortcutEvent::Unregistered(handle)]
    );
    assert!(!server.send_global_shortcut_pressed(handle, ts_press));

    // Sandboxed wp_security_context_v1 client must NOT see hyprland_global_shortcuts_manager_v1.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (_close, close_fd) = UnixStream::pair().unwrap();
    let ctx = sec_mgr.create_listener(
        listener.as_fd(),
        close_fd.as_fd(),
        &client.queue.handle(),
        (),
    );
    ctx.set_sandbox_engine("org.example.Sandbox".into());
    ctx.set_app_id("shortcut-sandbox".into());
    ctx.set_instance_id("1".into());
    ctx.commit();
    client.sync(&mut server);

    let socket = UnixStream::connect(&path).unwrap();
    let conn = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
    let mut queue = conn.new_event_queue();
    let sandbox_reg = SharedShortcutRegistry::default();
    conn.display()
        .get_registry(&queue.handle(), sandbox_reg.clone());
    conn.flush().unwrap();
    let mut probe = Probe::default();
    roundtrip(&conn, &mut queue, &mut probe, || {
        server.dispatch().unwrap();
    });
    assert!(
        !sandbox_reg
            .lock()
            .unwrap()
            .interfaces
            .iter()
            .any(|iface| iface == "hyprland_global_shortcuts_manager_v1"),
        "sandboxed clients must not see hyprland_global_shortcuts_manager_v1"
    );
}
