use super::*;

fn settings() -> Settings {
    let mut settings = unpadded_settings();
    settings.layout.column_width = 0.25;
    settings
}

fn begin(server: &mut WaylandServer, policy: &mut DesktopPolicy, window: &Native) {
    let slot = slot(server, window);
    server.pointer_motion(
        (
            f64::from(slot.loc.x + slot.size.w / 2),
            f64::from(slot.loc.y + slot.size.h / 2),
        )
            .into(),
        InputTime::now(),
    );
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(server, policy, 0x110));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    policy.dispatch_shortcuts(server).unwrap();
}

fn release(server: &mut WaylandServer, policy: &mut DesktopPolicy) {
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(server).unwrap();
    policy.reconcile_windows(server, true);
}

#[test]
fn resizing_a_moving_tile_holds_its_displayed_anchor_until_release() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    server.enable_motion();
    chord(&mut server, &mut policy, &[125, 46]);
    let visible = server.window(&b.id).unwrap().displayed_location().unwrap();
    server.pointer_motion(
        visible + smithay::utils::Point::from((200., 300.)),
        InputTime::now(),
    );
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x111));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    server.pointer_motion(
        visible + smithay::utils::Point::from((240., 300.)),
        InputTime::now(),
    );
    policy.dispatch_shortcuts(&mut server).unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &b).size.w, 288);
    assert_eq!(
        server.window(&b.id).unwrap().displayed_location().unwrap(),
        visible
    );
    server.advance_motion(Instant::now() + Duration::from_secs(1));
    assert_eq!(
        server.window(&b.id).unwrap().displayed_location().unwrap(),
        visible
    );
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
    assert_eq!(
        server.window(&b.id).unwrap().displayed_location().unwrap(),
        server.window(&b.id).unwrap().location().unwrap().to_f64()
    );
}

#[test]
fn dropping_onto_a_moving_column_uses_its_displayed_slot() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let visible_b = server.window(&b.id).unwrap().displayed_location().unwrap();
    server.enable_motion();
    chord(&mut server, &mut policy, &[125, 46]);
    let visible_a = server.window(&a.id).unwrap().displayed_location().unwrap();
    server.pointer_motion(
        visible_a + smithay::utils::Point::from((124., 300.)),
        InputTime::now(),
    );
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(&mut server, &policy, 0x110));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    server.pointer_motion(
        visible_b + smithay::utils::Point::from((124., 60.)),
        InputTime::now(),
    );
    policy.dispatch_shortcuts(&mut server).unwrap();
    release(&mut server, &mut policy);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &a).loc.x, slot(&server, &b).loc.x);
    assert!(slot(&server, &a).loc.y < slot(&server, &b).loc.y);
    assert_ne!(slot(&server, &a).loc.x, slot(&server, &c).loc.x);
}

#[test]
fn pointer_drops_insert_columns_and_rows_and_preview_does_not_configure_clients() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let original = [slot(&server, &a), slot(&server, &b), slot(&server, &c)];
    begin(&mut server, &mut policy, &c);
    client.sync(&mut server);
    let configures = client.probe.sizes.len();
    for point in [(10., 200.), (12., 210.), (15., 220.)] {
        server.pointer_motion(point.into(), InputTime::now());
        policy.dispatch_shortcuts(&mut server).unwrap();
    }
    client.sync(&mut server);
    assert_eq!(
        [slot(&server, &a), slot(&server, &b), slot(&server, &c)],
        original
    );
    assert_eq!(
        client.probe.sizes.len(),
        configures,
        "preview resized a client before the drop"
    );
    release(&mut server, &mut policy);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert!(slot(&server, &c).loc.x < slot(&server, &a).loc.x);
    assert!(
        slot(&server, &a).loc.x < slot(&server, &b).loc.x,
        "insertion must preserve the other columns' relative order"
    );
    assert_eq!(slot(&server, &c).size, (248, 600).into());
    begin(&mut server, &mut policy, &c);
    let b_slot = slot(&server, &b);
    server.pointer_motion(
        (f64::from(b_slot.loc.x + 100), 100.).into(),
        InputTime::now(),
    );
    policy.dispatch_shortcuts(&mut server).unwrap();
    release(&mut server, &mut policy);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &c).loc.x, slot(&server, &b).loc.x);
    assert!(slot(&server, &c).loc.y < slot(&server, &b).loc.y);
    assert_eq!(slot(&server, &c).size, (248, 296).into());
    begin(&mut server, &mut policy, &b);
    let c_slot = slot(&server, &c);
    server.pointer_motion(
        (f64::from(c_slot.loc.x + 100), 60.).into(),
        InputTime::now(),
    );
    policy.dispatch_shortcuts(&mut server).unwrap();
    release(&mut server, &mut policy);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert!(slot(&server, &b).loc.y < slot(&server, &c).loc.y);
    begin(&mut server, &mut policy, &b);
    server.pointer_motion((5., 200.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    release(&mut server, &mut policy);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert!(slot(&server, &b).loc.x < slot(&server, &a).loc.x);
    assert!(slot(&server, &a).loc.x < slot(&server, &c).loc.x);
    assert_eq!(slot(&server, &c).size, (248, 600).into());
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert!(
        client.probe.buttons.is_empty(),
        "an owner drag leaked pointer buttons into clients"
    );
}

#[test]
fn rejected_and_cancelled_insertions_restore_order_and_do_not_send_partial_configures() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 350));
    let c = client.window(&mut server, (100, 350));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    b.top.set_min_size(0, 350);
    b.surface.commit();
    c.top.set_min_size(0, 350);
    c.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let before = [slot(&server, &a), slot(&server, &b), slot(&server, &c)];
    begin(&mut server, &mut policy, &c);
    client.sync(&mut server);
    let count = client.probe.sizes.len();
    server.pointer_motion((350., 100.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    release(&mut server, &mut policy);
    client.sync(&mut server);
    assert_eq!(
        client.probe.sizes.len(),
        count,
        "a rejected insertion sent partial resizing configures"
    );
    assert_eq!(
        [slot(&server, &a), slot(&server, &b), slot(&server, &c)],
        before
    );
    assert_eq!(
        server.window(&c.id).unwrap().location(),
        Some(before[2].loc)
    );
    begin(&mut server, &mut policy, &c);
    server.pointer_motion((10., 200.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    chord(&mut server, &mut policy, &[1]);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        [slot(&server, &a), slot(&server, &b), slot(&server, &c)],
        before
    );
    assert!(server.window_pointer_move().is_none());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    begin(&mut server, &mut policy, &c);
    server.pointer_motion((10., 200.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    release(&mut server, &mut policy);
    assert!(
        slot(&server, &c).loc.x < slot(&server, &a).loc.x,
        "a rejected or cancelled preview corrupted the next valid drop"
    );
}

#[test]
fn disconnecting_the_preview_target_during_a_grab_leaves_the_source_reachable() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut target_client = Client::new(&mut server);
    let target = target_client.window(&mut server, (100, 80));
    let mut client = Client::new(&mut server);
    let source = client.window(&mut server, (100, 80));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    policy.reconcile_windows(&mut server, true);
    target_client.sync(&mut server);
    target_client.commit(&mut server, &target.surface, (248, 600));
    settle(&mut client, &mut server, &[&source]);
    begin(&mut server, &mut policy, &source);
    server.pointer_motion((100., 100.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    drop(target_client);
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    release(&mut server, &mut policy);
    assert!(server.window(&target.id).is_none());
    assert_eq!(slot(&server, &source).loc, (0, 0).into());
    assert_eq!(server.keyboard_focus(), Some(&source.id));
    assert!(!server.window_interacting());
}
