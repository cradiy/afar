use super::*;

fn place(server: &mut WaylandServer, window: &Native, point: (i32, i32)) {
    server.place_window(&window.id, point.into());
}

#[test]
fn coincident_centers_remain_reachable_with_default_directional_bindings_after_focus_raises() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, crate::config::Settings::defaults()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let first = client.window(&mut server, (100, 80));
    let middle = client.window(&mut server, (200, 120));
    let last = client.window(&mut server, (100, 80));
    let right = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    place(&mut server, &right, (600, 260));

    // The default centering policy gives the other three windows identical centers.
    // Activating each one changes stacking, so traversal needs a stable tie break.
    for (key, expected) in [
        (35, &last),
        (35, &middle),
        (37, &first),
        (37, &first),
        (36, &middle),
        (38, &last),
        (38, &right),
        (38, &right),
    ] {
        chord(&mut server, &mut policy, &[125, key]);
        assert_eq!(server.keyboard_focus(), Some(&expected.id));
    }
    server.set_window_minimized(&middle.id, true);
    server.activate_window(&last.id);
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&first.id));
    chord(&mut server, &mut policy, &[125, 38]);
    assert_eq!(server.keyboard_focus(), Some(&last.id));
    assert!(server.window(&middle.id).unwrap().is_minimized());

    first.surface.attach(None, 0, 0);
    first.surface.commit();
    client.sync(&mut server);
    first.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &first.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&first.id));
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&last.id));
}

#[test]
fn directions_prefer_aligned_neighbors_then_distance_and_frontmost_ties_without_wrapping() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1500, 1050), 1.5);
    let mut client = Client::new(&mut server);
    let origin = client.window(&mut server, (100, 80));
    let left = client.window(&mut server, (100, 80));
    let right = client.window(&mut server, (100, 80));
    let up = client.window(&mut server, (100, 80));
    let down = client.window(&mut server, (100, 80));
    let diagonal = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    for (window, point) in [
        (&origin, (300, 300)),
        (&left, (100, 300)),
        (&right, (600, 300)),
        (&up, (300, 80)),
        (&down, (300, 550)),
        (&diagonal, (410, 390)),
    ] {
        place(&mut server, window, point);
    }
    let geometry: Vec<_> = server
        .windows()
        .map(|window| (window.id().clone(), window.location(), window.geometry()))
        .collect();
    for (key, expected) in [(35, &left), (36, &down), (37, &up), (38, &right)] {
        server.set_keyboard_focus(Some(&origin.id));
        chord(&mut server, &mut policy, &[56, key]);
        assert_eq!(server.keyboard_focus(), Some(&expected.id));
    }
    for (id, location, size) in geometry {
        assert_eq!(
            (
                server.window(&id).unwrap().location(),
                server.window(&id).unwrap().geometry()
            ),
            (location, size)
        );
    }
    server.set_keyboard_focus(Some(&left.id));
    chord(&mut server, &mut policy, &[56, 35]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    server.set_window_minimized(&right.id, true);
    server.set_keyboard_focus(Some(&origin.id));
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&diagonal.id));
    assert!(server.window(&right.id).unwrap().is_minimized());

    let near = client.window(&mut server, (100, 80));
    let tie = client.window(&mut server, (100, 80));
    place(&mut server, &near, (450, 300));
    place(&mut server, &tie, (450, 300));
    server.raise_window(&near.id);
    server.set_keyboard_focus(Some(&origin.id));
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&near.id));
    server.raise_window(&tie.id);
    server.set_keyboard_focus(Some(&origin.id));
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&tie.id));
}

#[test]
fn modal_candidates_use_their_own_geometry_and_newly_blocked_or_recreated_origins_are_retired() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let origin = client.window(&mut server, (80, 60));
    let parent = client.window(&mut server, (80, 60));
    let modal = client.window(&mut server, (80, 60));
    let left = client.window(&mut server, (80, 60));
    policy.reconcile_windows(&mut server, true);
    for (window, point) in [
        (&origin, (300, 300)),
        (&parent, (200, 300)),
        (&modal, (600, 300)),
        (&left, (20, 300)),
    ] {
        place(&mut server, window, point);
    }
    modal.top.set_parent(Some(&parent.top));
    let hint = client.probe.dialogs.as_ref().unwrap().get_xdg_dialog(
        &modal.top,
        &client.queue.handle(),
        (),
    );
    hint.set_modal();
    client.sync(&mut server);
    server.set_keyboard_focus(Some(&origin.id));
    chord(&mut server, &mut policy, &[56, 35]);
    assert_eq!(
        server.keyboard_focus(),
        Some(&left.id),
        "parent geometry redirected a leftward request to a rightward dialog"
    );
    server.set_keyboard_focus(Some(&origin.id));
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&modal.id));
    server.set_window_minimized(&modal.id, true);
    server.set_keyboard_focus(Some(&origin.id));
    chord(&mut server, &mut policy, &[56, 35]);
    assert_eq!(server.keyboard_focus(), Some(&parent.id));
    assert!(server.window(&modal.id).unwrap().is_minimized());

    server.set_keyboard_focus(Some(&origin.id));
    for key in [56, 38] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Pressed, InputTime::now());
    }
    server.set_window_minimized(&modal.id, false);
    modal.top.set_parent(Some(&origin.top));
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&modal.id));
    assert!(!policy.dispatch_shortcuts(&mut server).unwrap());
    assert_eq!(server.keyboard_focus(), Some(&modal.id));
    for key in [38, 56] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Released, InputTime::now());
    }

    hint.destroy();
    client.sync(&mut server);
    server.set_keyboard_focus(Some(&origin.id));
    for key in [56, 38] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Pressed, InputTime::now());
    }
    origin.top.destroy();
    origin._xdg.destroy();
    origin.surface.destroy();
    client.sync(&mut server);
    let replacement = client.window(&mut server, (80, 60));
    place(&mut server, &replacement, (300, 300));
    server.set_keyboard_focus(Some(&replacement.id));
    assert!(!policy.dispatch_shortcuts(&mut server).unwrap());
    assert_eq!(server.keyboard_focus(), Some(&replacement.id));
    for key in [38, 56] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Released, InputTime::now());
    }
}

#[test]
fn directional_bindings_preserve_inhibition_and_caps_lock_at_extreme_coordinates() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (32, 16));
    let middle = client.window(&mut server, (32, 16));
    let right = client.window(&mut server, (32, 16));
    policy.reconcile_windows(&mut server, true);
    for (window, point) in [
        (&left, (i32::MIN + 64, -4)),
        (&middle, (0, -4)),
        (&right, (i32::MAX - 64, -4)),
    ] {
        place(&mut server, window, point);
    }
    server.set_keyboard_focus(Some(&left.id));
    chord(&mut server, &mut policy, &[58]);
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&middle.id));
    server.set_keyboard_focus(Some(&left.id));
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &left.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    chord(&mut server, &mut policy, &[56, 42, 88]);
    chord(&mut server, &mut policy, &[56, 38]);
    assert_eq!(server.keyboard_focus(), Some(&middle.id));
    server.set_keyboard_focus(Some(&left.id));
    chord(&mut server, &mut policy, &[56, 42, 38]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    inhibitor.destroy();
    client.sync(&mut server);
}
