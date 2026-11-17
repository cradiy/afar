use super::*;

fn ready(policy: &DesktopPolicy, duration: Duration) -> bool {
    poll(
        &mut [PollFd::new(&policy.edge_scroll_fd(), PollFlags::IN)],
        Some(&Timespec::try_from(duration).unwrap()),
    )
    .unwrap()
        == 1
}

fn begin(server: &mut WaylandServer, policy: &mut DesktopPolicy, source: &Native) {
    let rect = slot(server, source);
    server.pointer_motion(
        (f64::from(rect.loc.x + rect.size.w / 2), 300.).into(),
        InputTime::now(),
    );
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(pointer::press(server, policy, 0x110));
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    policy.dispatch_shortcuts(server).unwrap();
}

fn tick(server: &mut WaylandServer, policy: &mut DesktopPolicy) {
    assert!(
        ready(policy, Duration::from_secs(2)),
        "a stationary edge pointer did not wake the policy"
    );
    policy.dispatch_shortcuts(server).unwrap();
    policy.recover_windows(server);
}

#[test]
fn stationary_edge_scroll_keeps_the_drag_under_the_pointer_and_reaches_offscreen_columns_without_resizing()
 {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, half_width_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let windows: Vec<_> = (0..5)
        .map(|_| client.window(&mut server, (100, 80)))
        .collect();
    let all: Vec<_> = windows.iter().collect();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &all);
    server.activate_window(&windows[0].id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    begin(&mut server, &mut policy, &windows[0]);
    server.pointer_motion((999., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    client.sync(&mut server);
    let resizes = client.probe.resizes;
    let dragged = server.window(&windows[0].id).unwrap().location();
    let deadline = Instant::now() + Duration::from_secs(6);
    while slot(&server, &windows[4]).loc.x > 504 {
        assert!(
            Instant::now() < deadline,
            "edge scroll never reached the last column"
        );
        tick(&mut server, &mut policy);
        assert_eq!(
            server.window(&windows[0].id).unwrap().location(),
            dragged,
            "viewport translation displaced the grabbed surface from the stationary pointer"
        );
    }
    assert_eq!(slot(&server, &windows[4]).loc.x, 504);
    assert!(
        !ready(&policy, Duration::from_millis(100)),
        "the viewport boundary kept an idle timer running"
    );
    client.sync(&mut server);
    assert_eq!(
        client.probe.resizes, resizes,
        "panning sent client resize requests"
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &all);
    assert_eq!(slot(&server, &windows[0]).loc.x, 504);
    assert!(slot(&server, &windows[4]).loc.x < slot(&server, &windows[0]).loc.x);
    for pair in windows[1..].windows(2) {
        assert!(slot(&server, &pair[0]).loc.x < slot(&server, &pair[1]).loc.x);
    }
    assert_eq!(server.keyboard_focus(), Some(&windows[0].id));
    assert!(client.probe.buttons.is_empty());
}

#[test]
fn leaving_the_edge_stops_wakeups_and_escape_restores_the_original_centered_viewport() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let windows: Vec<_> = (0..4)
        .map(|_| client.window(&mut server, (100, 80)))
        .collect();
    let all: Vec<_> = windows.iter().collect();
    let source = &windows[3];
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &all);
    chord(&mut server, &mut policy, &[125, 46]);
    let original: Vec<_> = all.iter().map(|window| slot(&server, window)).collect();
    begin(&mut server, &mut policy, source);
    server.pointer_motion((1., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    for _ in 0..4 {
        tick(&mut server, &mut policy);
    }
    assert!(slot(&server, source).loc.x > original[3].loc.x);
    server.pointer_motion((500., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    let stopped: Vec<_> = all.iter().map(|window| slot(&server, window)).collect();
    assert!(!ready(&policy, Duration::from_millis(100)));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(
        all.iter()
            .map(|window| slot(&server, window))
            .collect::<Vec<_>>(),
        stopped
    );
    chord(&mut server, &mut policy, &[1]);
    policy.recover_windows(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        all.iter()
            .map(|window| slot(&server, window))
            .collect::<Vec<_>>(),
        original,
        "cancellation lost the original offset or centered-column state"
    );
    assert!(!ready(&policy, Duration::from_millis(100)));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    server.pointer_motion((1., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(
        !ready(&policy, Duration::from_millis(100)),
        "an old edge gesture resumed without its pointer grab"
    );
}

#[test]
fn seat_pause_retires_edge_scroll_and_does_not_insert_a_cancelled_drag_on_resume() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let windows: Vec<_> = (0..4)
        .map(|_| client.window(&mut server, (100, 80)))
        .collect();
    let all: Vec<_> = windows.iter().collect();
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &all);
    chord(&mut server, &mut policy, &[125, 46]);
    let original: Vec<_> = all.iter().map(|window| slot(&server, window)).collect();
    begin(&mut server, &mut policy, &windows[3]);
    server.pointer_motion((1., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    tick(&mut server, &mut policy);
    assert_ne!(slot(&server, &windows[0]), original[0]);
    server.set_input_active(false);
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    assert!(!ready(&policy, Duration::from_millis(100)));
    server.set_input_active(true);
    server.activate_window(&windows[3].id);
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.recover_windows(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        all.iter()
            .map(|window| slot(&server, window))
            .collect::<Vec<_>>(),
        original
    );
    assert!(!ready(&policy, Duration::from_millis(100)));
}

#[test]
fn output_removal_cancels_the_pan_timer_and_republishing_an_output_keeps_windows_reachable() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, unpadded_settings()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let windows: Vec<_> = (0..4)
        .map(|_| client.window(&mut server, (100, 80)))
        .collect();
    let all: Vec<_> = windows.iter().collect();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &all);
    server.activate_window(&windows[0].id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    begin(&mut server, &mut policy, &windows[0]);
    server.pointer_motion((999., 300.).into(), InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    tick(&mut server, &mut policy);
    assert!(slot(&server, &windows[0]).loc.x < 0);
    server.remove_output(&server.output_identity().unwrap());
    policy.reconcile_windows(&mut server, true);
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.recover_windows(&mut server);
    assert!(server.window_pointer_move().is_none());
    assert!(!ready(&policy, Duration::from_millis(100)));
    output(&mut server, (1200, 800), 1.25);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &all);
    let focused = server.keyboard_focus().unwrap();
    let window = server.window(focused).unwrap();
    let area = server.output_work_area().unwrap();
    assert!(area.contains(window.location().unwrap()));
    assert!(!ready(&policy, Duration::from_millis(100)));
}
