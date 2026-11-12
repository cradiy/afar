use super::*;
use smithay::{
    backend::input::KeyState,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
};
use wayland_client::protocol::wl_keyboard;

fn escape(server: &mut WaylandServer, state: KeyState) {
    keyboard::key(server, 1, state, 10);
}

#[test]
fn escape_rolls_back_client_moves_without_stealing_focus_or_leaking_input_pairs() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let (native, _image, id) = placed(&mut a, &mut server);
    let (_pointer, mouse) = pointer::bind(&mut a, &mut server);
    let (_keyboard, keys) = keyboard::bind(&mut a, &mut server);
    let mut b = TestClient::connect(&mut server);
    let (_other, _blue, other) = placed(&mut b, &mut server);
    server.place_window(&other, (30, 10).into());
    let (_other_pointer, other_mouse) = pointer::bind(&mut b, &mut server);
    let (_other_keyboard, other_keys) = keyboard::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&id));
    motion(&mut server, 11., 11.);
    escape(&mut server, KeyState::Pressed);
    let serial = press(&mut a, &mut server, &mouse, 0x110);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    motion(&mut server, 15., 16.);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((14, 15).into())
    );
    // A repeated key from a press already delivered to the client must keep
    // its original release and must not cancel an operation started later.
    escape(&mut server, KeyState::Pressed);
    assert!(server.window_interacting());
    escape(&mut server, KeyState::Released);
    a.sync(&mut server);
    keyboard::take(&keys);
    button(&mut server, 0x111, ButtonState::Pressed);
    escape(&mut server, KeyState::Pressed);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    assert!(server.take_window_move_drop().is_none());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    server.set_keyboard_focus(Some(&other));
    motion(&mut server, 31., 11.);
    escape(&mut server, KeyState::Released);
    button(&mut server, 0x110, ButtonState::Released);
    button(&mut server, 0x111, ButtonState::Released);
    a.sync(&mut server);
    assert!(server.take_window_move_drop().is_none());
    b.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&other));
    for log in [&keys, &other_keys] {
        assert!(
            !keyboard::take(log)
                .iter()
                .any(|event| matches!(event, keyboard::Event::Key(..)))
        );
    }
    assert!(
        !pointer::take(&other_mouse)
            .iter()
            .any(|event| matches!(event, Event::Button(..)))
    );
    escape(&mut server, KeyState::Pressed);
    escape(&mut server, KeyState::Released);
    b.sync(&mut server);
    let normal: Vec<_> = keyboard::take(&other_keys)
        .into_iter()
        .filter_map(|event| {
            if let keyboard::Event::Key(1, state, ..) = event {
                Some(state)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        normal,
        [
            wl_keyboard::KeyState::Pressed,
            wl_keyboard::KeyState::Released
        ]
    );
}

#[test]
fn escape_resize_supersedes_outstanding_sizes_and_waits_for_the_restore_commit() {
    for (committed, restored_size, restored_position) in
        [(false, (4, 4), (10, 10)), (true, (6, 5), (8, 9))]
    {
        let mut server = WaylandServer::new().unwrap();
        let mut client = TestClient::connect(&mut server);
        let (native, _image, id) = placed(&mut client, &mut server);
        motion(&mut server, 11., 11.);
        assert!(server.begin_pointer_window_interaction(
            &id,
            0x111,
            InputTime::now(),
            Some(ResizeEdge::TopLeft)
        ));
        client.sync(&mut server);
        native.xdg.ack_configure(latest(&native).0);
        client.sync(&mut server);
        motion(&mut server, 8., 9.);
        client.sync(&mut server);
        let (older, requested, _) = latest(&native);
        assert_eq!(requested, (7, 6));
        let _grown = committed.then(|| commit_size(&native, &mut client, &mut server, older, 7, 6));
        if committed {
            // Cancellation cannot restore a size that new committed limits forbid.
            native.top.set_min_size(6, 5);
            native.surface.commit();
            client.sync(&mut server);
        }
        escape(&mut server, KeyState::Pressed);
        escape(&mut server, KeyState::Released);
        client.sync(&mut server);
        let (restore, requested, resizing) = latest(&native);
        assert_eq!(requested, restored_size);
        assert!(!resizing && !server.window_interacting() && !server.pointer_grabbed());
        assert!(server.window(&id).unwrap().is_resizing());
        let _late =
            (!committed).then(|| commit_size(&native, &mut client, &mut server, older, 7, 6));
        assert_eq!(server.window(&id).unwrap().location(), Some((7, 8).into()));
        // Acknowledging the final configure cannot pretend the client has
        // already replaced its larger content.
        native.xdg.ack_configure(restore);
        client.sync(&mut server);
        assert!(server.window(&id).unwrap().is_resizing());
        assert_eq!(
            server.window(&id).unwrap().geometry().unwrap().size,
            (7, 6).into()
        );
        let _restored = commit_pixels(
            &native,
            &mut client,
            &mut server,
            restored_size.0,
            restored_size.1,
        );
        assert!(!server.window(&id).unwrap().is_resizing());
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some(restored_position.into())
        );
        motion(&mut server, 20., 20.);
        button(&mut server, 0x111, ButtonState::Released);
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some(restored_position.into())
        );
    }
}

#[test]
fn remapped_escape_cancels_window_operations_but_the_remapped_physical_escape_does_not() {
    use smithay::input::keyboard::XkbConfig;
    let mut server = WaylandServer::with_keyboard(XkbConfig {
        rules: "evdev",
        model: "pc105",
        layout: "us",
        variant: "",
        options: Some("caps:swapescape".into()),
    })
    .unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id) = placed(&mut client, &mut server);
    let (_keyboard, events) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    motion(&mut server, 11., 11.);
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    motion(&mut server, 15., 16.);
    // The physical Esc key is now Caps Lock and must not cancel the move.
    for state in [KeyState::Pressed, KeyState::Released] {
        keyboard::key(&mut server, 1, state, 1);
    }
    assert!(server.window_interacting());
    // Caps Lock now resolves to Escape; consume its pair while restoring placement.
    for state in [KeyState::Pressed, KeyState::Released] {
        keyboard::key(&mut server, 58, state, 2);
    }
    client.sync(&mut server);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    let events = keyboard::take(&events);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, keyboard::Event::Key(1, ..)))
            .count(),
        2
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, keyboard::Event::Key(58, ..)))
    );
}
