use super::*;

#[test]
fn batched_admission_follows_mapping_order_and_remapping_appends_a_fresh_membership() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    let mut a = Client::new(&mut server);
    let mut b = Client::new(&mut server);
    let mut windows = Vec::new();
    for index in 0..12 {
        let client = if index % 2 == 0 { &mut a } else { &mut b };
        windows.push(client.window(&mut server, (100, 80)));
    }
    let mut expected: Vec<_> = windows.iter().map(|window| window.id.clone()).collect();
    windows[3].top.destroy();
    windows[3]._xdg.destroy();
    windows[3].surface.destroy();
    b.sync(&mut server);
    expected.remove(3);
    windows[4].surface.attach(None, 0, 0);
    windows[4].surface.commit();
    a.sync(&mut server);
    expected.retain(|id| *id != windows[4].id);
    windows[0].surface.attach(None, 0, 0);
    windows[0].surface.commit();
    a.sync(&mut server);
    windows[0].surface.commit();
    a.sync(&mut server);
    a.commit(&mut server, &windows[0].surface, (100, 80));
    expected.remove(0);
    expected.push(windows[0].id.clone());

    // No placement policy ran while these clients mapped without an output.
    output(&mut server, (1000, 700), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_cycle(&mut server, &mut policy, &expected);
    assert_eq!(server.keyboard_focus(), expected.last());
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), expected.first());
    chord(&mut server, &mut policy, &[56, 42, 64]);
    assert_eq!(server.keyboard_focus(), expected.last());

    windows[4].surface.commit();
    a.sync(&mut server);
    a.commit(&mut server, &windows[4].surface, (100, 80));
    expected.push(windows[4].id.clone());
    policy.reconcile_windows(&mut server, true);
    assert_cycle(&mut server, &mut policy, &expected);
    assert_eq!(server.keyboard_focus(), Some(&windows[4].id));

    // The owner can observe an unmap and remap in the same dispatch interval.
    windows[0].surface.attach(None, 0, 0);
    windows[0].surface.commit();
    a.sync(&mut server);
    windows[0].surface.commit();
    a.sync(&mut server);
    a.commit(&mut server, &windows[0].surface, (100, 80));
    expected.retain(|id| *id != windows[0].id);
    expected.push(windows[0].id.clone());
    policy.reconcile_windows(&mut server, true);
    assert_cycle(&mut server, &mut policy, &expected);
    assert_eq!(server.keyboard_focus(), Some(&windows[0].id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), expected.first());
}

#[test]
fn preplaced_mappings_join_keyboard_order_without_losing_their_drag_placement() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    assert!(server.place_window(&a.id, (10, 20).into()));
    assert!(server.place_window(&b.id, (170, 60).into()));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((10, 20).into())
    );
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((170, 60).into())
    );
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    // A detach/remap may be placed by the core before the policy observes it.
    a.surface.attach(None, 0, 0);
    a.surface.commit();
    client.sync(&mut server);
    a.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (100, 80));
    assert!(server.place_window(&a.id, (30, 40).into()));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((30, 40).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}

fn assert_cycle(server: &mut WaylandServer, policy: &mut FloatingPolicy, expected: &[WindowId]) {
    for window in expected {
        chord(server, policy, &[56, 64]);
        assert_eq!(server.keyboard_focus(), Some(window));
    }
}

#[test]
fn keyboard_cycling_uses_current_mapping_lifetimes_before_another_placement_pass() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    client.sync(&mut server);
    b.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (100, 80));
    assert!(server.place_window(&b.id, (170, 60).into()));
    server.set_keyboard_focus(Some(&a.id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    c.top.destroy();
    c._xdg.destroy();
    c.surface.destroy();
    client.sync(&mut server);
    server.set_keyboard_focus(Some(&a.id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    chord(&mut server, &mut policy, &[56, 42, 64]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
}
