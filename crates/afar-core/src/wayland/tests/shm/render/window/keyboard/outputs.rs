use super::*;

#[test]
fn accepted_window_focus_routes_the_output_but_hover_rejected_focus_and_focus_clear_do_not() {
    let mut server = WaylandServer::new().unwrap();
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 4).into(),
        location: (0, 0).into(),
        scale: 1.,
        refresh_millihertz: 0,
    };
    server.publish_output(OutputDescription::nested(), configuration);
    let first = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (left, _left_buffer, left_id) = placed(&mut client, &mut server);
    let second = super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            location: (8, 0).into(),
            ..configuration
        },
    );
    server.select_output(&second);
    let (right, _right_buffer, right_id) = placed(&mut client, &mut server);
    server.place_window(&right_id, (8, 0).into());
    let (_keyboard, events) = bind(&mut client, &mut server);
    let (_pointer, _) = super::super::pointer::bind(&mut client, &mut server);
    assert!(server.set_keyboard_focus(Some(&left_id)));
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(first.clone()));
    server.pointer_motion((8.5, 0.5).into(), InputTime::now());
    client.sync(&mut server);
    assert_eq!(
        server.pointer_focus(),
        Some(client.server_surface(&server, &right.surface).id())
    );
    assert_eq!(server.keyboard_focus(), Some(&left_id));
    assert_eq!(server.output_identity(), Some(first.clone()));
    server.set_window_minimized(&right_id, true);
    assert!(!server.set_keyboard_focus(Some(&right_id)));
    assert_eq!(server.output_identity(), Some(first.clone()));
    server.set_window_minimized(&right_id, false);
    take(&events);
    assert!(server.set_keyboard_focus(Some(&right_id)));
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(second.clone()));
    let delivered = take(&events);
    assert!(delivered.iter().any(|event| matches!(event, Event::Leave(surface, _) if *surface == left.surface.id().protocol_id())));
    assert!(delivered.iter().any(|event| matches!(event, Event::Enter(surface, _, _) if *surface == right.surface.id().protocol_id())));
    server.select_output(&first);
    assert!(server.set_keyboard_focus(Some(&right_id)));
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(second.clone()));
    assert!(
        take(&events).is_empty(),
        "reselecting an already focused window must not duplicate keyboard enter"
    );
    let new = Native::new(&client);
    let buffer = pixels(&client, 1);
    new.map(&mut client, &mut server, &buffer);
    assert_eq!(
        server
            .window(&new.id(&server, &client))
            .unwrap()
            .output_identity(),
        Some(second.clone())
    );
    assert!(server.set_keyboard_focus(None));
    assert_eq!(server.output_identity(), Some(second.clone()));
    assert!(server.set_keyboard_focus(Some(&left_id)));
    assert!(server.set_keyboard_focus(Some(&right_id)));
    assert!(server.remove_output(&second));
    assert!(server.keyboard_focus().is_none());
    assert_eq!(server.output_identity(), Some(first.clone()));
    assert!(!server.set_keyboard_focus(Some(&right_id)));
    assert_eq!(server.output_identity(), Some(first));
}
