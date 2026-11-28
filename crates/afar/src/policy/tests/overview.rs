use super::switching::tap;
use super::*;
use smithay::backend::input::ButtonState;

fn overview_settings() -> Settings {
    Settings::parse(
        std::path::Path::new("<overview-test>"),
        "layout { default \"floating\"; }",
    )
    .unwrap()
}

#[test]
fn overview_toggles_filters_navigates_activates_minimized_and_handles_close_and_cancel() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, overview_settings()).unwrap();
    output(&mut server, (1280, 720), 1.);
    let mut client = Client::new(&mut server);
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    let alpha = client.window_with(&mut server, (320, 200), |top| {
        top.set_app_id("org.example.Alpha".into());
        top.set_title("Alpha Notes".into());
    });
    let beta = client.window_with(&mut server, (220, 320), |top| {
        top.set_app_id("org.example.Beta".into());
        top.set_title("Beta Terminal".into());
    });
    let gamma = client.window_with(&mut server, (280, 180), |top| {
        top.set_app_id("org.example.Gamma".into());
        top.set_title("Gamma Viewer".into());
    });
    policy.reconcile_windows(&mut server, true);
    server.place_window(&alpha.id, (40, 40).into());
    server.place_window(&beta.id, (400, 60).into());
    server.place_window(&gamma.id, (720, 80).into());

    // Minimize Beta; Overview must still show it and restore it on activation.
    commands::execute(&mut server, Command::SetMinimized(beta.id.clone(), true));
    assert!(server.window(&beta.id).unwrap().is_minimized());
    commands::execute(&mut server, Command::Focus(gamma.id.clone()));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&gamma.id));

    // Toggle open with Super+O (keycode for 'o' is 24).
    chord(&mut server, &mut policy, &[125, 24]);
    assert!(server.window_overview_visible());
    assert!(policy.overview.is_active());

    // Text filtering narrows matches by title/app_id and Enter activates selected match.
    // Linux evdev keycodes: 'b' = 48, 'e' = 18, 'z' = 44.
    tap(&mut server, &mut policy, 48); // "b" -> matches Beta Terminal
    assert!(server.window_overview_visible());
    tap(&mut server, &mut policy, 44); // "bz" -> matches nothing
    assert!(server.window_overview_visible());
    tap(&mut server, &mut policy, 14); // Backspace -> "b" -> matches Beta Terminal again
    tap(&mut server, &mut policy, 28); // Enter -> unminimizes + focuses Beta + closes Overview

    assert!(!policy.overview.is_active());
    assert!(!server.window_overview_visible());
    assert!(!server.window(&beta.id).unwrap().is_minimized());
    assert_eq!(server.keyboard_focus(), Some(&beta.id));

    // Re-open with Super+O, navigate right, close selected window via Delete (keycode 111),
    // verify Overview stays open for further management, then Escape cancels cleanly.
    chord(&mut server, &mut policy, &[125, 24]);
    assert!(server.window_overview_visible());
    let closes_before = client.probe.closed;
    tap(&mut server, &mut policy, 106); // Right arrow
    tap(&mut server, &mut policy, 111); // Delete -> requests close on selected
    client.sync(&mut server);
    assert_eq!(client.probe.closed, closes_before + 1);
    assert!(policy.overview.is_active());

    // Clicking outside cards (top-left corner backdrop) cancels Overview.
    server.pointer_motion((4., 4.).into(), InputTime::now());
    assert!(policy.pointer_press(&mut server, 0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(!policy.overview.is_active());
    assert!(!server.window_overview_visible());

    // Open and close with Escape.
    chord(&mut server, &mut policy, &[125, 24]);
    assert!(policy.overview.is_active());
    tap(&mut server, &mut policy, 1); // Escape
    assert!(!policy.overview.is_active());
    assert!(!server.window_overview_visible());
}

#[test]
fn overview_pointer_click_activates_card_and_close_button_closes_window() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, overview_settings()).unwrap();
    output(&mut server, (1280, 720), 1.);
    let mut client = Client::new(&mut server);
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    let first = client.window_with(&mut server, (400, 300), |top| {
        top.set_title("First".into());
    });
    let second = client.window_with(&mut server, (400, 300), |top| {
        top.set_title("Second".into());
    });
    policy.reconcile_windows(&mut server, true);
    server.place_window(&first.id, (40, 40).into());
    server.place_window(&second.id, (500, 40).into());
    commands::execute(&mut server, Command::Focus(first.id.clone()));
    policy.reconcile_windows(&mut server, true);

    chord(&mut server, &mut policy, &[125, 24]);
    assert!(policy.overview.is_active());
    // With 2 windows in a 1280x720 grid, card 1 (Second) is centered on the right half (~940, 360).
    server.pointer_motion((940., 360.).into(), InputTime::now());
    assert!(policy.pointer_press(&mut server, 0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(!policy.overview.is_active());
    assert_eq!(server.keyboard_focus(), Some(&second.id));

    // Middle-click on a card closes that window and leaves Overview open.
    chord(&mut server, &mut policy, &[125, 24]);
    assert!(policy.overview.is_active());
    let closes_before = client.probe.closed;
    // Card 1 (First) is on the right side now since Second is most recent.
    server.pointer_motion((940., 360.).into(), InputTime::now());
    assert!(policy.pointer_press(&mut server, 0x112, InputTime::now()));
    server.pointer_button(0x112, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    client.sync(&mut server);
    assert_eq!(client.probe.closed, closes_before + 1);
    assert!(policy.overview.is_active());
}

#[test]
fn touchpad_vertical_swipe_previews_commits_and_closes_overview() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, overview_settings()).unwrap();
    output(&mut server, (1280, 720), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window_with(&mut server, (320, 220), |top| {
        top.set_title("First".into());
    });
    let b = client.window_with(&mut server, (320, 220), |top| {
        top.set_title("Second".into());
    });
    policy.reconcile_windows(&mut server, true);
    server.place_window(&a.id, (40, 40).into());
    server.place_window(&b.id, (400, 40).into());

    // Partial swipe up below threshold (< 45% of 120 = 54) previews Overview and snaps shut.
    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(1_000)));
    server.gesture_swipe_update((0., -30.).into(), InputTime::from_micros(2_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(policy.overview.is_active());
    assert!(server.window_overview_visible());

    server.gesture_swipe_end(false, InputTime::from_micros(3_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(!policy.overview.is_active());
    assert!(!server.window_overview_visible());

    // Swipe up past threshold commits Overview open.
    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(4_000)));
    server.gesture_swipe_update((0., -80.).into(), InputTime::from_micros(5_000));
    server.gesture_swipe_end(false, InputTime::from_micros(6_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(policy.overview.is_active());
    assert!(server.window_overview_visible());

    // Cancelled swipe down preserves Overview.
    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(7_000)));
    server.gesture_swipe_update((0., 80.).into(), InputTime::from_micros(8_000));
    server.gesture_swipe_end(true, InputTime::from_micros(9_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(policy.overview.is_active());

    // Completed swipe down past threshold closes Overview.
    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(10_000)));
    server.gesture_swipe_update((0., 80.).into(), InputTime::from_micros(11_000));
    server.gesture_swipe_end(false, InputTime::from_micros(12_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(!policy.overview.is_active());
    assert!(!server.window_overview_visible());
}

#[test]
fn touchpad_horizontal_swipe_navigates_scrolling_overview_and_floating_with_natural_direction() {
    let scrolling_settings = Settings::parse(
        std::path::Path::new("<gesture-scrolling>"),
        "layout { default \"scrolling\"; }",
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, scrolling_settings).unwrap();
    output(&mut server, (1280, 720), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window_with(&mut server, (400, 300), |top| {
        top.set_title("Alpha".into());
    });
    let b = client.window_with(&mut server, (400, 300), |top| {
        top.set_title("Beta".into());
    });
    policy.reconcile_windows(&mut server, true);
    commands::execute(&mut server, Command::Focus(a.id.clone()));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    // In Scrolling layout, horizontal swipe moves between columns.
    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(1_000)));
    server.gesture_swipe_update((130., 0.).into(), InputTime::from_micros(2_000));
    server.gesture_swipe_end(false, InputTime::from_micros(3_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(4_000)));
    server.gesture_swipe_update((-130., 0.).into(), InputTime::from_micros(5_000));
    server.gesture_swipe_end(false, InputTime::from_micros(6_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    // In Overview, horizontal swipe changes card selection before confirming with Enter.
    chord(&mut server, &mut policy, &[125, 24]);
    assert!(policy.overview.is_active());
    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(7_000)));
    server.gesture_swipe_update((130., 0.).into(), InputTime::from_micros(8_000));
    server.gesture_swipe_end(false, InputTime::from_micros(9_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    tap(&mut server, &mut policy, 28); // Enter confirms card 1 (Beta)
    assert!(!policy.overview.is_active());
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    // Hot-reload to Floating + natural=#true and threshold=100; swipe left acts right/next,
    // and swipe down opens Overview under natural scrolling.
    let natural_floating = Settings::parse(
        std::path::Path::new("<gesture-natural>"),
        "layout { default \"floating\"; }\ngestures { natural #true; threshold 100; }",
    )
    .unwrap();
    assert!(policy.offer_configuration(&mut server, natural_floating).unwrap());
    assert!(server.touchpad_gestures().natural);
    assert_eq!(server.touchpad_gestures().swipe_threshold, 100);

    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(10_000)));
    server.gesture_swipe_update((-110., 0.).into(), InputTime::from_micros(11_000));
    server.gesture_swipe_end(false, InputTime::from_micros(12_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    assert!(server.gesture_swipe_begin(3, InputTime::from_micros(13_000)));
    server.gesture_swipe_update((0., 80.).into(), InputTime::from_micros(14_000));
    server.gesture_swipe_end(false, InputTime::from_micros(15_000));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(policy.overview.is_active());
}

#[test]
fn overview_search_editing_shortcuts_and_two_stage_escape() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, overview_settings()).unwrap();
    output(&mut server, (1280, 720), 1.);
    let mut client = Client::new(&mut server);
    let alpha = client.window_with(&mut server, (320, 200), |top| {
        top.set_title("Alpha One".into());
    });
    let beta = client.window_with(&mut server, (320, 200), |top| {
        top.set_title("Beta Two".into());
    });
    let gamma = client.window_with(&mut server, (320, 200), |top| {
        top.set_title("Gamma Three".into());
    });
    policy.reconcile_windows(&mut server, true);
    server.place_window(&alpha.id, (40, 40).into());
    server.place_window(&beta.id, (400, 40).into());
    server.place_window(&gamma.id, (760, 40).into());
    commands::execute(&mut server, Command::Focus(alpha.id.clone()));
    policy.reconcile_windows(&mut server, true);

    chord(&mut server, &mut policy, &[125, 24]); // Super+O
    assert!(policy.overview.is_active());

    // Type "beta two" (evdev: b=48, e=18, t=20, a=30, space=57, w=17, o=24), delete last word with Ctrl+BackSpace.
    for code in [48, 18, 20, 30, 57, 20, 17, 24] {
        tap(&mut server, &mut policy, code);
    }
    assert!(policy.overview.is_active());
    chord(&mut server, &mut policy, &[29, 14]); // Ctrl+BackSpace -> "beta " (still matches Beta)
    assert!(policy.overview.is_active());
    // First Escape clears the non-empty query without closing Overview.
    tap(&mut server, &mut policy, 1);
    assert!(policy.overview.is_active());
    // Second Escape (now with empty query) closes Overview.
    tap(&mut server, &mut policy, 1);
    assert!(!policy.overview.is_active());

    // Re-open, type query, verify Ctrl+U clears filter and Home/End jump between first and last cards.
    // Recent order is [alpha, gamma, beta].
    chord(&mut server, &mut policy, &[125, 24]);
    assert!(policy.overview.is_active());
    tap(&mut server, &mut policy, 48); // "b"
    chord(&mut server, &mut policy, &[29, 22]); // Ctrl+U clears query, restoring all 3 cards
    assert!(policy.overview.is_active());
    tap(&mut server, &mut policy, 107); // End -> selects last card (`beta` or `gamma`, != `alpha`)
    tap(&mut server, &mut policy, 102); // Home -> jumps back to first card (`alpha`)
    tap(&mut server, &mut policy, 28); // Enter confirms first card (`alpha`)
    assert!(!policy.overview.is_active());
    assert_eq!(server.keyboard_focus(), Some(&alpha.id));

    // ToggleOverview binding (Super+O) closes Overview directly even when search query is non-empty.
    chord(&mut server, &mut policy, &[125, 24]);
    tap(&mut server, &mut policy, 48); // "b"
    chord(&mut server, &mut policy, &[125, 24]); // Super+O
    assert!(!policy.overview.is_active());
    // Note: Ctrl+U preserved all 3 windows (none accidentally closed), so End->Home chose `alpha`.
    let _ = (&beta, &gamma);
}
