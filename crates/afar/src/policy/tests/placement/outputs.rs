use super::*;
use crate::policy::tests::output_layout::second;

#[test]
fn initial_placement_and_transient_centering_follow_assignment_instead_of_the_selected_head() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let first = server.output_identity().unwrap();
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (200, 100));
    let second = second(&mut server);
    assert!(server.select_output(&second));
    let right = client.window(&mut server, (300, 200));
    assert!(server.select_output(&first));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &left), (400, 250).into());
    assert_eq!(position(&server, &right), (1450, 250).into());
    server.select_output(&first);
    let child = client.window_with(&mut server, (80, 60), |top| {
        top.set_parent(Some(&right.top))
    });
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&child.id).unwrap().output_identity(),
        Some(second.clone())
    );
    assert_eq!(position(&server, &child), (1560, 320).into());
    assert_eq!(position(&server, &left), (400, 250).into());
    assert_eq!(server.output_identity(), Some(second));
}

#[test]
fn recovery_retains_pending_resizes_and_only_a_changed_heads_normal_windows_are_repositioned() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let first = server.output_identity().unwrap();
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (200, 100));
    let second = second(&mut server);
    server.select_output(&second);
    let right = client.window(&mut server, (300, 200));
    policy.reconcile_windows(&mut server, true);
    assert!(server.place_window(&left.id, (700, 450).into()));
    assert!(server.place_window(&right.id, (1700, 450).into()));
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &second)
        .unwrap()
        .1;
    assert!(server.replace_output(
        &second,
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        configuration
    ));
    let second = server.window(&right.id).unwrap().output_identity().unwrap();
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        position(&server, &right),
        (1700, 450).into(),
        "replacing an instance without changing its work area must not initiate recovery"
    );
    server.select_output(&first);
    output(&mut server, (700, 400), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &left), (500, 300).into());
    assert_eq!(
        position(&server, &right),
        (1700, 450).into(),
        "changing another head must not re-clamp this ordinary floating window"
    );
    policy
        .request_window(
            &mut server,
            &right.id,
            WindowOperation::Resize((100, 50).into()),
        )
        .unwrap();
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &second)
        .unwrap()
        .1;
    assert!(server.configure_output(
        &second,
        OutputConfiguration {
            size: (1200, 800).into(),
            ..configuration
        }
    ));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &right), (1700, 450).into());
    client.sync(&mut server);
    client.commit(&mut server, &right.surface, (400, 250));
    policy.recover_windows(&mut server);
    assert_eq!(position(&server, &right), (1400, 250).into());
    assert_eq!(position(&server, &left), (500, 300).into());
    assert_eq!(server.keyboard_focus(), Some(&right.id));
    assert_eq!(server.output_identity(), Some(first));
}

#[test]
fn floating_controls_keyboard_move_and_top_edge_maximize_use_the_windows_own_work_area() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let first = server.output_identity().unwrap();
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (200, 100));
    let second = second(&mut server);
    server.select_output(&second);
    let right = client.window(&mut server, (240, 160));
    policy.reconcile_windows(&mut server, true);
    crate::policy::tests::output_layout::settle(&mut client, &mut server, &[&left, &right]);
    let left_slot = server.window(&left.id).unwrap().tiled_geometry();
    server.select_output(&first);
    policy
        .request_floating(&mut server, &right.id, Some(true))
        .unwrap();
    client.sync(&mut server);
    client.commit(&mut server, &right.surface, (240, 160));
    policy.recover_windows(&mut server);
    assert_eq!(position(&server, &right), (1480, 270).into());
    policy
        .move_relative(&mut server, &right.id, (i32::MAX, i32::MAX).into())
        .unwrap();
    assert_eq!(position(&server, &right), (1760, 440).into());
    chord(&mut server, &mut policy, &[125, 29, 50]);
    assert!(server.keyboard_window_interaction().is_some());
    chord(&mut server, &mut policy, &[105]);
    assert_eq!(position(&server, &right), (1744, 440).into());
    chord(&mut server, &mut policy, &[1]);
    assert_eq!(position(&server, &right), (1760, 440).into());
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((1800., 480.).into(), InputTime::now());
    assert!(server.begin_pointer_window_interaction(&right.id, 272, InputTime::now(), None));
    server.pointer_motion((1500., 101.).into(), InputTime::now());
    server.pointer_button(272, ButtonState::Released, InputTime::now());
    policy.recover_windows(&mut server);
    client.sync(&mut server);
    assert_eq!(
        server.window_pending(&right.id).unwrap().mode,
        WindowMode::Maximized
    );
    client.commit(&mut server, &right.surface, (800, 500));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&right.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(position(&server, &right), (1200, 100).into());
    assert_eq!(server.window(&left.id).unwrap().tiled_geometry(), left_slot);
    assert_eq!(server.window(&left.id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(server.output_identity(), Some(first));
}

#[test]
fn keyboard_and_pointer_tile_resize_choose_edges_in_the_source_heads_layout_area() {
    let settings = Settings::parse(std::path::Path::new("resize-output.kdl"), "layout { default \"master-stack\"; padding { top 0; right 0; bottom 0; left 0; }; master-stack { master-ratio 0.6; gap 10; }; }").unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 600), 1.);
    let first = server.output_identity().unwrap();
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (200, 100));
    let second = second(&mut server);
    server.select_output(&second);
    let right: [Native; 3] = std::array::from_fn(|_| client.window(&mut server, (100, 80)));
    policy.reconcile_windows(&mut server, true);
    let all = [&left, &right[0], &right[1], &right[2]];
    crate::policy::tests::output_layout::settle(&mut client, &mut server, &all);
    let left_slot = server.window(&left.id).unwrap().tiled_geometry();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.select_output(&first);
    server.pointer_motion((1660., 300.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(crate::policy::tests::pointer::press(
        &mut server,
        &policy,
        0x111
    ));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    server.pointer_motion((1710., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(
        server
            .window(&right[0].id)
            .unwrap()
            .tiled_geometry()
            .unwrap()
            .size
            .w,
        524
    );
    crate::policy::tests::output_layout::settle(&mut client, &mut server, &all);
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    crate::policy::tests::output_layout::settle(&mut client, &mut server, &all);
    chord(&mut server, &mut policy, &[125, 29, 19]);
    chord(&mut server, &mut policy, &[106]);
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(
        server
            .window(&right[0].id)
            .unwrap()
            .tiled_geometry()
            .unwrap()
            .size
            .w,
        540
    );
    chord(&mut server, &mut policy, &[1]);
    policy.recover_windows(&mut server);
    assert_eq!(
        server
            .window(&right[0].id)
            .unwrap()
            .tiled_geometry()
            .unwrap()
            .size
            .w,
        524
    );
    assert_eq!(server.window(&left.id).unwrap().tiled_geometry(), left_slot);
    assert_eq!(server.output_identity(), Some(second));
    assert!(!server.window_interacting());
}
