use super::*;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;

#[test]
fn owner_move_consumes_its_press_all_captured_buttons_and_late_releases() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut client, &mut server);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    motion(&mut server, 11., 11.);
    client.sync(&mut server);
    pointer::take(&events);
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    motion(&mut server, 14., 16.);
    button(&mut server, 0x112, ButtonState::Pressed);
    button(&mut server, 0x112, ButtonState::Released);
    assert!(server.take_window_move_drop().is_none());
    button(&mut server, 0x111, ButtonState::Pressed);
    client.sync(&mut server);
    assert!(server.window_interacting() && server.pointer_grabbed());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((13, 15).into())
    );
    assert!(
        pointer::take(&events)
            .iter()
            .all(|event| !matches!(event, Event::Button(..) | Event::Motion(..)))
    );
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    let drop = server.take_window_move_drop().unwrap();
    assert_eq!(drop.window, id);
    assert_eq!(drop.start, (11., 11.).into());
    assert_eq!(drop.location, (14., 16.).into());
    assert!(server.take_window_move_drop().is_none());
    button(&mut server, 0x111, ButtonState::Released);
    client.sync(&mut server);
    assert!(
        !pointer::take(&events)
            .iter()
            .any(|event| matches!(event, Event::Button(..)))
    );
    button(&mut server, 0x110, ButtonState::Pressed);
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
    let buttons: Vec<_> = pointer::take(&events)
        .into_iter()
        .filter_map(|event| match event {
            Event::Button(button, state, _) => Some((button, state)),
            _ => None,
        })
        .collect();
    assert_eq!(
        buttons,
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released)
        ]
    );
}

#[test]
fn owner_resize_keeps_constraints_acknowledgements_and_the_opposite_corner_authoritative() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut client, &mut server);
    native.top.set_min_size(3, 3);
    native.top.set_max_size(6, 5);
    native.surface.commit();
    client.sync(&mut server);
    motion(&mut server, 11., 11.);
    assert!(server.begin_pointer_window_interaction(
        &id,
        0x111,
        InputTime::now(),
        Some(ResizeEdge::TopLeft)
    ));
    client.sync(&mut server);
    let first = latest(&native).0;
    let count = native.events.lock().unwrap().serials.len();
    motion(&mut server, 8., 9.);
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    native.xdg.ack_configure(first);
    client.sync(&mut server);
    let (serial, size, resizing) = latest(&native);
    assert_eq!(size, (6, 5));
    assert!(resizing);
    let _larger = commit_size(&native, &mut client, &mut server, serial, 6, 5);
    assert_eq!(server.window(&id).unwrap().location(), Some((8, 9).into()));
    button(&mut server, 0x111, ButtonState::Released);
    client.sync(&mut server);
    assert!(!latest(&native).2);
    assert!(server.take_window_move_drop().is_none());
    assert!(server.window(&id).unwrap().is_resizing());
    let final_serial = latest(&native).0;
    let _final = commit_size(&native, &mut client, &mut server, final_serial, 6, 5);
    assert!(!server.window(&id).unwrap().is_resizing());
    assert_eq!(server.window(&id).unwrap().location(), Some((8, 9).into()));
}

#[test]
fn owner_operations_reject_other_hits_and_cancel_without_delivering_orphan_releases() {
    for case in 0..4 {
        let mut server = WaylandServer::new().unwrap();
        let mut client = TestClient::connect(&mut server);
        let (native, _buffer, id) = placed(&mut client, &mut server);
        let mut other = TestClient::connect(&mut server);
        let (_other, _blue, other_id) = placed(&mut other, &mut server);
        server.place_window(&other_id, (20, 10).into());
        let (_pointer, events) = pointer::bind(&mut other, &mut server);
        motion(&mut server, 11., 11.);
        assert!(!server.begin_pointer_window_interaction(&other_id, 0x110, InputTime::now(), None));
        assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
        match case {
            0 => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
            }
            1 => {
                native.top.destroy();
                client.sync(&mut server);
            }
            2 => {
                server.set_input_active(false);
                server.set_input_active(true);
            }
            3 => {
                client.disconnect(&mut server);
            }
            _ => unreachable!(),
        }
        assert!(!server.window_interacting() && !server.pointer_grabbed());
        assert!(server.take_window_move_drop().is_none());
        motion(&mut server, 21., 11.);
        other.sync(&mut server);
        pointer::take(&events);
        button(&mut server, 0x110, ButtonState::Released);
        other.sync(&mut server);
        assert!(server.take_window_move_drop().is_none());
        assert!(
            !pointer::take(&events)
                .iter()
                .any(|event| matches!(event, Event::Button(..)))
        );
    }
}
