use std::os::{fd::AsFd, unix::net::{UnixListener, UnixStream}};
use std::sync::{Arc, Mutex};

use afar_protocols::hyprland_focus_grab::client::{
    hyprland_focus_grab_manager_v1::HyprlandFocusGrabManagerV1,
    hyprland_focus_grab_v1::{self, HyprlandFocusGrabV1},
};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;

use super::*;

#[derive(Default)]
struct FocusGrabRegistry {
    manager: Option<HyprlandFocusGrabManagerV1>,
    sec_manager: Option<WpSecurityContextManagerV1>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    interfaces: Vec<String>,
}

type SharedFocusGrabRegistry = Arc<Mutex<FocusGrabRegistry>>;
type ClearedCount = Arc<Mutex<usize>>;

delegate_noop!(Probe: HyprlandFocusGrabManagerV1);

impl Dispatch<ExtSessionLockV1, ()> for Probe {
    fn event(
        _: &mut Self,
        _: &ExtSessionLockV1,
        _: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_registry::WlRegistry, SharedFocusGrabRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedFocusGrabRegistry,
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
            if interface == "hyprland_focus_grab_manager_v1" {
                assert_eq!(version, 1);
                reg.manager = Some(registry.bind(name, 1, queue, ()));
            } else if interface == "wp_security_context_manager_v1" {
                reg.sec_manager = Some(registry.bind(name, 1, queue, ()));
            } else if interface == "ext_session_lock_manager_v1" {
                reg.lock_manager = Some(registry.bind(name, 1, queue, ()));
            }
        }
    }
}

impl Dispatch<HyprlandFocusGrabV1, ClearedCount> for Probe {
    fn event(
        _: &mut Self,
        _: &HyprlandFocusGrabV1,
        event: hyprland_focus_grab_v1::Event,
        cleared: &ClearedCount,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, hyprland_focus_grab_v1::Event::Cleared) {
            *cleared.lock().unwrap() += 1;
        }
    }
}

fn bind_registry(client: &mut TestClient, server: &mut WaylandServer) -> SharedFocusGrabRegistry {
    let reg = SharedFocusGrabRegistry::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), reg.clone());
    client.sync(server);
    reg
}

fn place_floating(server: &mut WaylandServer, id: &WindowId, loc: (i32, i32), size: (i32, i32)) {
    let target = server.window(id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: loc.into(),
                size: Some(size.into()),
            }]
        })
        .unwrap();
}

#[test]
fn focus_grab_routes_input_to_whitelist_and_clears_on_outside_click_or_touch() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (100, 60), 1., (0, 0));

    let mut base_client = TestClient::connect(&mut server);
    let (_base_kbd, base_kbd_events) = keyboard::bind(&mut base_client, &mut server);
    let (_base_ptr, base_ptr_events) = pointer::bind(&mut base_client, &mut server);
    let base_buf = base_client.buffer(30, 30, wl_shm::Format::Xrgb8888);
    let base = Native::new(&base_client);
    base.map(&mut base_client, &mut server, &base_buf);
    let base_id = base.id(&server, &base_client);
    place_floating(&mut server, &base_id, (5, 5), (30, 30));
    assert!(server.activate_window(&base_id));
    base_client.sync(&mut server);
    keyboard::take(&base_kbd_events);
    pointer::take(&base_ptr_events);

    let mut popup_client = TestClient::connect(&mut server);
    let (_popup_kbd, popup_kbd_events) = keyboard::bind(&mut popup_client, &mut server);
    let (_popup_ptr, popup_ptr_events) = pointer::bind(&mut popup_client, &mut server);
    let popup_reg = bind_registry(&mut popup_client, &mut server);
    let mgr = popup_reg.lock().unwrap().manager.clone().unwrap();
    let popup_buf = popup_client.buffer(24, 24, wl_shm::Format::Xrgb8888);
    let popup = Native::new(&popup_client);
    popup.map(&mut popup_client, &mut server, &popup_buf);
    let popup_id = popup.id(&server, &popup_client);
    place_floating(&mut server, &popup_id, (50, 10), (24, 24));
    popup_client.sync(&mut server);

    // Base window still owns focus before grab commit.
    assert_eq!(server.keyboard_focus(), Some(&base_id));
    keyboard::take(&popup_kbd_events);
    pointer::take(&popup_ptr_events);

    // Add surface (duplicate ignored) and commit: focus grab activates.
    let cleared = ClearedCount::default();
    let grab = mgr.create_grab(&popup_client.queue.handle(), cleared.clone());
    grab.add_surface(&popup.surface);
    grab.add_surface(&popup.surface);
    grab.commit();
    popup_client.sync(&mut server);
    base_client.sync(&mut server);

    assert!(server.pointer_grabbed());
    assert_eq!(server.keyboard_focus(), Some(&popup_id));
    assert!(
        keyboard::take(&popup_kbd_events).iter().any(
            |ev| matches!(ev, keyboard::Event::Enter(id, _, _) if *id == popup.surface.id().protocol_id())
        ),
        "whitelisted surface must receive wl_keyboard::enter on commit"
    );

    // Keyboard input routes to the grabbed surface, not the previous window.
    keyboard::key(&mut server, 30, KeyState::Pressed, 10);
    keyboard::key(&mut server, 30, KeyState::Released, 11);
    popup_client.sync(&mut server);
    base_client.sync(&mut server);
    assert!(
        keyboard::take(&popup_kbd_events)
            .iter()
            .any(|ev| matches!(ev, keyboard::Event::Key(30, wl_keyboard::KeyState::Pressed, _, _)))
    );
    assert!(
        !keyboard::take(&base_kbd_events)
            .iter()
            .any(|ev| matches!(ev, keyboard::Event::Key(_, _, _, _)))
    );

    // Pointer inside whitelisted surface receives motion and clicks normally.
    server.pointer_motion((60., 20.).into(), InputTime::from_millis(20));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(21));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(22));
    popup_client.sync(&mut server);
    assert_eq!(*cleared.lock().unwrap(), 0);
    assert!(
        pointer::take(&popup_ptr_events)
            .iter()
            .any(|ev| matches!(ev, pointer::Event::Button(0x110, wl_pointer::ButtonState::Pressed, _)))
    );

    // Pointer hovering over non-whitelisted base window does NOT enter base window.
    server.pointer_motion((15., 15.).into(), InputTime::from_millis(30));
    base_client.sync(&mut server);
    assert!(
        !pointer::take(&base_ptr_events)
            .iter()
            .any(|ev| matches!(ev, pointer::Event::Enter(..))),
        "non-whitelisted window must not receive pointer enter while focus grab is active"
    );

    // Clicking outside clears the grab, consumes the dismissing click, and restores base focus.
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(31));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(32));
    popup_client.sync(&mut server);
    base_client.sync(&mut server);
    assert_eq!(*cleared.lock().unwrap(), 1);
    assert!(!server.pointer_grabbed());
    assert_eq!(server.keyboard_focus(), Some(&base_id));
    assert!(
        !pointer::take(&base_ptr_events)
            .iter()
            .any(|ev| matches!(ev, pointer::Event::Button(0x110, wl_pointer::ButtonState::Pressed, _))),
        "dismissing click outside grab must not leak a press into the underlying window"
    );

    // Re-add and verify touch down outside also clears the grab.
    server.state.set_touch_available(true);
    grab.add_surface(&popup.surface);
    grab.commit();
    popup_client.sync(&mut server);
    assert!(server.pointer_grabbed());

    let slot = smithay::backend::input::TouchSlot::from(Some(0));
    server.state.touch_down(slot, (15., 15.).into(), InputTime::from_millis(40));
    server.state.touch_up(slot, InputTime::from_millis(41));
    popup_client.sync(&mut server);
    assert_eq!(*cleared.lock().unwrap(), 2);
    assert!(!server.pointer_grabbed());
    assert_eq!(server.keyboard_focus(), Some(&base_id));
}

#[test]
fn focus_grab_updates_whitelist_handles_superseding_lock_and_hides_from_sandboxed_clients() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (120, 60), 1., (0, 0));
    server.enable_session_lock();

    let mut client_a = TestClient::connect(&mut server);
    let (_kbd_a, kbd_a_events) = keyboard::bind(&mut client_a, &mut server);
    let reg_a = bind_registry(&mut client_a, &mut server);
    let mgr_a = reg_a.lock().unwrap().manager.clone().unwrap();
    let sec_mgr = reg_a.lock().unwrap().sec_manager.clone().unwrap();
    let lock_mgr = reg_a.lock().unwrap().lock_manager.clone().unwrap();
    let buf_a = client_a.buffer(20, 20, wl_shm::Format::Xrgb8888);

    let base = Native::new(&client_a);
    base.map(&mut client_a, &mut server, &buf_a);
    let base_id = base.id(&server, &client_a);
    place_floating(&mut server, &base_id, (2, 2), (20, 20));

    let first = Native::new(&client_a);
    first.map(&mut client_a, &mut server, &buf_a);
    let first_id = first.id(&server, &client_a);
    place_floating(&mut server, &first_id, (30, 2), (20, 20));

    let second = Native::new(&client_a);
    second.map(&mut client_a, &mut server, &buf_a);
    let second_id = second.id(&server, &client_a);
    place_floating(&mut server, &second_id, (60, 2), (20, 20));

    assert!(server.activate_window(&base_id));
    client_a.sync(&mut server);
    keyboard::take(&kbd_a_events);

    // Multi-surface whitelist: removing the entered surface shifts keyboard focus to the remaining one.
    let cleared_a = ClearedCount::default();
    let grab_a = mgr_a.create_grab(&client_a.queue.handle(), cleared_a.clone());
    grab_a.add_surface(&first.surface);
    grab_a.add_surface(&second.surface);
    grab_a.commit();
    client_a.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&first_id));

    grab_a.remove_surface(&first.surface);
    grab_a.commit();
    client_a.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&second_id));
    assert_eq!(*cleared_a.lock().unwrap(), 0);

    // Committing an empty whitelist makes the grab inert without sending cleared.
    grab_a.remove_surface(&second.surface);
    grab_a.commit();
    client_a.sync(&mut server);
    assert!(!server.pointer_grabbed());
    assert_eq!(server.keyboard_focus(), Some(&base_id));
    assert_eq!(*cleared_a.lock().unwrap(), 0);

    // A second grab supersedes an active grab and clears the first one.
    grab_a.add_surface(&first.surface);
    grab_a.commit();
    client_a.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&first_id));

    let mut client_b = TestClient::connect(&mut server);
    let reg_b = bind_registry(&mut client_b, &mut server);
    let mgr_b = reg_b.lock().unwrap().manager.clone().unwrap();
    let buf_b = client_b.buffer(20, 20, wl_shm::Format::Xrgb8888);
    let other = Native::new(&client_b);
    other.map(&mut client_b, &mut server, &buf_b);
    let other_id = other.id(&server, &client_b);
    place_floating(&mut server, &other_id, (90, 2), (20, 20));

    let cleared_b = ClearedCount::default();
    let grab_b = mgr_b.create_grab(&client_b.queue.handle(), cleared_b.clone());
    grab_b.add_surface(&other.surface);
    grab_b.commit();
    client_b.sync(&mut server);
    client_a.sync(&mut server);
    assert_eq!(*cleared_a.lock().unwrap(), 1);
    assert_eq!(*cleared_b.lock().unwrap(), 0);
    assert_eq!(server.keyboard_focus(), Some(&other_id));

    // Client disconnect cleanly releases the active grab and restores focus.
    drop(grab_b);
    drop(mgr_b);
    drop(other);
    drop(buf_b);
    drop(client_b);
    server.dispatch().unwrap();
    client_a.sync(&mut server);
    assert!(!server.pointer_grabbed());
    assert_eq!(server.keyboard_focus(), Some(&base_id));

    // Session lock clears an active focus grab and rejects any new grab while locked.
    grab_a.add_surface(&first.surface);
    grab_a.commit();
    client_a.sync(&mut server);
    assert!(server.pointer_grabbed());
    let lock = lock_mgr.lock(&client_a.queue.handle(), ());
    client_a.sync(&mut server);
    assert!(server.session_locked());
    assert!(!server.pointer_grabbed());
    assert_eq!(*cleared_a.lock().unwrap(), 2);

    grab_a.add_surface(&first.surface);
    grab_a.commit();
    client_a.sync(&mut server);
    assert!(!server.pointer_grabbed());
    assert_eq!(*cleared_a.lock().unwrap(), 3);
    lock.destroy();

    // Sandboxed wp_security_context_v1 client must NOT see hyprland_focus_grab_manager_v1.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (_close, close_fd) = UnixStream::pair().unwrap();
    let ctx = sec_mgr.create_listener(
        listener.as_fd(),
        close_fd.as_fd(),
        &client_a.queue.handle(),
        (),
    );
    ctx.set_sandbox_engine("org.example.Sandbox".into());
    ctx.set_app_id("focus-sandbox".into());
    ctx.set_instance_id("1".into());
    ctx.commit();
    client_a.sync(&mut server);

    let socket = UnixStream::connect(&path).unwrap();
    let conn = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
    let mut queue = conn.new_event_queue();
    let sandbox_reg = SharedFocusGrabRegistry::default();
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
            .any(|iface| iface == "hyprland_focus_grab_manager_v1"),
        "sandboxed clients must not see hyprland_focus_grab_manager_v1"
    );
}
