use super::*;

fn cycle(
    policy: &mut DesktopPolicy,
    server: &mut WaylandServer,
    window: &Native,
) -> Result<OperationOutcome, elara_control::Failure> {
    let invocation = elara_control::Invocation::parse(
        elara_control::json!({
            "action": "layout.cycle_width", "args": {},
            "target": format!("w{}", server.window(&window.id).unwrap().mapping_order().unwrap())
        })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    policy.execute_window_control(server, invocation)
}

fn join(policy: &mut DesktopPolicy, server: &mut WaylandServer, window: &Native) {
    policy
        .request_layout(
            server,
            &window.id,
            crate::policy::layout::LayoutOperation::Join(elara_control::HorizontalDirection::Left),
        )
        .unwrap();
}

#[test]
fn super_f_animates_width_and_position_together_across_commits_and_rapid_reversal() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    server.enable_motion();
    for (presses, target, committed, initial) in [(1, 1000, 1000, 496.), (3, 496, 496, 1000.)] {
        for _ in 0..presses {
            chord(&mut server, &mut policy, &[125, 33]);
        }
        client.sync(&mut server);
        assert_eq!(slot(&server, &b).size.w, target);
        assert_eq!(
            server.window(&b.id).unwrap().displayed_size().unwrap().w,
            initial
        );
        let start = Instant::now();
        assert!(server.advance_motion(start + Duration::from_millis(80)));
        let width = server.window(&b.id).unwrap().displayed_size().unwrap().w;
        let x = server
            .window(&b.id)
            .unwrap()
            .displayed_location()
            .unwrap()
            .x;
        assert!(width > 496. && width < 1000.);
        assert!(
            (x + width - 1000.).abs() < 0.01,
            "width and viewport translation ran on different timelines"
        );
        client.commit(&mut server, &b.surface, (committed, 600));
        assert!(server.window_pending(&b.id).is_none());
        assert_eq!(
            server.window(&b.id).unwrap().displayed_size().unwrap().w,
            width,
            "committing the new client buffer snapped the displayed width"
        );
        let states = &client.probe.toplevel_states[&b.top.id().protocol_id()];
        assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
        assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
        let configurations = client.probe.sizes.len();
        for frame in 5..30 {
            server.advance_motion(start + Duration::from_millis(frame * 20));
        }
        assert!(!server.advance_motion(start + Duration::from_secs(1)));
        client.sync(&mut server);
        assert_eq!(
            client.probe.sizes.len(),
            configurations,
            "size animation sent per-frame configures"
        );
        assert_eq!(
            server.window(&b.id).unwrap().displayed_size().unwrap().w,
            f64::from(target)
        );
    }
    chord(&mut server, &mut policy, &[125, 33]);
    client.sync(&mut server);
    let end = Instant::now() + Duration::from_secs(2);
    assert!(!server.advance_motion(end));
    assert!(server.window_pending(&b.id).is_some());
    assert_eq!(
        server.window(&b.id).unwrap().displayed_size().unwrap().w,
        1000.
    );
    client.commit(&mut server, &b.surface, (1000, 600));
    assert!(server.window_pending(&b.id).is_none());
    assert_eq!(
        server.window(&b.id).unwrap().displayed_size().unwrap().w,
        1000.
    );
    assert!(!server.advance_motion(end + Duration::from_millis(20)));
}

#[test]
fn repeated_width_commands_share_the_column_and_advance_before_client_commits() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    let c = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    join(&mut policy, &mut server, &c);
    settle(&mut client, &mut server, &[&a, &b, &c]);
    policy
        .request_window(&mut server, &c.id, WindowOperation::Resize((0, 40).into()))
        .unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    let before = [slot(&server, &b), slot(&server, &c)];
    // A real shortcut and IPC must use the same requested column width, even
    // while the client still presents the previous buffer.
    chord(&mut server, &mut policy, &[125, 19]);
    assert_eq!(slot(&server, &c).size.w, 661);
    client.sync(&mut server); // Ack the first width, without committing it yet.
    cycle(&mut policy, &mut server, &b).unwrap();
    assert_eq!(slot(&server, &c).size.w, 331);
    client.commit(&mut server, &c.surface, (661, before[1].size.h));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        slot(&server, &c).size.w,
        331,
        "an older buffer must not reset the chosen width"
    );
    cycle(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b, &c]);
    for (window, old) in [&b, &c].into_iter().zip(before) {
        assert_eq!(slot(&server, window).size, old.size);
        assert_eq!(slot(&server, window).loc.y, old.loc.y);
        let states = &client.probe.toplevel_states[&window.top.id().protocol_id()];
        assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
        assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    }
    assert_eq!(slot(&server, &a).size.w, 496);
    assert_eq!(server.keyboard_focus(), Some(&c.id));
}

#[test]
fn presets_skip_constraints_of_every_row_and_reject_without_partial_configures() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    join(&mut policy, &mut server, &b);
    settle(&mut client, &mut server, &[&a, &b]);
    a.top.set_max_size(600, 0);
    a.surface.commit();
    client.sync(&mut server);
    cycle(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(
        slot(&server, &a).size.w,
        331,
        "the wider preset violates the other row's maximum"
    );
    b.top.set_min_size(400, 0);
    b.surface.commit();
    client.sync(&mut server);
    cycle(&mut policy, &mut server, &b).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &b).size.w, 496);
    let mut settings = unpadded_settings();
    settings.width_presets = vec![0.25, 0.75];
    assert!(policy.offer_configuration(&mut server, settings).unwrap());
    let before = [slot(&server, &a), slot(&server, &b)];
    client.sync(&mut server);
    let configures = client.probe.sizes.len();
    assert_eq!(
        cycle(&mut policy, &mut server, &b).unwrap_err().code,
        "constraint_conflict"
    );
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.len(), configures);
    assert_eq!([slot(&server, &a), slot(&server, &b)], before);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}

#[test]
fn preset_ratios_survive_output_changes_and_reload_only_changes_future_cycles() {
    let mut settings = Settings::parse(std::path::Path::new("widths.kdl"), r#"
        layout { padding { top 0; right 0; bottom 0; left 0; }; scrolling { width-presets 0.25 0.5 0.75; } }
    "#).unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings.clone()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    chord(&mut server, &mut policy, &[125, 33]);
    cycle(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(
        slot(&server, &a).size.w,
        248,
        "full width wraps to the first preset"
    );
    output(&mut server, (1600, 900), 1.25);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 318);
    policy
        .request_window(&mut server, &a.id, WindowOperation::Resize((0, -16).into()))
        .unwrap();
    settle(&mut client, &mut server, &[&a]);
    output(&mut server, (1200, 800), 1.);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(
        slot(&server, &a).size.w,
        298,
        "vertical resize must preserve the width ratio"
    );
    settings.width_presets = vec![0.4, 0.6];
    assert!(policy.offer_configuration(&mut server, settings).unwrap());
    assert_eq!(slot(&server, &a).size.w, 298);
    cycle(&mut policy, &mut server, &a).unwrap();
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 477);
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 1200);
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&a]);
    assert_eq!(slot(&server, &a).size.w, 477);
    let normal = slot(&server, &a).size;
    // True fullscreen and maximization remain separate modes.
    for keys in [&[125, 42, 33][..], &[125, 50][..]] {
        chord(&mut server, &mut policy, keys);
        client.sync(&mut server);
        client.commit(&mut server, &a.surface, (1200, 800));
        policy.reconcile_windows(&mut server, true);
        let before = slot(&server, &a);
        assert_eq!(
            cycle(&mut policy, &mut server, &a).unwrap_err().code,
            "unsupported_operation"
        );
        assert_eq!(slot(&server, &a), before);
        chord(&mut server, &mut policy, keys);
        client.sync(&mut server);
        client.commit(&mut server, &a.surface, (normal.w, normal.h));
        policy.reconcile_windows(&mut server, true);
    }
}
