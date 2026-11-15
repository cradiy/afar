use super::*;

fn center(
    policy: &mut DesktopPolicy,
    server: &mut WaylandServer,
    window: &Native,
) -> Result<OperationOutcome, afar_control::Failure> {
    let invocation = afar_control::Invocation::parse(
        afar_control::json!({
            "action": "layout.center_column", "args": {},
            "target": format!("w{}", server.window(&window.id).unwrap().mapping_order().unwrap())
        })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    policy.execute_window_control(server, invocation)
}

#[test]
fn first_and_last_columns_center_the_whole_strip_without_resizing_or_changing_focus() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, half_width_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let before = [slot(&server, &a), slot(&server, &b), slot(&server, &c)];
    center(&mut policy, &mut server, &a).unwrap();
    assert_eq!(slot(&server, &a).loc.x, 256);
    for (window, old) in [&a, &b, &c].into_iter().zip(before) {
        assert_eq!(slot(&server, window).size, old.size);
        assert_eq!(
            slot(&server, window).loc.x - slot(&server, &a).loc.x,
            old.loc.x - before[0].loc.x
        );
    }
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    client.sync(&mut server);
    let configures = client.probe.sizes.len();
    center(&mut policy, &mut server, &a).unwrap();
    client.sync(&mut server);
    assert_eq!(
        client.probe.sizes.len(),
        configures,
        "panning must not request a new client size"
    );
    client.commit(&mut server, &a.surface, (488, 584));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        slot(&server, &a).loc.x,
        256,
        "redraw must preserve leading blank space"
    );
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((300., 100.).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus().as_ref(),
        Some(server.window(&a.id).unwrap().surface_id())
    );
    assert!(server.window_under((100., 100.).into()).is_none());
    server.pointer_motion((100., 100.).into(), InputTime::now());
    assert!(server.pointer_focus().is_none());
    chord(&mut server, &mut policy, &[125, 46]);
    assert_eq!(slot(&server, &c).loc.x, 256);
    assert_eq!(slot(&server, &a).loc.x, -736);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        slot(&server, &c).loc.x,
        256,
        "redraw must preserve trailing blank space"
    );
    server.pointer_motion((300., 100.).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus().as_ref(),
        Some(server.window(&c.id).unwrap().surface_id())
    );
}

#[test]
fn row_navigation_preserves_centering_and_width_output_and_padding_changes_recenter_the_column() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, half_width_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    chord(&mut server, &mut policy, &[125, 26]);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let heights = [slot(&server, &b).size.h, slot(&server, &c).size.h];
    chord(&mut server, &mut policy, &[125, 46]);
    for (keys, focused) in [(&[125, 37][..], &b), (&[125, 36][..], &c)] {
        chord(&mut server, &mut policy, keys);
        assert_eq!(server.keyboard_focus(), Some(&focused.id));
        assert_eq!(slot(&server, &b).loc.x, 256);
        assert_eq!(slot(&server, &c).loc.x, 256);
    }
    chord(&mut server, &mut policy, &[125, 19]);
    chord(&mut server, &mut policy, &[125, 19]);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &b).loc.x, 337);
    assert_eq!(
        [slot(&server, &b).size.h, slot(&server, &c).size.h],
        heights
    );
    output(&mut server, (1600, 900), 1.25);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &c).loc.x, 430);
    let settings = Settings::parse(
        std::path::Path::new("center.kdl"),
        "layout { scrolling { column-width 0.5; }; padding { top 12; right 40; bottom 20; left 24; } }",
    )
    .unwrap();
    assert!(policy.offer_configuration(&mut server, settings).unwrap());
    settle(&mut client, &mut server, &[&a, &b, &c]);
    assert_eq!(slot(&server, &c).loc.x, 430);
    assert_eq!(slot(&server, &b).loc.x, 430);
    assert_eq!(slot(&server, &b).size.w, 403);
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(slot(&server, &a).loc.x, 24);
    chord(&mut server, &mut policy, &[125, 38]);
    assert_ne!(
        slot(&server, &c).loc.x,
        430,
        "returning to a column must not restore an old center request"
    );
}

#[test]
fn transient_children_pan_with_their_root_and_a_retired_column_does_not_center_its_replacement() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    center(&mut policy, &mut server, &a).unwrap();
    let child = client.window(&mut server, (80, 60));
    child.top.set_parent(Some(&a.top));
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &a).loc.x, 252);
    let relative =
        server.window(&child.id).unwrap().location().unwrap().x - slot(&server, &a).loc.x;
    // A focused child is not a tiled root; target its parent through IPC.
    policy
        .request_layout(
            &mut server,
            &a.id,
            crate::policy::layout::LayoutOperation::CycleWidth,
        )
        .unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).loc.x, 169);
    assert_eq!(
        server.window(&child.id).unwrap().location().unwrap().x - slot(&server, &a).loc.x,
        relative
    );
    assert_eq!(server.keyboard_focus(), Some(&child.id));
    child.top.destroy();
    child._xdg.destroy();
    child.surface.destroy();
    a.top.destroy();
    a._xdg.destroy();
    a.surface.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    let replacement = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&replacement]);
    assert_eq!(slot(&server, &replacement).loc.x, 0);
    replacement.top.set_min_size(1200, 0);
    replacement.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&replacement]);
    center(&mut policy, &mut server, &replacement).unwrap();
    assert_eq!(
        slot(&server, &replacement).loc.x,
        0,
        "an oversized column must remain left-aligned"
    );
}

#[test]
fn rejected_centering_does_not_leave_an_anchor_that_hides_the_focused_fullscreen_window() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    center(&mut policy, &mut server, &b).unwrap();
    chord(&mut server, &mut policy, &[125, 42, 33]);
    assert_eq!(
        center(&mut policy, &mut server, &a).unwrap_err().code,
        "busy"
    );
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((0, 0).into())
    );
    assert_eq!(
        center(&mut policy, &mut server, &b).unwrap_err().code,
        "unsupported_operation"
    );
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (496, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(slot(&server, &b).loc.x, 504);
    chord(&mut server, &mut policy, &[125, 50]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (1000, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        center(&mut policy, &mut server, &b).unwrap_err().code,
        "unsupported_operation"
    );
    chord(&mut server, &mut policy, &[125, 50]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (496, 600));
    policy.reconcile_windows(&mut server, true);
    center(&mut policy, &mut server, &b).unwrap();
    chord(&mut server, &mut policy, &[125, 47]);
    client.sync(&mut server);
    assert_eq!(
        center(&mut policy, &mut server, &b).unwrap_err().code,
        "unsupported_operation"
    );
}
