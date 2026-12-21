use super::*;

mod outputs;

fn master(ratio: f64, gap: i32) -> Settings {
    Settings::parse(std::path::Path::new("layout.kdl"), &format!(
        "layout {{ default \"master-stack\"; padding {{ top 0; right 0; bottom 0; left 0; }}; master-stack {{ master-ratio {ratio:?}; gap {gap}; }} }}"
    )).unwrap()
}

fn slot(server: &WaylandServer, window: &Native) -> Rectangle<i32, Logical> {
    server.window(&window.id).unwrap().tiled_geometry().unwrap()
}

#[test]
fn configured_tiles_apply_real_sizes_and_switch_back_without_replacing_windows_or_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 10)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        slot(&server, &a),
        Rectangle::new((0, 0).into(), (594, 600).into())
    );
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((604, 0).into(), (396, 295).into())
    );
    assert_eq!(
        slot(&server, &c),
        Rectangle::new((604, 305).into(), (396, 295).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    let mappings: Vec<_> = server
        .mapped_windows()
        .map(|window| window.mapping().unwrap())
        .collect();
    client.sync(&mut server);
    for (window, size) in [(&a, (594, 600)), (&b, (396, 295)), (&c, (396, 295))] {
        client.commit(&mut server, &window.surface, size);
        assert_eq!(
            server.window(&window.id).unwrap().geometry().unwrap().size,
            size.into()
        );
    }
    let count = client.probe.sizes.len();
    for _ in 0..3 {
        policy.reconcile_windows(&mut server, true);
    }
    client.sync(&mut server);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "unchanged arrangements must not reconfigure compliant clients"
    );
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    client.sync(&mut server);
    for window in [&a, &b, &c] {
        client.commit(&mut server, &window.surface, (100, 80));
        assert!(
            server
                .window(&window.id)
                .unwrap()
                .tiled_geometry()
                .is_none()
        );
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some((450, 260).into())
        );
    }
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    assert_eq!(
        server
            .mapped_windows()
            .map(|window| window.mapping().unwrap())
            .collect::<Vec<_>>(),
        mappings
    );
}

#[test]
fn hidden_modes_keep_their_order_and_accept_layout_switches_without_forcing_a_restore() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.5, 0)).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (300, 400));
    client.commit(&mut server, &b.surface, (300, 400));
    assert!(server.change_window_mode(
        &b.id,
        afar_core::wayland::WindowModeAction::SetMaximized(true),
    ));
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (600, 400));
    policy.reconcile_windows(&mut server, true);
    assert!(
        policy
            .offer_configuration(&mut server, master(0.6, 0))
            .unwrap()
    );
    assert_eq!(
        slot(&server, &b),
        Rectangle::new((360, 0).into(), (240, 400).into())
    );
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((0, 0).into())
    );
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (360, 400));
    assert!(server.set_window_minimized(&a.id, true));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b), Rectangle::from_size((600, 400).into()));
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    assert!(server.window(&a.id).unwrap().is_minimized());
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Maximized);
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_none());
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (100, 80));
    b.top.unset_maximized();
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(100, 80)));
    client.commit(&mut server, &b.surface, (100, 80));
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((250, 160).into())
    );
    assert!(server.set_window_minimized(&a.id, false));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((250, 160).into())
    );
}

#[test]
fn an_impossible_insertion_retains_existing_tiles_until_explicit_layout_reselection() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.5, 0)).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 400));
    let b = client.window(&mut server, (400, 80));
    b.top.set_min_size(400, 1);
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 400).into()));
    assert!(server.window(&b.id).unwrap().is_constraint_floating());
    assert!(
        server.window_pending(&a.id).is_none(),
        "a refused insertion must not introduce a resize intent"
    );
    assert_eq!(
        server.window(&a.id).unwrap().geometry().unwrap().size,
        (600, 400).into()
    );
    server.take_placement_update();
    b.top.set_min_size(0, 0);
    b.surface.commit();
    client.sync(&mut server);
    assert!(
        server.take_placement_update(),
        "committed constraints must wake layout policy even when buffer dimensions stay unchanged"
    );
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&b.id).unwrap().is_constraint_floating());
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    client.sync(&mut server);
    assert!(!server.window(&b.id).unwrap().is_constraint_floating());
    assert!(
        policy
            .offer_configuration(&mut server, master(0.5, 0))
            .unwrap()
    );
    client.sync(&mut server);
    // Re-enter tiling before the old floating configure's buffer arrives.
    client.commit(&mut server, &a.surface, (100, 80));
    client.commit(&mut server, &a.surface, (300, 400));
    client.commit(&mut server, &b.surface, (300, 400));
    assert_eq!(slot(&server, &a).size, (300, 400).into());
    assert_eq!(slot(&server, &b).loc, (300, 0).into());
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 400).into()));
    assert!(!server.window(&b.id).unwrap().is_constraint_floating());
}

#[test]
fn a_live_move_defers_configuration_and_attached_windows_do_not_enter_the_tile_sequence() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (80, 60));
    b.top.set_parent(Some(&a.top));
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(server.set_keyboard_focus(Some(&a.id)));
    assert!(server.begin_keyboard_window_interaction(&a.id, KeyboardWindowOperation::Move));
    assert!(
        !policy
            .offer_configuration(&mut server, master(0.6, 8))
            .unwrap()
    );
    assert!(server.window(&a.id).unwrap().tiled_geometry().is_none());
    assert!(policy.configuration_deferred());
    assert!(server.finish_keyboard_window_interaction(&a.id));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(!policy.configuration_deferred());
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 400).into()));
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_none());
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 400));
    server.take_placement_update();
    b.top.set_parent(None);
    b.surface.commit();
    client.sync(&mut server);
    assert!(
        server.take_placement_update(),
        "parent membership changes must wake layout policy"
    );
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_some());
    b.top.set_parent(Some(&a.top));
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_none());
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 400).into()));
}

#[test]
fn a_refused_member_does_not_reject_later_compatible_windows_in_the_same_dispatch() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.5, 9)).unwrap();
    output(&mut server, (1001, 601), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (900, 80));
    b.top.set_min_size(900, 1);
    b.surface.commit();
    client.sync(&mut server);
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &a), Rectangle::from_size((496, 601).into()));
    assert!(server.window(&b.id).unwrap().is_constraint_floating());
    assert_eq!(
        slot(&server, &c),
        Rectangle::new((505, 0).into(), (496, 601).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&c.id));
}

fn floating_control(
    policy: &mut DesktopPolicy,
    server: &mut WaylandServer,
    handle: &str,
    floating: bool,
) -> Result<OperationOutcome, afar_control::Failure> {
    policy.execute_window_control(
        server,
        afar_control::Invocation {
            action: afar_control::Action::SetFloating { floating },
            target: Some(handle.to_owned()),
        },
    )
}

#[test]
fn super_v_and_explicit_controls_share_floating_override_and_preserve_it_across_layout_switches() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.5, 0)).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (300, 400));
    client.commit(&mut server, &b.surface, (300, 400));
    let handle = format!(
        "w{}",
        server.window(&b.id).unwrap().mapping_order().unwrap()
    );
    chord(&mut server, &mut policy, &[125, 47]);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 400));
    client.commit(&mut server, &b.surface, (100, 80));
    assert!(server.window(&b.id).unwrap().has_floating_override());
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((250, 160).into())
    );
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 400).into()));
    assert!(server.begin_keyboard_window_interaction(&b.id, KeyboardWindowOperation::Move));
    assert_eq!(
        policy
            .execute_window_control(
                &mut server,
                afar_control::Invocation {
                    action: afar_control::Action::ToggleFloating {},
                    target: Some(handle.clone()),
                }
            )
            .unwrap_err()
            .code,
        "busy"
    );
    assert!(server.window(&b.id).unwrap().has_floating_override());
    assert!(server.finish_keyboard_window_interaction(&b.id));
    assert_eq!(
        floating_control(&mut policy, &mut server, &handle, false).unwrap(),
        OperationOutcome::Accepted
    );
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (300, 400));
    client.commit(&mut server, &b.surface, (300, 400));
    assert!(!server.window(&b.id).unwrap().has_floating_override());
    assert_eq!(slot(&server, &b).loc, (300, 0).into());
    assert_eq!(
        floating_control(&mut policy, &mut server, &handle, false).unwrap(),
        OperationOutcome::Unchanged
    );
    chord(&mut server, &mut policy, &[125, 47]);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 400));
    client.commit(&mut server, &b.surface, (100, 80));
    assert!(server.place_window(&b.id, (10, 20).into()));
    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    assert!(
        policy
            .offer_configuration(&mut server, master(0.5, 0))
            .unwrap()
    );
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&b.id).unwrap().has_floating_override());
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_none());
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((10, 20).into())
    );
}

#[test]
fn rejected_rejoins_preserve_the_override_and_remapping_retires_its_previous_lifetime() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.5, 0)).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 400));
    let b = client.window(&mut server, (400, 80));
    b.top.set_min_size(400, 1);
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    let old = server.window(&b.id).unwrap().mapping().unwrap();
    let handle = format!(
        "w{}",
        server.window(&b.id).unwrap().mapping_order().unwrap()
    );
    assert_eq!(
        policy
            .execute_window_control(
                &mut server,
                afar_control::Invocation {
                    action: afar_control::Action::ToggleFloating {},
                    target: Some(handle.clone()),
                }
            )
            .unwrap_err()
            .code,
        "constraint_conflict"
    );
    assert!(server.window(&b.id).unwrap().is_constraint_floating());
    assert_eq!(
        floating_control(&mut policy, &mut server, &handle, true).unwrap(),
        OperationOutcome::Applied
    );
    assert_eq!(
        floating_control(&mut policy, &mut server, &handle, false)
            .unwrap_err()
            .code,
        "constraint_conflict"
    );
    assert!(server.window(&b.id).unwrap().has_floating_override());
    assert!(!server.window(&b.id).unwrap().is_constraint_floating());
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 400).into()));
    assert!(server.window_pending(&a.id).is_none());
    b.top.set_min_size(0, 0);
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&b.id).unwrap().has_floating_override());
    assert_eq!(
        floating_control(&mut policy, &mut server, &handle, false).unwrap(),
        OperationOutcome::Accepted
    );
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (300, 400));
    client.commit(&mut server, &b.surface, (300, 400));
    floating_control(&mut policy, &mut server, &handle, true).unwrap();
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    client.sync(&mut server);
    b.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_ne!(server.window(&b.id).unwrap().mapping(), Some(old));
    assert!(!server.window(&b.id).unwrap().has_floating_override());
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_some());
    assert_eq!(
        floating_control(&mut policy, &mut server, &handle, true)
            .unwrap_err()
            .code,
        "stale_target"
    );
}

#[test]
fn tile_pointer_drag_and_keyboard_reorder_preserve_restore_geometry_and_minimized_members() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 600));
    let restore = server.window(&a.id).unwrap().floating_geometry();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((200., 40.).into(), InputTime::now());
    // An application's own titlebar uses the same authenticated move path.
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    a.top._move(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
    );
    client.sync(&mut server);
    assert!(server.window_interacting());
    server.pointer_motion((800., 100.).into(), InputTime::now());
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((600, 60).into())
    );
    // A client can redraw during a grab without losing the drag or original tile.
    client.commit(&mut server, &a.surface, (600, 600));
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((600, 60).into())
    );
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 600).into()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b), Rectangle::from_size((600, 600).into()));
    assert_eq!(
        slot(&server, &a),
        Rectangle::new((600, 0).into(), (400, 600).into())
    );
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (400, 600));
    client.commit(&mut server, &b.surface, (600, 600));
    assert_eq!(server.window(&a.id).unwrap().floating_geometry(), restore);
    assert!(server.activate_window(&a.id));
    chord(&mut server, &mut policy, &[125, 42, 35]); // Super+Shift+H
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 600).into()));
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 600));
    chord(&mut server, &mut policy, &[125, 49]); // Super+N
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&a.id).unwrap().is_minimized());
    assert_eq!(slot(&server, &b), Rectangle::from_size((1000, 600).into()));
    chord(&mut server, &mut policy, &[125, 15]);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert!(!server.window(&a.id).unwrap().is_minimized());
    assert_eq!(slot(&server, &a), Rectangle::from_size((600, 600).into()));
    assert_eq!(server.window(&a.id).unwrap().floating_geometry(), restore);
}

#[test]
fn tile_drag_into_empty_space_snaps_back_and_invalid_reorder_never_floats_a_neighbor() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    a.top.set_min_size(500, 1);
    a.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 600));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    for destination in [(800., 100.), (-20., 100.)] {
        server.pointer_motion((200., 40.).into(), InputTime::now());
        server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
        assert!(pointer::press(&mut server, &policy, 0x110));
        server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
        server.pointer_motion(destination.into(), InputTime::now());
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        policy.reconcile_windows(&mut server, true);
        assert_eq!(slot(&server, &a), Rectangle::from_size((600, 600).into()));
        assert_eq!(
            server.window(&a.id).unwrap().location(),
            Some((0, 0).into())
        );
        assert!(server.window(&b.id).unwrap().tiled_geometry().is_some());
        assert!(!server.window(&a.id).unwrap().is_constraint_floating());
        assert!(!server.window(&b.id).unwrap().is_constraint_floating());
    }
}

#[test]
fn divider_resize_clamps_all_windows_coalesces_slow_clients_and_escape_restores_the_split() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    a.top.set_min_size(500, 1);
    b.top.set_min_size(250, 1);
    a.surface.commit();
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 600));
    let floating = server.window(&a.id).unwrap().floating_geometry();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((590., 400.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x111));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    let gesture = server.take_window_layout_resize().unwrap();
    let target = server.window(&a.id).unwrap().mapping().unwrap();
    let geometry = server.window(&a.id).unwrap().floating_geometry();
    assert_eq!(
        server.arrange_layout_resize(&gesture, |_| vec![WindowPlacement::FloatingOverride {
            target,
            geometry
        }]),
        Err(LayoutError::Operation(OperationError::Unsupported))
    );
    server.pointer_motion((990., 400.).into(), InputTime::now());
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    assert!(
        server.window_interacting(),
        "configuring a tile must not cancel its resize grab"
    );
    assert_eq!(slot(&server, &a).size.w, 750);
    assert_eq!(slot(&server, &b).size.w, 250);
    client.sync(&mut server);
    let count = client.probe.sizes.len();
    server.pointer_motion((390., 400.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    client.sync(&mut server);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "motion must coalesce behind the uncommitted size"
    );
    assert_eq!(slot(&server, &a).size.w, 500);
    client.commit(&mut server, &a.surface, (750, 600));
    client.commit(&mut server, &b.surface, (250, 600));
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (500, 600));
    client.commit(&mut server, &b.surface, (500, 600));
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    assert!(!server.window_interacting());
    assert_eq!(
        server.arrange_layout_resize(&gesture, |_| Vec::new()),
        Err(LayoutError::Operation(OperationError::Busy))
    );
    assert_eq!(slot(&server, &a).size.w, 500);
    assert_eq!(server.window(&a.id).unwrap().floating_geometry(), floating);
    server.pointer_motion((490., 400.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x111));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_motion((590., 400.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &a).size.w, 600);
    chord(&mut server, &mut policy, &[1]); // Escape cancels the whole layout resize.
    policy.recover_windows(&mut server);
    assert!(!server.window_interacting());
    assert_eq!(slot(&server, &a).size.w, 500);
    assert_eq!(slot(&server, &b).size.w, 500);
    assert_eq!(server.window(&a.id).unwrap().floating_geometry(), floating);
}

#[test]
fn client_stack_resize_preserves_neighbors_constraints_and_survives_reload_and_output_resize() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    c.top.set_min_size(1, 120);
    c.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 300));
    client.commit(&mut server, &c.surface, (400, 300));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((800., 290.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    b.top.resize(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
        xdg_toplevel::ResizeEdge::Bottom,
    );
    client.sync(&mut server);
    assert!(server.window_interacting());
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_motion((800., 550.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(slot(&server, &b).size.h, 480);
    assert_eq!(
        slot(&server, &c),
        Rectangle::new((600, 480).into(), (400, 120).into())
    );
    assert!(
        !policy
            .offer_configuration(&mut server, master(0.7, 0))
            .unwrap()
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    assert!(!policy.configuration_deferred());
    assert_eq!(slot(&server, &a).size.w, 700);
    assert_eq!(slot(&server, &b).size, (300, 480).into());
    assert_eq!(slot(&server, &c).size, (300, 120).into());
    output(&mut server, (1200, 900), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &a).size, (840, 900).into());
    assert_eq!(slot(&server, &b).size, (360, 720).into());
    assert_eq!(
        slot(&server, &c),
        Rectangle::new((840, 720).into(), (360, 180).into())
    );
    assert!(server.activate_window(&a.id));
    chord(&mut server, &mut policy, &[125, 42, 38]);
    assert_eq!(slot(&server, &b), Rectangle::from_size((840, 900).into()));
    assert_eq!(slot(&server, &a).size, (360, 720).into());
    assert_eq!(slot(&server, &c).size, (360, 180).into());
    let d = client.window(&mut server, (100, 100));
    d.top.set_min_size(1, 100);
    d.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &d).size, (360, 300).into());
    assert_eq!(slot(&server, &c).size, (360, 120).into());
}

#[test]
fn tiled_keyboard_resize_and_automation_share_geometry_and_cancel_without_leaking_text_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    c.top.set_min_size(1, 280);
    c.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 300));
    client.commit(&mut server, &c.surface, (400, 300));
    assert!(server.activate_window(&b.id));
    chord(&mut server, &mut policy, &[125, 13]); // Super+equal grows the focused stack width.
    assert_eq!(slot(&server, &a).size.w, 584);
    assert_eq!(slot(&server, &b).size.w, 416);
    let invoke = afar_control::Invocation::parse(
        afar_control::json!({
            "action":"window.resize", "args":{"dx":-16,"dy":0}
        })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    policy.execute_window_control(&mut server, invoke).unwrap();
    assert_eq!(slot(&server, &a).size.w, 600);
    assert_eq!(slot(&server, &b).size.w, 400);
    chord(&mut server, &mut policy, &[125, 42, 13]); // Super+plus grows the focused row.
    assert_eq!(slot(&server, &b).size.h, 316);
    assert_eq!(slot(&server, &c).size.h, 284);
    chord(&mut server, &mut policy, &[125, 29, 19]); // Super+Ctrl+R starts an owned resize.
    assert_eq!(
        server.keyboard_window_interaction(),
        Some((&b.id, KeyboardWindowOperation::Resize))
    );
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    chord(&mut server, &mut policy, &[105]); // Left moves the shared divider left.
    assert_eq!(slot(&server, &a).size.w, 584);
    chord(&mut server, &mut policy, &[29, 108]); // Ctrl+Down is one logical pixel.
    assert_eq!(slot(&server, &b).size.h, 317);
    chord(&mut server, &mut policy, &[42, 108]);
    assert_eq!(slot(&server, &b).size.h, 320);
    chord(&mut server, &mut policy, &[103]);
    assert_eq!(
        slot(&server, &b).size.h,
        304,
        "reversing after a clamped step must move immediately"
    );
    chord(&mut server, &mut policy, &[1]);
    policy.recover_windows(&mut server);
    assert!(server.keyboard_window_interaction().is_none());
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(slot(&server, &a).size.w, 600);
    assert_eq!(slot(&server, &b).size.h, 316);
    chord(&mut server, &mut policy, &[125, 29, 19]);
    chord(&mut server, &mut policy, &[108]);
    chord(&mut server, &mut policy, &[28]);
    policy.recover_windows(&mut server);
    assert!(server.keyboard_window_interaction().is_none());
    assert_eq!(slot(&server, &b).size.h, 320);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &b.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[125, 13]);
    assert_eq!(slot(&server, &b).size.w, 400);
    inhibitor.destroy();
}

#[test]
fn maximized_tile_titlebar_drag_restores_under_pointer_and_defers_early_drop_until_commit() {
    for early in [false, true] {
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
        output(&mut server, (1000, 600), 1.);
        let mut client = Client::new(&mut server);
        let a = client.window(&mut server, (100, 80));
        let b = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        client.sync(&mut server);
        client.commit(&mut server, &a.surface, (600, 600));
        client.commit(&mut server, &b.surface, (400, 600));
        let floating = server.window(&a.id).unwrap().floating_geometry();
        assert!(server.change_window_mode(
            &a.id,
            afar_core::wayland::WindowModeAction::SetMaximized(true),
        ));
        client.sync(&mut server);
        client.commit(&mut server, &a.surface, (1000, 600));
        let _pointer = client
            .probe
            .seat
            .as_ref()
            .unwrap()
            .get_pointer(&client.queue.handle(), ());
        client.sync(&mut server);
        server.pointer_motion((200., 20.).into(), InputTime::now());
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        client.sync(&mut server);
        a.top._move(
            client.probe.seat.as_ref().unwrap(),
            client.probe.button_serial.unwrap(),
        );
        client.sync(&mut server);
        assert!(server.window_interacting());
        server.pointer_motion((800., 100.).into(), InputTime::now());
        client.sync(&mut server);
        assert_eq!(client.probe.sizes.last(), Some(&(600, 600)));
        if early {
            server.pointer_button(0x110, ButtonState::Released, InputTime::now());
            policy.recover_windows(&mut server);
            assert!(policy.tile_drop.is_some());
            assert_eq!(slot(&server, &a).loc, (0, 0).into());
        }
        client.commit(&mut server, &a.surface, (600, 600));
        assert_eq!(
            server.window(&a.id).unwrap().location(),
            Some((680, 80).into())
        );
        if !early {
            server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        }
        policy.reconcile_windows(&mut server, true);
        assert!(policy.tile_drop.is_none());
        assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Normal);
        assert_eq!(slot(&server, &b), Rectangle::from_size((600, 600).into()));
        assert_eq!(
            slot(&server, &a),
            Rectangle::new((600, 0).into(), (400, 600).into())
        );
        assert_eq!(server.window(&a.id).unwrap().floating_geometry(), floating);
        client.sync(&mut server);
        client.commit(&mut server, &a.surface, (400, 600));
        client.commit(&mut server, &b.surface, (600, 600));
        assert_eq!(
            server.window(&a.id).unwrap().location(),
            Some((600, 0).into())
        );
    }
}

#[test]
fn cancelling_a_maximized_tile_restore_keeps_its_slot_and_discards_late_drop_after_unmap() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 0)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (600, 600));
    client.commit(&mut server, &b.surface, (400, 600));
    assert!(server.change_window_mode(
        &a.id,
        afar_core::wayland::WindowModeAction::SetMaximized(true),
    ));
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (1000, 600));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    for cancel in [true, false] {
        server.pointer_motion((200., 20.).into(), InputTime::now());
        server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
        assert!(pointer::press(&mut server, &policy, 0x110));
        server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
        server.pointer_motion((800., 100.).into(), InputTime::now());
        client.sync(&mut server);
        if cancel {
            chord(&mut server, &mut policy, &[1]);
            client.commit(&mut server, &a.surface, (600, 600));
            client.sync(&mut server);
            client.commit(&mut server, &a.surface, (1000, 600));
            policy.reconcile_windows(&mut server, true);
            assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Maximized);
            assert_eq!(slot(&server, &a), Rectangle::from_size((600, 600).into()));
            assert!(policy.tile_drop.is_none());
        } else {
            server.pointer_button(0x110, ButtonState::Released, InputTime::now());
            policy.recover_windows(&mut server);
            assert!(policy.tile_drop.is_some());
            a.surface.attach(None, 0, 0);
            a.surface.commit();
            client.sync(&mut server);
            policy.reconcile_windows(&mut server, true);
            assert!(policy.tile_drop.is_none());
            assert_eq!(slot(&server, &b), Rectangle::from_size((1000, 600).into()));
        }
    }
}

#[test]
fn deferred_initial_configure_pre_sizes_scrolling_windows_without_double_configure_or_slide() {
    let settings = Settings::parse(
        std::path::Path::new("layout.kdl"),
        r#"
        layout {
            default "scrolling"
            padding { top 0; right 0; bottom 0; left 0; }
            scrolling { column-width 0.5; gap 8; }
        }
        window-rules {
            rule app-id="wide-app" {
                column-width 0.75
            }
            rule app-id="float-app" {
                open-floating #true
                floating-size width=300 height=200
            }
        }
        "#,
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.enable_motion();
    server.defer_initial_configure();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);

    let spawn_empty = |client: &mut Client, server: &mut WaylandServer, app_id: &str| {
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&client.queue.handle(), ());
        let xdg = client
            .probe
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
        let top = xdg.get_toplevel(&client.queue.handle(), ());
        top.set_app_id(app_id.to_owned());
        surface.commit();
        client.sync(server);
        (surface, xdg, top)
    };

    // Normal tiled window in scrolling layout receives exact 50% column size on first configure.
    let (s1, _x1, t1) = spawn_empty(&mut client, &mut server, "solor-app");
    assert!(
        client.probe.sizes.is_empty(),
        "deferred initial configure must wait for policy reconciliation"
    );
    assert_eq!(server.pending_initial_configure_windows().len(), 1);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes, [(496, 600)]);
    let states = &client.probe.toplevel_states[&t1.id().protocol_id()];
    assert!(states.contains(&(xdg_toplevel::State::TiledLeft as u32)));

    // Client renders its very first buffer at the pre-configured size: activation
    // may notify Activated state, but no resize configure is sent and no
    // center-to-slot slide animation starts.
    let resizes_after_initial = client.probe.resizes;
    client.commit(&mut server, &s1, (496, 600));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(
        client.probe.resizes, resizes_after_initial,
        "mapping at the pre-configured tiled size must not change configured size"
    );
    assert!(
        client.probe.sizes.iter().all(|size| *size == (496, 600)),
        "unexpected size configure after pre-sized initial map: {:?}",
        client.probe.sizes
    );
    let win_id = server.mapped_windows().next().unwrap().id().clone();
    let win = server.window(&win_id).unwrap();
    assert_eq!(
        win.tiled_geometry(),
        Some(Rectangle::new((0, 0).into(), (496, 600).into()))
    );
    // First sample starts uniform PopIn centered on (0, 0) rather than sliding from screen center.
    let start = Instant::now();
    server.advance_motion(start);
    let pop_loc = server.window(&win_id).unwrap().displayed_location().unwrap();
    assert!(
        pop_loc.x.abs() < 20. && pop_loc.y.abs() < 20.,
        "new tiled window must open in its slot instead of flying from screen center: {pop_loc:?}"
    );
    server.advance_motion(start + Duration::from_secs(1));
    assert_eq!(
        server.window(&win_id).unwrap().displayed_size(),
        Some((496., 600.).into())
    );
    assert_eq!(
        server.window(&win_id).unwrap().displayed_location(),
        Some((0., 0.).into())
    );

    // Window rule column-width 0.75 pre-sizes to round((1000 - 8) * 0.75) = 744.
    let (_s2, _x2, t2) = spawn_empty(&mut client, &mut server, "wide-app");
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last().copied(), Some((744, 600)));
    assert!(
        client.probe.toplevel_states[&t2.id().protocol_id()]
            .contains(&(xdg_toplevel::State::TiledLeft as u32))
    );

    // Window rule open-floating + floating-size pre-sizes without Tiled state.
    let (_s3, _x3, t3) = spawn_empty(&mut client, &mut server, "float-app");
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last().copied(), Some((300, 200)));
    assert!(
        !client.probe.toplevel_states[&t3.id().protocol_id()]
            .contains(&(xdg_toplevel::State::TiledLeft as u32))
    );
}

#[test]
fn deferred_initial_configure_pre_sizes_master_stack_respects_constraints_and_unblocks_without_outputs()
{
    let mut server = WaylandServer::new().unwrap();
    server.enable_motion();
    server.defer_initial_configure();
    let mut policy = DesktopPolicy::new(&mut server, master(0.6, 10)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let out = server.output_identity().unwrap();
    let mut client = Client::new(&mut server);

    let spawn_empty =
        |client: &mut Client, server: &mut WaylandServer, setup: fn(&xdg_toplevel::XdgToplevel)| {
            let surface = client
                .probe
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&client.queue.handle(), ());
            let xdg = client
                .probe
                .shell
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surface, &client.queue.handle(), ());
            let top = xdg.get_toplevel(&client.queue.handle(), ());
            setup(&top);
            surface.commit();
            client.sync(server);
            (surface, xdg, top)
        };

    // First master-stack window gets the full area (1000x600) in its initial configure.
    let (s1, _x1, t1) = spawn_empty(&mut client, &mut server, |_| {});
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes, [(1000, 600)]);
    assert!(
        client.probe.toplevel_states[&t1.id().protocol_id()]
            .contains(&(xdg_toplevel::State::TiledLeft as u32))
    );
    let resizes_after_w1 = client.probe.resizes;
    client.commit(&mut server, &s1, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.resizes, resizes_after_w1);
    assert!(client.probe.sizes.iter().all(|size| *size == (1000, 600)));

    // Second master-stack window gets the stack slot (396x600) in its initial configure.
    let (s2, _x2, t2) = spawn_empty(&mut client, &mut server, |_| {});
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(
        client.probe.configured_sizes.get(&t2.id().protocol_id()),
        Some(&(396, 600))
    );
    assert!(
        client.probe.toplevel_states[&t2.id().protocol_id()]
            .contains(&(xdg_toplevel::State::TiledLeft as u32))
    );
    let resizes_before_w2_map = client.probe.resizes;
    client.commit(&mut server, &s2, (396, 600));
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    // Only window 1 shrinks from 1000 to 594 (+1 resize); window 2 already matched 396x600.
    assert_eq!(client.probe.resizes, resizes_before_w2_map + 1);
    assert_eq!(
        client.probe.configured_sizes.get(&t1.id().protocol_id()),
        Some(&(594, 600))
    );
    assert_eq!(
        client.probe.configured_sizes.get(&t2.id().protocol_id()),
        Some(&(396, 600))
    );

    // Fixed-size window auto-floats: receives (0, 0) without Tiled state.
    let (_s3, _x3, t3) = spawn_empty(&mut client, &mut server, |top| {
        top.set_min_size(200, 150);
        top.set_max_size(200, 150);
    });
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last().copied(), Some((0, 0)));
    assert!(
        !client.probe.toplevel_states[&t3.id().protocol_id()]
            .contains(&(xdg_toplevel::State::TiledLeft as u32))
    );

    // Removing all outputs must still complete deferred initial configures so clients never hang.
    assert!(server.remove_output(&out));
    let (_s4, _x4, t4) = spawn_empty(&mut client, &mut server, |_| {});
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last().copied(), Some((0, 0)));
    assert!(
        !client.probe.toplevel_states[&t4.id().protocol_id()]
            .contains(&(xdg_toplevel::State::TiledLeft as u32))
    );
}
