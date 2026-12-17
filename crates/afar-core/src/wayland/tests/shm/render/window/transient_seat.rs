use std::collections::HashMap;
use std::os::{
    fd::AsFd,
    unix::net::{UnixListener, UnixStream},
};
use std::sync::{Arc, Mutex};

use smithay::backend::input::InputTime;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_protocols::ext::{
    session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    transient_seat::v1::client::{
        ext_transient_seat_manager_v1::ExtTransientSeatManagerV1,
        ext_transient_seat_v1::{self, ExtTransientSeatV1},
    },
};
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;

use super::*;

#[derive(Default)]
struct TransientRegistry {
    manager: Option<ExtTransientSeatManagerV1>,
    vptr_manager: Option<ZwlrVirtualPointerManagerV1>,
    vkbd_manager: Option<ZwpVirtualKeyboardManagerV1>,
    sec_manager: Option<WpSecurityContextManagerV1>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    seats: HashMap<u32, u32>,
    removed: Vec<u32>,
    interfaces: Vec<String>,
}

type SharedTransientRegistry = Arc<Mutex<TransientRegistry>>;

#[derive(Default)]
struct TransientSeatEvents {
    ready: Vec<u32>,
    denied: usize,
}

type SharedSeatEvents = Arc<Mutex<TransientSeatEvents>>;

#[derive(Default)]
struct BoundSeatState {
    capabilities: Vec<wl_seat::Capability>,
    names: Vec<String>,
}

type SharedBoundSeat = Arc<Mutex<BoundSeatState>>;

delegate_noop!(Probe: ExtTransientSeatManagerV1);

impl Dispatch<wl_registry::WlRegistry, SharedTransientRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedTransientRegistry,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let mut reg = data.lock().unwrap();
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                reg.interfaces.push(interface.clone());
                match interface.as_str() {
                    "ext_transient_seat_manager_v1" => {
                        assert_eq!(version, 1);
                        reg.manager = Some(registry.bind(name, 1, queue, ()));
                    }
                    "zwlr_virtual_pointer_manager_v1" => {
                        reg.vptr_manager = Some(registry.bind(name, version.min(2), queue, ()));
                    }
                    "zwp_virtual_keyboard_manager_v1" => {
                        reg.vkbd_manager = Some(registry.bind(name, 1, queue, ()));
                    }
                    "wp_security_context_manager_v1" => {
                        reg.sec_manager = Some(registry.bind(name, 1, queue, ()));
                    }
                    "ext_session_lock_manager_v1" => {
                        reg.lock_manager = Some(registry.bind(name, 1, queue, ()));
                    }
                    "wl_seat" => {
                        reg.seats.insert(name, version);
                    }
                    _ => {}
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                reg.seats.remove(&name);
                reg.removed.push(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtTransientSeatV1, SharedSeatEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &ExtTransientSeatV1,
        event: ext_transient_seat_v1::Event,
        data: &SharedSeatEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut events = data.lock().unwrap();
        match event {
            ext_transient_seat_v1::Event::Ready { global_name } => {
                events.ready.push(global_name);
            }
            ext_transient_seat_v1::Event::Denied => {
                events.denied += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, SharedBoundSeat> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        data: &SharedBoundSeat,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut state = data.lock().unwrap();
        match event {
            wl_seat::Event::Capabilities { capabilities } => {
                state.capabilities.push(capabilities.into_result().unwrap());
            }
            wl_seat::Event::Name { name } => {
                state.names.push(name);
            }
            _ => {}
        }
    }
}

#[test]
fn transient_seat_supports_virtual_pointer_and_keyboard_without_disturbing_primary_seat() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (100, 80), 1., (0, 0));
    server.enable_virtual_pointer(|_, _, _| false);
    server.pointer_motion((5., 5.).into(), InputTime::from_millis(1));
    assert_eq!(server.cursor_position(), Some((5., 5.).into()));

    // Application client maps a floating window at (30, 20) size (40, 30) and watches registry.
    let mut app = TestClient::connect(&mut server);
    let app_reg = SharedTransientRegistry::default();
    let app_registry = app
        .connection
        .display()
        .get_registry(&app.queue.handle(), app_reg.clone());
    let app_buf = app.buffer(40, 30, wl_shm::Format::Xrgb8888);
    let win = Native::new(&app);
    win.map(&mut app, &mut server, &app_buf);
    let win_id = win.id(&server, &app);
    let target = server.window(&win_id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (30, 20).into(),
                size: Some((40, 30).into()),
            }]
        })
        .unwrap();
    assert!(server.activate_window(&win_id));
    app.sync(&mut server);

    // Remote desktop controller client creates a transient seat.
    let mut controller = TestClient::connect(&mut server);
    let ctrl_reg = SharedTransientRegistry::default();
    let ctrl_registry = controller
        .connection
        .display()
        .get_registry(&controller.queue.handle(), ctrl_reg.clone());
    controller.sync(&mut server);

    let mgr = ctrl_reg.lock().unwrap().manager.clone().unwrap();
    let vptr_mgr = ctrl_reg.lock().unwrap().vptr_manager.clone().unwrap();
    let vkbd_mgr = ctrl_reg.lock().unwrap().vkbd_manager.clone().unwrap();

    let seat_events = SharedSeatEvents::default();
    let transient = mgr.create(&controller.queue.handle(), seat_events.clone());
    controller.sync(&mut server);
    app.sync(&mut server);

    let global_name = {
        let events = seat_events.lock().unwrap();
        assert_eq!(events.denied, 0);
        assert_eq!(events.ready.len(), 1);
        events.ready[0]
    };

    // Both controller and app see the new wl_seat global; initial capabilities are empty.
    let ctrl_seat_state = SharedBoundSeat::default();
    let ctrl_wl_seat: wl_seat::WlSeat =
        ctrl_registry.bind(global_name, 7, &controller.queue.handle(), ctrl_seat_state.clone());
    let app_seat_state = SharedBoundSeat::default();
    let app_wl_seat: wl_seat::WlSeat =
        app_registry.bind(global_name, 7, &app.queue.handle(), app_seat_state.clone());
    controller.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        *app_seat_state.lock().unwrap().capabilities.last().unwrap(),
        wl_seat::Capability::empty()
    );

    // Attaching a virtual pointer adds Pointer capability and delivers clicks to the window
    // without moving the primary physical seat cursor.
    let vptr = vptr_mgr.create_virtual_pointer(
        Some(&ctrl_wl_seat),
        &controller.queue.handle(),
        (),
    );
    controller.sync(&mut server);
    app.sync(&mut server);
    assert!(
        app_seat_state
            .lock()
            .unwrap()
            .capabilities
            .last()
            .unwrap()
            .contains(wl_seat::Capability::Pointer)
    );

    let app_ptr_events = pointer::Events::default();
    let _app_ptr = app_wl_seat.get_pointer(&app.queue.handle(), app_ptr_events.clone());
    app.sync(&mut server);

    vptr.motion_absolute(10, 45, 35, 100, 80);
    vptr.button(11, 0x110, wl_pointer::ButtonState::Pressed);
    vptr.frame();
    vptr.button(12, 0x110, wl_pointer::ButtonState::Released);
    vptr.frame();
    controller.sync(&mut server);
    app.sync(&mut server);

    assert_eq!(
        server.cursor_position(),
        Some((5., 5.).into()),
        "transient virtual pointer must not move the primary seat cursor"
    );
    assert!(
        pointer::take(&app_ptr_events)
            .iter()
            .any(|ev| matches!(ev, pointer::Event::Button(0x110, wl_pointer::ButtonState::Pressed, _)))
    );

    // Attaching a virtual keyboard and sending its keymap adds Keyboard capability
    // and delivers keys to the focused surface without disturbing the primary seat.
    let vkbd = vkbd_mgr.create_virtual_keyboard(&ctrl_wl_seat, &controller.queue.handle(), ());
    let dummy_keymap = tempfile::tempfile().unwrap();
    vkbd.keymap(
        wl_keyboard::KeymapFormat::NoKeymap as u32,
        dummy_keymap.as_fd(),
        0,
    );
    controller.sync(&mut server);
    app.sync(&mut server);
    assert!(
        app_seat_state
            .lock()
            .unwrap()
            .capabilities
            .last()
            .unwrap()
            .contains(wl_seat::Capability::Keyboard)
    );

    let app_kbd_events = keyboard::Events::default();
    let _app_kbd = app_wl_seat.get_keyboard(&app.queue.handle(), app_kbd_events.clone());
    app.sync(&mut server);

    vkbd.key(20, 30, wl_keyboard::KeyState::Pressed as u32);
    vkbd.key(21, 30, wl_keyboard::KeyState::Released as u32);
    controller.sync(&mut server);
    app.sync(&mut server);
    assert!(
        keyboard::take(&app_kbd_events)
            .iter()
            .any(|ev| matches!(ev, keyboard::Event::Key(30, wl_keyboard::KeyState::Pressed, _, _)))
    );

    // Destroying the transient seat retires the wl_seat global cleanly.
    vptr.destroy();
    vkbd.destroy();
    transient.destroy();
    controller.sync(&mut server);
    app.sync(&mut server);
    assert!(
        app_reg.lock().unwrap().removed.contains(&global_name),
        "destroying ext_transient_seat_v1 must advertise wl_registry::global_remove"
    );
}

#[test]
fn transient_seat_denies_while_locked_and_hides_from_sandboxed_clients() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (64, 64), 1., (0, 0));
    server.enable_session_lock();

    let mut client = TestClient::connect(&mut server);
    let reg = SharedTransientRegistry::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), reg.clone());
    client.sync(&mut server);

    let mgr = reg.lock().unwrap().manager.clone().unwrap();
    let sec_mgr = reg.lock().unwrap().sec_manager.clone().unwrap();
    let lock_mgr = reg.lock().unwrap().lock_manager.clone().unwrap();

    // Sandboxed security_context client must not see ext_transient_seat_manager_v1.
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
    ctx.set_app_id("seat-sandbox".into());
    ctx.set_instance_id("1".into());
    ctx.commit();
    client.sync(&mut server);

    let socket = UnixStream::connect(&path).unwrap();
    let conn = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
    let mut queue = conn.new_event_queue();
    let sandbox_reg = SharedTransientRegistry::default();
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
            .any(|iface| iface == "ext_transient_seat_manager_v1"),
        "sandboxed clients must not see ext_transient_seat_manager_v1"
    );

    // Session lock denies creating a new transient seat.
    let lock = lock_mgr.lock(&client.queue.handle(), ());
    client.sync(&mut server);
    assert!(server.session_locked());

    let denied_events = SharedSeatEvents::default();
    let _denied_seat = mgr.create(&client.queue.handle(), denied_events.clone());
    client.sync(&mut server);
    assert_eq!(denied_events.lock().unwrap().denied, 1);
    assert!(denied_events.lock().unwrap().ready.is_empty());
    lock.destroy();
}
