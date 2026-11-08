use super::*;

#[test]
fn batched_admission_follows_mapping_order_and_remapping_appends_a_fresh_membership() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server).unwrap();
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
    assert_eq!(policy.order, expected);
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
    assert_eq!(policy.order, expected);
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
    assert_eq!(policy.order, expected);
    assert_eq!(server.keyboard_focus(), Some(&windows[0].id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), expected.first());
}
