use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_client::protocol::{wl_keyboard, wl_pointer};

use super::{
    keyboard::{self, Event as KeyEvent},
    pointer::{self, Event as PointerEvent},
    *,
};

fn app(
    client: &mut TestClient,
    server: &mut WaylandServer,
    x: i32,
) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let buffer = pixels(client, 3);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (x, 0).into());
    (native, buffer, id)
}

#[test]
fn one_owner_transition_releases_split_client_input_and_resume_never_replays_held_state() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (first, _first_image, aid) = app(&mut a, &mut server, 0);
    let (second, _second_image, bid) = app(&mut b, &mut server, 10);
    let (_keyboard, keys) = keyboard::bind(&mut a, &mut server);
    let (_pointer, buttons) = pointer::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&aid));
    server.pointer_motion((11., 0.5).into(), InputTime::now());
    keyboard::key(&mut server, 42, KeyState::Pressed, 1);
    keyboard::key(&mut server, 30, KeyState::Pressed, 2);
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    a.sync(&mut server);
    b.sync(&mut server);
    keyboard::take(&keys);
    pointer::take(&buttons);
    server.set_input_active(false);
    a.sync(&mut server);
    b.sync(&mut server);
    let stopped_keys = keyboard::take(&keys);
    let mut released: Vec<_> = stopped_keys
        .iter()
        .filter_map(|event| match event {
            KeyEvent::Key(key, wl_keyboard::KeyState::Released, _, _) => Some(*key),
            _ => None,
        })
        .collect();
    released.sort_unstable();
    assert_eq!(released, [30, 42]);
    assert!(stopped_keys.iter().any(|event| matches!(event, KeyEvent::Leave(surface, _) if *surface == first.surface.id().protocol_id())));
    let stopped_pointer = pointer::take(&buttons);
    assert_eq!(
        pointer::buttons(&stopped_pointer),
        [(0x110, wl_pointer::ButtonState::Released)]
    );
    assert!(stopped_pointer.contains(&PointerEvent::Leave(second.surface.id().protocol_id())));
    assert!(server.keyboard_focus().is_none());
    assert!(server.pointer_focus().is_none());
    assert!(!server.pointer_grabbed());

    server.set_input_active(false);
    keyboard::key(&mut server, 30, KeyState::Pressed, 3);
    server.pointer_motion((11., 0.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    assert!(!server.set_keyboard_focus(Some(&aid)));
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(keyboard::take(&keys).is_empty());
    assert!(pointer::take(&buttons).is_empty());

    server.set_input_active(true);
    assert!(server.keyboard_focus().is_none());
    assert!(server.pointer_focus().is_none());
    server.set_keyboard_focus(Some(&aid));
    server.pointer_motion((11., 0.5).into(), InputTime::now());
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(
        keyboard::take(&keys)
            .iter()
            .any(|event| matches!(event, KeyEvent::Enter(_, held, _) if held.is_empty()))
    );
    assert!(pointer::take(&buttons).iter().any(|event| matches!(event, PointerEvent::Enter(surface, _, _, _) if *surface == second.surface.id().protocol_id())));
    keyboard::key(&mut server, 30, KeyState::Released, 4);
    keyboard::key(&mut server, 42, KeyState::Released, 5);
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(
        keyboard::take(&keys).is_empty(),
        "old physical releases cannot reach a newly focused client"
    );
    assert!(pointer::buttons(&pointer::take(&buttons)).is_empty());

    keyboard::key(&mut server, 30, KeyState::Pressed, 6);
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    a.sync(&mut server);
    b.sync(&mut server);
    keyboard::take(&keys);
    pointer::take(&buttons);
    server.close_input();
    server.close_input();
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        keyboard::take(&keys)
            .iter()
            .filter(|event| matches!(
                event,
                KeyEvent::Key(30, wl_keyboard::KeyState::Released, _, _)
            ))
            .count(),
        1
    );
    assert_eq!(
        pointer::buttons(&pointer::take(&buttons)),
        [(0x110, wl_pointer::ButtonState::Released)]
    );
    server.set_input_active(true);
    assert!(!server.set_keyboard_focus(Some(&aid)));
    keyboard::key(&mut server, 30, KeyState::Pressed, 7);
    server.pointer_motion((11., 0.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(keyboard::take(&keys).is_empty());
    assert!(pointer::take(&buttons).is_empty());
    assert!(server.window(&aid).unwrap().is_mapped());
    assert!(server.window(&bid).unwrap().is_mapped());
}
