use smithay::backend::input::KeyState;

use super::*;
use crate::wayland::KeyboardWindowOperation;

pub(super) fn setup() -> (
    WaylandServer,
    TestClient,
    Native,
    TestBuffer,
    WindowId,
    keyboard::Events,
) {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (64, 48).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (native, image, id) = placed(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    let (_keyboard, events) = keyboard::bind(&mut client, &mut server);
    (server, client, native, image, id, events)
}

fn serial(client: &mut TestClient, server: &mut WaylandServer, events: &keyboard::Events) -> u32 {
    keyboard::key(server, 30, KeyState::Pressed, 1);
    keyboard::key(server, 30, KeyState::Released, 2);
    client.sync(server);
    events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            keyboard::Event::Key(
                30,
                wayland_client::protocol::wl_keyboard::KeyState::Pressed,
                serial,
                _,
            ) => Some(*serial),
            _ => None,
        })
        .unwrap()
}

#[test]
fn client_keyboard_move_requires_its_delivered_serial_and_retires_it_when_focus_is_returned() {
    let (mut server, mut client, native, _image, id, events) = setup();
    let (sibling, _sibling_image, _) = placed(&mut client, &mut server);
    let mut foreign = TestClient::connect(&mut server);
    let (other, _other_image, _) = placed(&mut foreign, &mut server);
    let serial = serial(&mut client, &mut server, &events);
    let seat = client.probe.seat.as_ref().unwrap();
    sibling.top._move(seat, serial);
    native.top._move(seat, serial.wrapping_add(1));
    client.sync(&mut server);
    other
        .top
        ._move(foreign.probe.seat.as_ref().unwrap(), serial);
    foreign.sync(&mut server);
    assert!(!server.window_interacting());
    assert_eq!(
        server
            .state
            .keyboard
            .current_focus()
            .map(|surface| surface.id()),
        Some(id.surface.clone())
    );

    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert_eq!(
        server.keyboard_window_interaction(),
        Some((&id, KeyboardWindowOperation::Move))
    );
    assert_eq!(server.keyboard_focus(), Some(&id));
    assert!(server.state.keyboard.current_focus().is_none());
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, keyboard::Event::Leave(..)))
    );
    assert!(server.step_keyboard_window_interaction(&id, (2, 1).into()));
    keyboard::take(&events);
    keyboard::key(&mut server, 48, KeyState::Pressed, 3);
    keyboard::key(&mut server, 48, KeyState::Released, 4);
    client.sync(&mut server);
    assert!(
        events.lock().unwrap().is_empty(),
        "operation input reached the application"
    );
    assert!(server.finish_keyboard_window_interaction(&id));
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert!(
        !server.window_interacting(),
        "the initiating serial was reusable"
    );
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((12, 11).into())
    );
    assert_eq!(
        server
            .state
            .keyboard
            .current_focus()
            .map(|surface| surface.id()),
        Some(id.surface.clone())
    );
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, keyboard::Event::Enter(_, keys, _) if keys.is_empty()))
    );
    keyboard::key(&mut server, 48, KeyState::Pressed, 5);
    keyboard::key(&mut server, 48, KeyState::Released, 6);
    client.sync(&mut server);
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| matches!(event, keyboard::Event::Key(48, ..)))
            .count(),
        2
    );
    assert!(server.cursor_position().is_none());
}

#[test]
fn keyboard_requested_resize_moves_only_the_selected_edges_and_anchors_committed_geometry() {
    use xdg_toplevel::ResizeEdge::*;
    for (edge, delta, size, location) in [
        (Top, (2, -2), (4, 5), (10, 9)),
        (Bottom, (2, 2), (4, 5), (10, 10)),
        (Left, (-2, 2), (5, 4), (9, 10)),
        (Right, (2, 2), (5, 4), (10, 10)),
        (TopLeft, (-2, -2), (5, 5), (9, 9)),
        (TopRight, (2, -2), (5, 5), (10, 9)),
        (BottomLeft, (-2, 2), (5, 5), (9, 10)),
        (BottomRight, (2, 2), (5, 5), (10, 10)),
    ] {
        let (mut server, mut client, native, _image, id, events) = setup();
        native.top.set_max_size(6, 6);
        native.surface.commit();
        client.sync(&mut server);
        let serial = serial(&mut client, &mut server, &events);
        native
            .top
            .resize(client.probe.seat.as_ref().unwrap(), serial, edge);
        client.sync(&mut server);
        assert_eq!(
            server.keyboard_window_interaction(),
            Some((&id, KeyboardWindowOperation::Resize)),
            "{edge:?}"
        );
        let first = latest(&native).0;
        for _ in 0..2 {
            server.step_keyboard_window_interaction(&id, delta.into());
        }
        native.xdg.ack_configure(first);
        client.sync(&mut server);
        let (_, requested, resizing) = latest(&native);
        assert!(resizing);
        assert_eq!(
            requested,
            (
                if size.0 == 5 { 6 } else { 4 },
                if size.1 == 5 { 6 } else { 4 }
            )
        );
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((10, 10).into())
        );
        let _chosen = commit_size(
            &native,
            &mut client,
            &mut server,
            latest(&native).0,
            size.0,
            size.1,
        );
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some(location.into()),
            "{edge:?}"
        );
        assert!(server.finish_keyboard_window_interaction(&id));
        client.sync(&mut server);
        assert!(!latest(&native).2);
        let _final = commit_size(
            &native,
            &mut client,
            &mut server,
            latest(&native).0,
            size.0,
            size.1,
        );
        assert!(!server.window(&id).unwrap().is_resizing());
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some(location.into())
        );
    }
}

#[test]
fn a_keyboard_request_cannot_reuse_authority_across_focus_changes_or_restore_a_lost_target() {
    let (mut server, mut client, native, _image, id, events) = setup();
    let (_other, _other_image, other_id) = placed(&mut client, &mut server);
    let stale = serial(&mut client, &mut server, &events);
    server.set_keyboard_focus(Some(&other_id));
    server.set_keyboard_focus(Some(&id));
    native.top._move(client.probe.seat.as_ref().unwrap(), stale);
    client.sync(&mut server);
    assert!(!server.window_interacting());
    let serial = serial(&mut client, &mut server, &events);
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert!(server.window_interacting());
    keyboard::take(&events);
    server.set_keyboard_focus(Some(&other_id));
    client.sync(&mut server);
    assert!(!server.window_interacting());
    assert_eq!(
        server
            .state
            .keyboard
            .current_focus()
            .map(|surface| surface.id()),
        Some(other_id.surface.clone())
    );
    assert!(!events.lock().unwrap().iter().any(|event| matches!(event, keyboard::Event::Enter(surface, _, _) if *surface == native.surface.id().protocol_id())));
}
