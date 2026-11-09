use super::*;

#[test]
fn minimized_windows_are_not_automatically_activated_but_keyboard_cycling_restores_them() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = FloatingPolicy::new(&mut server, interaction_settings()).unwrap();
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    window.top.set_minimized();
    client.sync(&mut server);
    output(&mut server, (600, 400), 1.);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&window.id).unwrap().is_minimized());
    assert!(server.keyboard_focus().is_none());
    assert_eq!(policy.order, std::slice::from_ref(&window.id));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    assert!(!server.window(&window.id).unwrap().is_minimized());
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 67]);
    assert!(!server.window(&window.id).unwrap().is_minimized());
    inhibitor.destroy();
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 67]);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&window.id).unwrap().is_minimized());
    assert!(server.keyboard_focus().is_none());
    output(&mut server, (120, 90), 1.);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&window.id).unwrap().is_minimized());
    chord(&mut server, &mut policy, &[56, 64]);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    let location = server.window(&window.id).unwrap().location().unwrap();
    assert!((0..=20).contains(&location.x) && (0..=10).contains(&location.y));
}
