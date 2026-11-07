use std::{cell::Cell, rc::Rc};

use smithay::{
    backend::{input::KeyState, winit::WinitEvent},
    input::keyboard::xkb::keysyms,
};
use wayland_client::protocol::wl_keyboard;
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor;

use super::{
    keyboard::{Event as KeyEvent, Events as Keys, bind, key, take as take_keys},
    *,
};

pub(super) type Events = Arc<Mutex<Vec<bool>>>;
delegate_noop!(Probe: shortcut_manager::ZwpKeyboardShortcutsInhibitManagerV1);
impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, Events> for Probe {
    fn event(
        _: &mut Self,
        _: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        event: inhibitor::Event,
        events: &Events,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        events.lock().unwrap().push(match event {
            inhibitor::Event::Active => true,
            inhibitor::Event::Inactive => false,
            _ => panic!("unexpected inhibitor event"),
        });
    }
}
pub(super) fn inhibit(
    client: &mut TestClient,
    server: &mut WaylandServer,
    surface: &wl_surface::WlSurface,
) -> (inhibitor::ZwpKeyboardShortcutsInhibitorV1, Events) {
    let events = Events::default();
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        events.clone(),
    );
    client.sync(server);
    (inhibitor, events)
}
fn app(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (Native, TestBuffer, WindowId, Keys) {
    let native = Native::new(client);
    let buffer = client.buffer(20, 10, wl_shm::Format::Xrgb8888);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (0, 0).into());
    let (_keyboard, keys) = bind(client, server);
    (native, buffer, id, keys)
}
fn matcher(server: &mut WaylandServer) -> Rc<Cell<usize>> {
    let count = Rc::new(Cell::new(0));
    let captured = count.clone();
    server.set_keyboard_filter(
        move |_, symbol, _, inhibited| match symbol.modified_sym().raw() {
            keysyms::KEY_F12 => KeyboardAction::ToggleShortcutInhibition,
            keysyms::KEY_F6 if !inhibited => {
                captured.set(captured.get() + 1);
                KeyboardAction::Consume
            }
            _ => KeyboardAction::Forward,
        },
    );
    count
}
fn pair(server: &mut WaylandServer, evdev: u32) {
    key(server, evdev, KeyState::Pressed, 1);
    key(server, evdev, KeyState::Released, 2);
}
fn received(events: &Keys) -> Vec<(u32, wl_keyboard::KeyState)> {
    take_keys(events)
        .into_iter()
        .filter_map(|event| {
            if let KeyEvent::Key(key, state, _, _) = event {
                Some((key, state))
            } else {
                None
            }
        })
        .collect()
}
fn f6() -> Vec<(u32, wl_keyboard::KeyState)> {
    vec![
        (64, wl_keyboard::KeyState::Pressed),
        (64, wl_keyboard::KeyState::Released),
    ]
}

#[test]
fn inhibition_only_applies_to_its_keyboard_surface_and_survives_seat_release_and_focus_loss() {
    let mut server = WaylandServer::new().unwrap();
    let count = matcher(&mut server);
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (native, _buffer, aid, ak) = app(&mut a, &mut server);
    let (_other, _other_buffer, bid, bk) = app(&mut b, &mut server);
    server.set_keyboard_focus(Some(&bid));
    let (inhibitor, events) = inhibit(&mut a, &mut server, &native.surface);
    assert_eq!(&*events.lock().unwrap(), &[true]);
    events.lock().unwrap().clear();
    take_keys(&ak);
    take_keys(&bk);
    pair(&mut server, 64);
    b.sync(&mut server);
    assert!(received(&bk).is_empty());
    assert_eq!(
        count.get(),
        1,
        "a background inhibitor cannot disable another client's shortcuts"
    );
    server.set_keyboard_focus(Some(&aid));
    a.sync(&mut server);
    take_keys(&ak);
    pair(&mut server, 64);
    a.sync(&mut server);
    assert_eq!(received(&ak), f6());
    a.probe.seat.as_ref().unwrap().release();
    a.sync(&mut server);
    pair(&mut server, 64);
    a.sync(&mut server);
    assert_eq!(
        received(&ak),
        f6(),
        "wl_seat binding release does not destroy its inhibitor"
    );
    server.set_keyboard_focus(Some(&bid));
    a.sync(&mut server);
    server.handle_keyboard_event(&WinitEvent::Focus(false));
    server.handle_keyboard_event(&WinitEvent::Focus(true));
    server.set_keyboard_focus(Some(&aid));
    a.sync(&mut server);
    take_keys(&ak);
    assert!(
        events.lock().unwrap().is_empty(),
        "focus changes make inhibition irrelevant without inactive events"
    );
    pair(&mut server, 64);
    a.sync(&mut server);
    assert_eq!(received(&ak), f6());
    key(&mut server, 64, KeyState::Pressed, 3);
    server.handle_keyboard_event(&WinitEvent::Focus(false));
    a.sync(&mut server);
    assert_eq!(
        received(&ak),
        f6(),
        "host focus loss must release an application-owned inhibited key"
    );
    server.handle_keyboard_event(&WinitEvent::Focus(true));
    server.set_keyboard_focus(Some(&aid));
    a.sync(&mut server);
    assert!(
        take_keys(&ak)
            .iter()
            .any(|event| matches!(event, KeyEvent::Enter(_, keys, _) if keys.is_empty()))
    );
    assert!(events.lock().unwrap().is_empty());
    inhibitor.destroy();
    a.sync(&mut server);
    pair(&mut server, 64);
    a.sync(&mut server);
    assert!(received(&ak).is_empty());
    assert_eq!(count.get(), 2);
}

#[test]
fn consumed_pairs_remain_paired_and_user_override_survives_inhibitor_recreation() {
    let mut server = WaylandServer::new().unwrap();
    let count = matcher(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id, keys) = app(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    take_keys(&keys);
    key(&mut server, 64, KeyState::Pressed, 1);
    let (inhibitor, _events) = inhibit(&mut client, &mut server, &native.surface);
    key(&mut server, 64, KeyState::Released, 2);
    client.sync(&mut server);
    assert!(
        received(&keys).is_empty(),
        "inhibition must not expose a previously consumed release"
    );
    key(&mut server, 64, KeyState::Pressed, 3);
    inhibitor.destroy();
    client.sync(&mut server);
    key(&mut server, 64, KeyState::Released, 4);
    client.sync(&mut server);
    assert_eq!(
        received(&keys),
        f6(),
        "destroying an inhibitor must not consume an application-owned release"
    );
    let (inhibitor, events) = inhibit(&mut client, &mut server, &native.surface);
    events.lock().unwrap().clear();
    pair(&mut server, 88);
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[false]);
    assert!(
        received(&keys).is_empty(),
        "the reserved override and its release belong to the compositor"
    );
    inhibitor.destroy();
    client.sync(&mut server);
    let (replacement, events) = inhibit(&mut client, &mut server, &native.surface);
    assert_eq!(
        &*events.lock().unwrap(),
        &[false],
        "the client cannot recreate its way around the user's override"
    );
    pair(&mut server, 64);
    client.sync(&mut server);
    assert!(received(&keys).is_empty());
    assert_eq!(count.get(), 2);
    events.lock().unwrap().clear();
    pair(&mut server, 88);
    pair(&mut server, 64);
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[true]);
    assert_eq!(received(&keys), f6());
    replacement.destroy();
    client.sync(&mut server);
    pair(&mut server, 88);
    client.sync(&mut server);
    assert_eq!(
        received(&keys),
        vec![
            (88, wl_keyboard::KeyState::Pressed),
            (88, wl_keyboard::KeyState::Released)
        ],
        "without an inhibitor, the override chord remains application input"
    );
}

#[test]
fn inhibitor_scope_follows_surface_identity_across_role_replacement_and_id_reuse() {
    let mut server = WaylandServer::new().unwrap();
    let count = matcher(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (native, buffer, id, keys) = app(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    take_keys(&keys);
    let (_inhibitor, events) = inhibit(&mut client, &mut server, &native.surface);
    events.lock().unwrap().clear();
    native.top.destroy();
    native.xdg.destroy();
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    let role = Native::on_surface(&client, native.surface.clone());
    role.map(&mut client, &mut server, &buffer);
    let id = role.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    take_keys(&keys);
    pair(&mut server, 64);
    client.sync(&mut server);
    assert_eq!(received(&keys), f6());
    assert!(events.lock().unwrap().is_empty());
    let protocol_id = role.surface.id().protocol_id();
    role.top.destroy();
    role.xdg.destroy();
    role.surface.destroy();
    client.sync(&mut server);
    let surfaces: Vec<_> = (0..8).map(|_| client.create_surface()).collect();
    client.sync(&mut server);
    let surface = surfaces
        .iter()
        .find(|surface| surface.id().protocol_id() == protocol_id)
        .unwrap();
    let fresh = Native::on_surface(&client, surface.clone());
    fresh.map(&mut client, &mut server, &buffer);
    let id = fresh.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    take_keys(&keys);
    pair(&mut server, 64);
    client.sync(&mut server);
    assert!(
        received(&keys).is_empty(),
        "a reused numerical surface ID cannot inherit inhibition"
    );
    assert_eq!(count.get(), 1);
}

#[test]
fn duplicate_inhibition_on_a_rebound_seat_only_disconnects_the_offending_client() {
    let mut server = WaylandServer::new().unwrap();
    let count = matcher(&mut server);
    let mut healthy = TestClient::connect(&mut server);
    let (_native, _buffer, id, keys) = app(&mut healthy, &mut server);
    server.set_keyboard_focus(Some(&id));
    healthy.sync(&mut server);
    take_keys(&keys);
    let mut bad = TestClient::connect(&mut server);
    let surface = bad.create_surface();
    let (_first, _events) = inhibit(&mut bad, &mut server, &surface);
    let registry = bad
        .connection
        .display()
        .get_registry(&bad.queue.handle(), ());
    let seat = registry.bind::<wl_seat::WlSeat, _, _>(
        bad.probe.seat_global.unwrap(),
        9,
        &bad.queue.handle(),
        (),
    );
    bad.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &surface,
        &seat,
        &bad.queue.handle(),
        Events::default(),
    );
    bad.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(bad.queue.blocking_dispatch(&mut bad.probe).is_err());
    let error = bad.connection.protocol_error().unwrap();
    assert_eq!(
        error.object_interface,
        "zwp_keyboard_shortcuts_inhibit_manager_v1"
    );
    assert_eq!(error.code, 0);
    healthy.sync(&mut server);
    pair(&mut server, 64);
    healthy.sync(&mut server);
    assert!(received(&keys).is_empty());
    assert_eq!(count.get(), 1);
    assert_eq!(server.keyboard_focus(), Some(&id));
}
