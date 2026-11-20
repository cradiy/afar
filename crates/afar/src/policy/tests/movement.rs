use super::*;

fn position(server: &WaylandServer, window: &Native) -> Point<i32, Logical> {
    server.window(&window.id).unwrap().location().unwrap()
}

#[test]
fn movement_uses_logical_bounds_preserves_focus_and_stacking_and_honors_inhibition() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (900, 600).into(),
            scale: 1.5,
            location: (40, -20).into(),
        },
    );
    let mut client = Client::new(&mut server);
    let _first = client.window(&mut server, (100, 80));
    let second = client.window(&mut server, (200, 120));
    policy.reconcile_windows(&mut server, true);
    server.set_keyboard_focus(Some(&second.id));
    let initial = position(&server, &second);
    let stack: Vec<_> = server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect();
    for (key, expected) in [
        (106, initial + Point::from((32, 0))),
        (108, initial + Point::from((32, 32))),
        (105, initial + Point::from((0, 32))),
        (103, initial),
    ] {
        chord(&mut server, &mut policy, &[56, 42, key]);
        assert_eq!(position(&server, &second), expected);
        assert_eq!(
            server
                .window_under((expected + Point::from((1, 1))).to_f64())
                .unwrap()
                .window,
            second.id
        );
    }
    assert_eq!(server.keyboard_focus(), Some(&second.id));
    assert_eq!(
        server
            .stacked_windows()
            .map(|window| window.id().clone())
            .collect::<Vec<_>>(),
        stack
    );
    assert_eq!(
        server.window(&second.id).unwrap().geometry().unwrap().size,
        (200, 120).into()
    );
    server.place_window(&second.id, (439, 259).into());
    chord(&mut server, &mut policy, &[56, 42, 106]);
    chord(&mut server, &mut policy, &[56, 42, 108]);
    assert_eq!(position(&server, &second), (440, 260).into());
    server.place_window(&second.id, (41, -19).into());
    chord(&mut server, &mut policy, &[56, 42, 105]);
    chord(&mut server, &mut policy, &[56, 42, 103]);
    assert_eq!(position(&server, &second), (40, -20).into());

    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &second.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &second), (40, -20).into());
    inhibitor.destroy();
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &second), (72, -20).into());
    client.commit(&mut server, &second.surface, (800, 500));
    chord(&mut server, &mut policy, &[56, 42, 108]);
    assert_eq!(
        position(&server, &second),
        (40, -20).into(),
        "oversized windows keep their top-left corner reachable"
    );
}

#[test]
fn movement_leaves_grabs_and_uncommitted_modes_in_control_and_never_retargets_stale_ids() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    server.pointer_motion((110., 110.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    window.top._move(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &window), (100, 100).into());
    assert!(server.pointer_grabbed());
    server.pointer_motion((120., 120.).into(), InputTime::now());
    assert_eq!(position(&server, &window), (110, 110).into());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());

    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    window.top.resize(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
        xdg_toplevel::ResizeEdge::BottomRight,
    );
    client.sync(&mut server);
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert!(server.window(&window.id).unwrap().is_resizing());
    chord(&mut server, &mut policy, &[56, 42, 108]);
    assert_eq!(
        position(&server, &window),
        (110, 110).into(),
        "the final resize configure must commit before keyboard movement"
    );
    client.commit(&mut server, &window.surface, (100, 80));
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &window), (142, 110).into());

    window.top.set_maximized();
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &window), (142, 110).into());
    client.commit(&mut server, &window.surface, (1000, 700));
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &window), (0, 0).into());
    window.top.unset_maximized();
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &window), (0, 0).into());
    client.commit(&mut server, &window.surface, (100, 80));
    chord(&mut server, &mut policy, &[56, 42, 106]);
    assert_eq!(position(&server, &window), (174, 110).into());
    window.top.set_fullscreen(None);
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (1000, 700));
    chord(&mut server, &mut policy, &[56, 42, 108]);
    assert_eq!(position(&server, &window), (0, 0).into());

    // Retire a captured target before the owner drains its binding intent.
    for key in [56, 42, 106] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Pressed, InputTime::now());
    }

    window.surface.attach(None, 0, 0);
    window.surface.commit();
    client.sync(&mut server);
    let fresh = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let before = position(&server, &fresh);
    assert!(!policy.dispatch_shortcuts(&mut server).unwrap());
    for key in [56, 42, 106] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Released, InputTime::now());
    }
    assert_eq!(position(&server, &fresh), before);
    assert_eq!(server.keyboard_focus(), Some(&fresh.id));
}
