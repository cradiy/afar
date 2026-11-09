use super::*;

#[test]
fn keyboard_resizing_uses_logical_steps_and_recovers_actual_geometry_after_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (900, 600), 1.5);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (490, 310).into());
    window.top.set_min_size(80, 60);
    window.top.set_max_size(132, 112);
    window.surface.commit();
    client.sync(&mut server);
    for (key, size, position) in [
        (106, (132, 80), (468, 310)),
        (108, (132, 112), (468, 288)),
        (105, (100, 112), (468, 288)),
        (103, (100, 80), (468, 288)),
    ] {
        let before = server.window(&window.id).unwrap().geometry().unwrap();
        let location = server.window(&window.id).unwrap().location();
        chord(&mut server, &mut policy, &[56, 29, key]);
        client.sync(&mut server);
        assert_eq!(client.probe.sizes.last(), Some(&size));
        assert_eq!(server.window(&window.id).unwrap().geometry(), Some(before));
        assert!(server.window(&window.id).unwrap().is_resizing());
        chord(&mut server, &mut policy, &[56, 42, 106]);
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            location,
            "movement cannot cancel an uncommitted size intent"
        );
        client.commit(&mut server, &window.surface, size);
        policy.reconcile_windows(&mut server, true);
        assert!(!server.window(&window.id).unwrap().is_resizing());
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some(position.into())
        );
        assert_eq!(server.keyboard_focus(), Some(&window.id));
    }
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    let before = client.probe.sizes.len();
    chord(&mut server, &mut policy, &[56, 29, 106]);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.len(), before);
    assert!(!server.window(&window.id).unwrap().is_resizing());
    chord(&mut server, &mut policy, &[56, 42, 88]);
    chord(&mut server, &mut policy, &[56, 29, 106]);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(132, 80)));
    client.commit(&mut server, &window.surface, (132, 80));
    policy.reconcile_windows(&mut server, true);
    inhibitor.destroy();
    client.sync(&mut server);
    let count = client.probe.sizes.len();
    chord(&mut server, &mut policy, &[56, 29, 106]);
    client.sync(&mut server);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "a size constraint must not produce redundant configures"
    );
}

#[test]
fn a_deferred_resize_targets_its_captured_window_without_stealing_new_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let first = client.window(&mut server, (100, 80));
    let second = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.set_keyboard_focus(Some(&first.id));
    for key in [56, 29, 106] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Pressed, InputTime::now());
    }
    server.set_keyboard_focus(Some(&second.id));
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    for key in [106, 29, 56] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Released, InputTime::now());
    }
    assert!(server.window(&first.id).unwrap().is_resizing());
    assert!(!server.window(&second.id).unwrap().is_resizing());
    client.sync(&mut server);
    client.commit(&mut server, &first.surface, (132, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&second.id));
    assert_eq!(server.stacked_windows().next().unwrap().id(), &second.id);
    assert_eq!(
        server.window(&second.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
}
