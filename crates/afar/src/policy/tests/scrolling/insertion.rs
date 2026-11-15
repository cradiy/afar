use super::*;

#[test]
fn new_columns_fill_the_padded_work_area_without_changing_client_modes_or_squeezing_neighbors() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (320, 200));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(
        slot(&server, &a),
        Rectangle::new((8, 8).into(), (984, 584).into())
    );
    let b = client.window(&mut server, (400, 300));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((8, 8).into(), (984, 584).into())
    );
    assert_eq!(slot(&server, &a).size, (984, 584).into());
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(slot(&server, &a).loc, (8, 8).into());
    assert_eq!(slot(&server, &b).loc, (1000, 8).into());
    let constrained = client.window(&mut server, (320, 200));
    constrained.top.set_max_size(700, 0);
    constrained.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    output(&mut server, (1200, 700), 1.);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &constrained]);
    assert_eq!(slot(&server, &constrained).size, (700, 684).into());
    for window in [&a, &b] {
        assert_eq!(slot(&server, window).size, (1184, 684).into());
        assert_eq!(
            server.window(&window.id).unwrap().mode(),
            WindowMode::Normal
        );
        let states = &client.probe.toplevel_states[&window.top.id().protocol_id()];
        assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
        assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    }
}

#[test]
fn new_windows_open_next_to_the_focused_column_in_mapping_order() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let windows: Vec<_> = (0..6)
        .map(|_| client.window(&mut server, (100, 80)))
        .collect();
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &windows.iter().collect::<Vec<_>>(),
    );
    server.activate_window(&windows[1].id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    let next = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        slot(&server, &windows[1]).loc.x,
        0,
        "opening an application scrolled away from its launch column"
    );
    assert_eq!(slot(&server, &next).loc.x, 504);
    assert_eq!(slot(&server, &windows[2]).loc.x, 1008);
    let mut all: Vec<_> = windows.iter().collect();
    all.push(&next);
    settle(&mut client, &mut server, &all);
    server.activate_window(&windows[1].id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert!(slot(&server, &windows[1]).loc.x < slot(&server, &a).loc.x);
    assert!(slot(&server, &a).loc.x < slot(&server, &b).loc.x);
    assert!(slot(&server, &b).loc.x < slot(&server, &next).loc.x);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    for pair in windows.windows(2) {
        assert!(slot(&server, &pair[0]).loc.x < slot(&server, &pair[1]).loc.x);
    }
    all.extend([&a, &b]);
    settle(&mut client, &mut server, &all);
    assert!(all.iter().all(|window| slot(&server, window).size.w == 496));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((250., 300.).into(), InputTime::now());
    assert!(!pointer::press(&mut server, &policy, 0x110));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&windows[1].id));
}

#[test]
fn a_focused_dialog_anchors_new_windows_to_its_parent_column() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let dialog = client.window(&mut server, (80, 60));
    dialog.top.set_parent(Some(&b.top));
    let modal = client.probe.dialogs.as_ref().unwrap().get_xdg_dialog(
        &dialog.top,
        &client.queue.handle(),
        (),
    );
    modal.set_modal();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&dialog.id));
    let next = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert!(slot(&server, &b).loc.x < slot(&server, &next).loc.x);
    assert!(slot(&server, &next).loc.x < slot(&server, &c).loc.x);
    assert!(
        server
            .window(&dialog.id)
            .unwrap()
            .tiled_geometry()
            .is_none()
    );
    assert_eq!(server.window(&dialog.id).unwrap().parent(), Some(&b.id));
    settle(&mut client, &mut server, &[&a, &b, &c, &next]);
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&dialog.id));
}

#[test]
fn new_windows_follow_a_pending_fullscreen_return_to_its_original_group() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    let d = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c, &d]);
    server.activate_window(&b.id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    chord(&mut server, &mut policy, &[125, 26]);
    settle(&mut client, &mut server, &[&a, &b, &c, &d]);
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    chord(&mut server, &mut policy, &[125, 42, 38]);
    chord(&mut server, &mut policy, &[125, 42, 38]);
    assert!(slot(&server, &d).loc.x < slot(&server, &b).loc.x);
    chord(&mut server, &mut policy, &[125, 42, 33]);
    let next = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&b.id).unwrap().is_changing_mode());
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (496, 296));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c, &d, &next]);
    assert_eq!(slot(&server, &a).loc.x, slot(&server, &b).loc.x);
    assert_eq!(slot(&server, &b).loc.y, 304);
    assert!(slot(&server, &b).loc.x < slot(&server, &next).loc.x);
    assert!(
        slot(&server, &next).loc.x < slot(&server, &c).loc.x,
        "the application stayed beside the retired fullscreen column"
    );
    assert_eq!(server.keyboard_focus(), Some(&next.id));
}
