use smithay::{
    backend::input::{InputTime, KeyState},
    input::keyboard::{Keycode, xkb},
};
use wayland_client::{
    WEnum,
    protocol::{wl_keyboard, wl_touch},
};

use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Keymap(String),
    Repeat(i32, i32),
    Enter(u32, Vec<u32>, u32),
    Leave(u32, u32),
    Key(u32, wl_keyboard::KeyState, u32, u32),
    Modifiers(u32, u32, u32, u32),
}

pub(super) type Events = Arc<Mutex<Vec<Event>>>;

impl Dispatch<wl_seat::WlSeat, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_seat::Event::Name { name } => probe.seat_name = Some(name),
            wl_seat::Event::Capabilities { capabilities } => {
                probe.seat_caps = Some(capabilities.into_result().unwrap())
            }
            _ => panic!("unexpected seat event"),
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, Events> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        events: &Events,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                assert_eq!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1));
                let mut bytes = vec![0; size as usize];
                File::from(fd).read_exact_at(&mut bytes, 0).unwrap();
                assert_eq!(bytes.pop(), Some(0));
                Event::Keymap(String::from_utf8(bytes).unwrap())
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => Event::Repeat(rate, delay),
            wl_keyboard::Event::Enter {
                serial,
                surface,
                keys,
            } => Event::Enter(
                surface.id().protocol_id(),
                keys.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|key| u32::from_ne_bytes(*key))
                    .collect(),
                serial,
            ),
            wl_keyboard::Event::Leave { serial, surface } => {
                Event::Leave(surface.id().protocol_id(), serial)
            }
            wl_keyboard::Event::Key {
                serial,
                time,
                key,
                state,
            } => Event::Key(key, state.into_result().unwrap(), serial, time),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                assert_eq!(group, 0);
                Event::Modifiers(mods_depressed, mods_latched, mods_locked, group)
            }
            _ => panic!("unexpected keyboard event"),
        };
        events.lock().unwrap().push(event);
    }
}

delegate_noop!(Probe: wl_touch::WlTouch);

pub(super) fn bind(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (wl_keyboard::WlKeyboard, Events) {
    let events = Events::default();
    let keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), events.clone());
    client.sync(server);
    (keyboard, events)
}

pub(super) fn key(server: &mut WaylandServer, evdev: u32, state: KeyState, time: u32) {
    server.keyboard_key(Keycode::new(evdev + 8), state, InputTime::from_millis(time));
}

fn placed(client: &mut TestClient, server: &mut WaylandServer) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let buffer = pixels(client, 1);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (0, 0).into());
    (native, buffer, id)
}

pub(super) fn take(events: &Events) -> Vec<Event> {
    std::mem::take(&mut *events.lock().unwrap())
}

fn activation(native: &Native) -> Vec<bool> {
    native
        .events
        .lock()
        .unwrap()
        .states
        .iter()
        .map(|states| {
            let states: Vec<_> = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|state| u32::from_ne_bytes(*state))
                .collect();
            assert!(states.iter().all(|state| {
                [
                    xdg_toplevel::State::Activated as u32,
                    xdg_toplevel::State::Suspended as u32,
                ]
                .contains(state)
            }));
            assert!(states.contains(&(xdg_toplevel::State::Suspended as u32)));
            states.contains(&(xdg_toplevel::State::Activated as u32))
        })
        .collect()
}

#[test]
fn keyboard_handshake_focus_and_activation_route_only_to_the_explicit_target() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let (a, _a_buffer, a_id) = placed(&mut first, &mut server);
    let (b, _b_buffer, b_id) = placed(&mut second, &mut server);
    assert_eq!(first.probe.seat_name.as_deref(), Some("elara-seat0"));
    assert_eq!(
        first.probe.seat_caps,
        Some(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer)
    );
    let (_a_keyboard, a_events) = bind(&mut first, &mut server);
    let (_b_keyboard, b_events) = bind(&mut second, &mut server);
    let initial = take(&a_events);
    let [Event::Keymap(text), Event::Repeat(25, 600)] = &initial[..] else {
        panic!("wrong keyboard handshake: {initial:?}")
    };
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_string(
        &context,
        text.clone(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    assert_eq!(
        xkb::State::new(&map).key_get_one_sym(Keycode::new(38)),
        xkb::Keysym::new(xkb::keysyms::KEY_a)
    );
    take(&b_events);
    key(&mut server, 30, KeyState::Pressed, 1);
    key(&mut server, 30, KeyState::Released, 2);
    first.sync(&mut server);
    assert!(take(&a_events).is_empty());
    let unplaced = Native::new(&first);
    let buffer = pixels(&first, 1);
    unplaced.map(&mut first, &mut server, &buffer);
    assert!(!server.set_keyboard_focus(Some(&unplaced.id(&server, &first))));
    let before: Vec<_> = server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect();
    assert!(server.set_keyboard_focus(Some(&a_id)));
    first.sync(&mut server);
    assert!(
        matches!(&take(&a_events)[..], [Event::Enter(_, keys, _), Event::Modifiers(0,0,0,0)] if keys.is_empty())
    );
    assert_eq!(activation(&a), [false, true]);
    assert_eq!(
        server
            .stacked_windows()
            .map(|window| window.id().clone())
            .collect::<Vec<_>>(),
        before
    );
    assert!(!server.set_keyboard_focus(Some(&a_id)));
    key(&mut server, 30, KeyState::Pressed, 10);
    key(&mut server, 30, KeyState::Released, 11);
    first.sync(&mut server);
    second.sync(&mut server);
    assert!(matches!(
        &take(&a_events)[..],
        [
            Event::Key(30, wl_keyboard::KeyState::Pressed, _, 10),
            Event::Key(30, wl_keyboard::KeyState::Released, _, 11)
        ]
    ));
    assert!(take(&b_events).is_empty());
    assert!(server.set_keyboard_focus(Some(&b_id)));
    first.sync(&mut server);
    second.sync(&mut server);
    assert!(matches!(&take(&a_events)[..], [Event::Leave(_, _)]));
    assert!(
        matches!(&take(&b_events)[..], [Event::Enter(_, keys, _), Event::Modifiers(0,0,0,0)] if keys.is_empty())
    );
    assert_eq!(activation(&a), [false, true, false]);
    assert_eq!(activation(&b), [false, true]);
    assert_eq!(server.keyboard_focus(), Some(&b_id));
}

#[test]
fn held_keys_and_modifiers_cross_focus_without_leaking_later_events_to_the_old_client() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let (_a, _a_buffer, a_id) = placed(&mut first, &mut server);
    let (_b, _b_buffer, b_id) = placed(&mut second, &mut server);
    let (_a_keyboard, a_events) = bind(&mut first, &mut server);
    let (_b_keyboard, b_events) = bind(&mut second, &mut server);
    let initial = take(&a_events);
    let Event::Keymap(text) = &initial[0] else {
        panic!()
    };
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_string(
        &context,
        text.clone(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    take(&b_events);
    server.set_keyboard_focus(Some(&a_id));
    first.sync(&mut server);
    take(&a_events);
    key(&mut server, 42, KeyState::Pressed, 20);
    key(&mut server, 30, KeyState::Pressed, 21);
    first.sync(&mut server);
    let events = take(&a_events);
    assert!(
        matches!(&events[..], [Event::Key(42, wl_keyboard::KeyState::Pressed, _, 20), Event::Modifiers(shift,0,0,0), Event::Key(30, wl_keyboard::KeyState::Pressed, _, 21)] if *shift != 0)
    );
    let Event::Modifiers(shift, _, _, _) = events[1] else {
        panic!()
    };
    let mut state = xkb::State::new(&map);
    state.update_mask(shift, 0, 0, 0, 0, 0);
    assert_eq!(
        state.key_get_one_sym(Keycode::new(38)),
        xkb::Keysym::new(xkb::keysyms::KEY_A)
    );
    server.set_keyboard_focus(Some(&b_id));
    first.sync(&mut server);
    second.sync(&mut server);
    assert!(matches!(&take(&a_events)[..], [Event::Leave(_, _)]));
    let events = take(&b_events);
    let [Event::Enter(_, keys, _), Event::Modifiers(mods, 0, 0, 0)] = &events[..] else {
        panic!("bad held-key enter: {events:?}")
    };
    let mut keys = keys.clone();
    keys.sort();
    assert_eq!(keys, [30, 42]);
    assert_eq!(*mods, shift);
    key(&mut server, 30, KeyState::Released, 22);
    key(&mut server, 42, KeyState::Released, 23);
    first.sync(&mut server);
    second.sync(&mut server);
    assert!(take(&a_events).is_empty());
    assert!(matches!(
        &take(&b_events)[..],
        [
            Event::Key(30, wl_keyboard::KeyState::Released, _, 22),
            Event::Key(42, wl_keyboard::KeyState::Released, _, 23),
            Event::Modifiers(0, 0, 0, 0)
        ]
    ));
}

#[test]
fn focused_window_unmap_role_surface_destruction_and_disconnect_clear_keys_without_retargeting() {
    for case in 0..4 {
        let mut server = WaylandServer::new().unwrap();
        let mut first = TestClient::connect(&mut server);
        let mut second = TestClient::connect(&mut server);
        let (a, _a_buffer, a_id) = placed(&mut first, &mut server);
        let (_b, _b_buffer, b_id) = placed(&mut second, &mut server);
        let (_a_keyboard, _a_events) = bind(&mut first, &mut server);
        let (_b_keyboard, b_events) = bind(&mut second, &mut server);
        take(&b_events);
        server.set_keyboard_focus(Some(&a_id));
        key(&mut server, 42, KeyState::Pressed, 30);
        key(&mut server, 30, KeyState::Pressed, 31);
        first.sync(&mut server);
        match case {
            0 => {
                a.surface.attach(None, 0, 0);
                a.surface.commit();
                first.sync(&mut server);
            }
            1 => {
                a.top.destroy();
                first.sync(&mut server);
            }
            2 => {
                a.surface.destroy();
                first.sync(&mut server);
            }
            _ => first.disconnect(&mut server),
        }
        assert!(server.keyboard_focus().is_none(), "case {case}");
        assert!(!server.set_keyboard_focus(Some(&a_id)));
        second.sync(&mut server);
        assert!(take(&b_events).is_empty());
        server.set_keyboard_focus(Some(&b_id));
        second.sync(&mut server);
        assert!(
            matches!(&take(&b_events)[..], [Event::Enter(_, keys, _), Event::Modifiers(0,0,0,0)] if keys.is_empty())
        );
        key(&mut server, 30, KeyState::Released, 32);
        key(&mut server, 42, KeyState::Released, 33);
        second.sync(&mut server);
        assert!(take(&b_events).is_empty());
    }
}

#[test]
fn host_focus_loss_cancels_keys_and_requires_explicit_client_focus_after_return() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut client, &mut server);
    let (_keyboard, events) = bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    key(&mut server, 42, KeyState::Pressed, 40);
    client.sync(&mut server);
    take(&events);
    server.set_input_active(false);
    client.sync(&mut server);
    let canceled = take(&events);
    assert!(
        matches!(
            &canceled[..],
            [
                Event::Key(42, wl_keyboard::KeyState::Released, _, _),
                Event::Modifiers(0, 0, 0, 0),
                Event::Leave(_, _)
            ]
        ),
        "{canceled:?}"
    );
    assert!(server.keyboard_focus().is_none());
    assert_eq!(activation(&native), [false, true, false]);
    server.set_input_active(false);
    key(&mut server, 42, KeyState::Pressed, 41);
    assert!(!server.set_keyboard_focus(Some(&id)));
    client.sync(&mut server);
    assert!(take(&events).is_empty());
    server.set_input_active(true);
    assert!(server.keyboard_focus().is_none());
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    assert!(
        matches!(&take(&events)[..], [Event::Enter(_, keys, _), Event::Modifiers(0,0,0,0)] if keys.is_empty())
    );
    key(&mut server, 30, KeyState::Pressed, 42);
    server.close_input();
    assert!(server.keyboard_focus().is_none());
    assert!(!server.set_keyboard_focus(Some(&id)));
    server.set_input_active(true);
    assert!(
        !server.set_keyboard_focus(Some(&id)),
        "a closed host must not resume"
    );
    server.shutdown().unwrap();
    server.set_input_active(true);
    assert!(!server.set_keyboard_focus(Some(&id)));
}

#[test]
fn keyboard_rebinding_sends_keymap_before_existing_focus_and_seat_release_preserves_keyboard() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut client, &mut server);
    let (keyboard, _events) = bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    key(&mut server, 30, KeyState::Pressed, 50);
    client.sync(&mut server);
    keyboard.release();
    let (_replacement, events) = bind(&mut client, &mut server);
    assert!(
        matches!(&take(&events)[..], [Event::Keymap(_), Event::Repeat(25, 600), Event::Enter(_, keys, _), Event::Modifiers(0,0,0,0)] if keys == &[30])
    );
    client.probe.seat.as_ref().unwrap().release();
    client.sync(&mut server);
    key(&mut server, 30, KeyState::Released, 51);
    client.sync(&mut server);
    assert!(matches!(
        &take(&events)[..],
        [Event::Key(30, wl_keyboard::KeyState::Released, _, 51)]
    ));
    assert_eq!(server.keyboard_focus(), Some(&id));
}

#[test]
fn unadvertised_touch_request_disconnects_only_the_offending_client() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut healthy, &mut server);
    let (_keyboard, events) = bind(&mut healthy, &mut server);
    server.set_keyboard_focus(Some(&id));
    healthy.sync(&mut server);
    take(&events);
    {
        let mut bad = TestClient::connect(&mut server);
        bad.probe
            .seat
            .as_ref()
            .unwrap()
            .get_touch(&bad.queue.handle(), ());
        bad.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(bad.queue.blocking_dispatch(&mut bad.probe).is_err());
        let error = bad.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, "wl_seat");
        assert_eq!(error.code, wl_seat::Error::MissingCapability as u32);
        assert_eq!(server.keyboard_focus(), Some(&id));
    }
    key(&mut server, 30, KeyState::Pressed, 60);
    healthy.sync(&mut server);
    assert!(matches!(
        &take(&events)[..],
        [Event::Key(30, wl_keyboard::KeyState::Pressed, _, 60)]
    ));
}

#[test]
fn stale_role_identity_cannot_steal_keyboard_focus_after_recreation_on_the_same_surface() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let (old, buffer, old_id) = placed(&mut first, &mut server);
    let (_other, _buffer, other_id) = placed(&mut second, &mut server);
    let (_keyboard, events) = bind(&mut second, &mut server);
    server.set_keyboard_focus(Some(&old_id));
    old.top.destroy();
    old.xdg.destroy();
    old.surface.attach(None, 0, 0);
    old.surface.commit();
    first.sync(&mut server);
    let replacement = Native::on_surface(&first, old.surface.clone());
    replacement.map(&mut first, &mut server, &buffer);
    let new_id = replacement.id(&server, &first);
    server.place_window(&new_id, (0, 0).into());
    server.set_keyboard_focus(Some(&other_id));
    second.sync(&mut server);
    take(&events);
    assert!(!server.set_keyboard_focus(Some(&old_id)));
    assert_eq!(server.keyboard_focus(), Some(&other_id));
    second.sync(&mut server);
    assert!(take(&events).is_empty());
    assert!(server.set_keyboard_focus(Some(&new_id)));
    assert_eq!(server.keyboard_focus(), Some(&new_id));
}

#[test]
fn consumed_shortcuts_stay_out_of_focus_enters_and_keep_their_release_after_filter_replacement() {
    use std::{cell::RefCell, rc::Rc};
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let (_a, _a_buffer, a_id) = placed(&mut first, &mut server);
    let (_b, _b_buffer, b_id) = placed(&mut second, &mut server);
    let (_ka, a_keys) = bind(&mut first, &mut server);
    let (_kb, b_keys) = bind(&mut second, &mut server);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let captured = actions.clone();
    server.set_keyboard_filter(move |mods, symbol, target, _, _| {
        if mods.alt && symbol.modified_sym() == xkb::Keysym::new(xkb::keysyms::KEY_F6) {
            captured.borrow_mut().push(target.cloned());
            KeyboardAction::Consume
        } else {
            KeyboardAction::Forward
        }
    });
    server.set_keyboard_focus(Some(&a_id));
    first.sync(&mut server);
    take(&a_keys);
    take(&b_keys);
    key(&mut server, 56, KeyState::Pressed, 1);
    key(&mut server, 64, KeyState::Pressed, 2);
    key(&mut server, 64, KeyState::Pressed, 3);
    first.sync(&mut server);
    assert_eq!(&*actions.borrow(), &[Some(a_id)]);
    assert!(
        !take(&a_keys)
            .iter()
            .any(|event| matches!(event, Event::Key(64, _, _, _)))
    );
    server.set_keyboard_focus(Some(&b_id));
    second.sync(&mut server);
    assert!(
        matches!(&take(&b_keys)[..], [Event::Enter(_,keys,_), Event::Modifiers(_,0,0,0)] if keys==&[56])
    );
    server.set_keyboard_filter(|_, _, _, _, _| KeyboardAction::Forward);
    key(&mut server, 64, KeyState::Released, 4);
    key(&mut server, 56, KeyState::Released, 5);
    second.sync(&mut server);
    assert!(matches!(
        &take(&b_keys)[..],
        [
            Event::Key(56, wl_keyboard::KeyState::Released, _, 5),
            Event::Modifiers(0, 0, 0, 0)
        ]
    ));
    key(&mut server, 64, KeyState::Pressed, 6);
    key(&mut server, 64, KeyState::Released, 7);
    second.sync(&mut server);
    assert!(matches!(
        &take(&b_keys)[..],
        [
            Event::Key(64, wl_keyboard::KeyState::Pressed, _, 6),
            Event::Key(64, wl_keyboard::KeyState::Released, _, 7)
        ]
    ));
}
