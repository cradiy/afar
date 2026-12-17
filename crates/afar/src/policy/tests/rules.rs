use super::*;

fn settings(source: &str) -> Settings {
    Settings::parse(std::path::Path::new("rules.kdl"), source).unwrap()
}

fn settle(
    client: &mut Client,
    server: &mut WaylandServer,
    policy: &mut DesktopPolicy,
    windows: &[&Native],
) {
    client.sync(server);
    for window in windows {
        let size = server
            .window_pending(&window.id)
            .and_then(|pending| pending.size)
            .unwrap_or_else(|| server.window(&window.id).unwrap().geometry().unwrap().size);
        client.commit(server, &window.surface, (size.w, size.h));
    }
    policy.reconcile_windows(server, true);
}

fn command(
    policy: &mut DesktopPolicy,
    server: &mut WaylandServer,
    window: &Native,
    action: afar_control::Action,
) {
    let target = format!(
        "w{}",
        server.window(&window.id).unwrap().mapping_order().unwrap()
    );
    policy
        .execute_window_control(
            server,
            afar_control::Invocation {
                action,
                target: Some(target),
            },
        )
        .unwrap();
}

fn tile_width(server: &WaylandServer, window: &Native) -> i32 {
    server
        .window(&window.id)
        .unwrap()
        .tiled_geometry()
        .unwrap()
        .size
        .w
}

#[test]
fn initial_geometry_rules_match_exact_ids_obey_constraints_and_leave_manual_changes_intact() {
    let original = r#"window-rules {
        rule app-id="test.float" { open-floating #true; floating-size width=800 height=500; }
        rule app-id="test.tile" { open-floating #false; column-width 0.75; }
    }"#;
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings(original)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let floating = client.window_with(&mut server, (320, 200), |top| {
        top.set_app_id("test.float".into());
        top.set_max_size(640, 360);
    });
    let prefix = client.window_with(&mut server, (100, 80), |top| {
        top.set_app_id("test.float.extra".into())
    });
    let tiled = client.window_with(&mut server, (100, 80), |top| {
        top.set_app_id("test.tile".into())
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&floating, &prefix, &tiled],
    );
    let window = server.window(&floating.id).unwrap();
    assert!(window.has_floating_override());
    assert!(window.tiled_geometry().is_none());
    assert_eq!(window.geometry().unwrap().size, (640, 360).into());
    assert_eq!(window.location(), Some((180, 120).into()));
    assert_eq!(tile_width(&server, &prefix), 984);
    assert_eq!(tile_width(&server, &tiled), 732);
    let states = &client.probe.toplevel_states[&floating.top.id().protocol_id()];
    assert!(!states.contains(&(xdg_toplevel::State::TiledLeft as u32)));
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    command(
        &mut policy,
        &mut server,
        &tiled,
        afar_control::Action::Resize { dx: -82, dy: 0 },
    );
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&floating, &prefix, &tiled],
    );
    assert_eq!(tile_width(&server, &tiled), 650);
    let updated = settings(
        r#"window-rules {
        rule app-id="test.float" { open-floating #false; floating-size width=600 height=300; }
        rule app-id="test.tile" { open-floating #true; floating-size width=400 height=250; }
    }"#,
    );
    assert!(policy.offer_configuration(&mut server, updated).unwrap());
    tiled.top.set_app_id("test.float".into());
    tiled.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(tile_width(&server, &tiled), 650);
    assert!(server.window(&floating.id).unwrap().has_floating_override());
    assert!(server.window_pending(&floating.id).is_none());
    command(
        &mut policy,
        &mut server,
        &floating,
        afar_control::Action::SetFloating { floating: false },
    );
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&floating, &prefix, &tiled],
    );
    command(
        &mut policy,
        &mut server,
        &floating,
        afar_control::Action::SetFloating { floating: true },
    );
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&floating, &prefix, &tiled],
    );
    assert_eq!(
        server
            .window(&floating.id)
            .unwrap()
            .geometry()
            .unwrap()
            .size,
        (600, 300).into(),
        "manual floating must still use the current floating-size configuration"
    );
}

#[test]
fn background_rules_do_not_acquire_empty_desktop_focus_or_steal_it_during_delayed_commits() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"window-rules {
        rule app-id="test.background" { focus-on-open #false; }
    }"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let background = client.window_with(&mut server, (100, 80), |top| {
        top.set_app_id("test.background".into())
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&background]);
    assert!(server.keyboard_focus().is_none());
    output(&mut server, (1200, 900), 1.25);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&background]);
    assert!(
        server.keyboard_focus().is_none(),
        "focus recovery bypassed the background rule"
    );
    let foreground = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&background, &foreground],
    );
    let another = client.window_with(&mut server, (100, 80), |top| {
        top.set_app_id("test.background".into())
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&background, &foreground, &another],
    );
    assert_eq!(server.keyboard_focus(), Some(&foreground.id));
    command(
        &mut policy,
        &mut server,
        &background,
        afar_control::Action::Focus {},
    );
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.keyboard_focus(), Some(&background.id));
    command(
        &mut policy,
        &mut server,
        &foreground,
        afar_control::Action::Focus {},
    );
    foreground.top.destroy();
    foreground._xdg.destroy();
    foreground.surface.destroy();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.keyboard_focus(),
        Some(&background.id),
        "a window already selected by the user must remain eligible for later focus recovery"
    );
}

#[test]
fn mapping_snapshots_survive_missing_outputs_and_reload_but_remapping_uses_the_new_rules() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"window-rules {
        rule app-id="test.snapshot" { column-width 0.75; focus-on-open #false; }
    }"#,
        ),
    )
    .unwrap();
    let mut client = Client::new(&mut server);
    let matched = client.window_with(&mut server, (100, 80), |top| {
        top.set_app_id("test.snapshot".into())
    });
    let late = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert!(server.window(&matched.id).unwrap().location().is_none());
    assert!(policy.offer_configuration(&mut server, settings(r#"window-rules {
        rule app-id="test.snapshot" { open-floating #true; floating-size width=500 height=300; focus-on-open #true; }
    }"#)).unwrap());
    late.top.set_app_id("test.snapshot".into());
    late.surface.commit();
    client.sync(&mut server);
    output(&mut server, (1000, 600), 1.);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&matched, &late]);
    assert_eq!(tile_width(&server, &matched), 732);
    assert_eq!(
        tile_width(&server, &late),
        984,
        "late app-id must not retroactively match initial rules"
    );
    assert_eq!(server.keyboard_focus(), Some(&late.id));
    let old_mapping = server.window(&matched.id).unwrap().mapping().unwrap();
    matched.surface.attach(None, 0, 0);
    matched.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    matched.top.set_app_id("test.snapshot".into());
    matched.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &matched.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&matched, &late]);
    let window = server.window(&matched.id).unwrap();
    assert_ne!(window.mapping().unwrap(), old_mapping);
    assert!(window.has_floating_override());
    assert_eq!(window.geometry().unwrap().size, (500, 300).into());
    assert_eq!(server.keyboard_focus(), Some(&matched.id));
}

#[test]
fn initial_floating_preserves_client_modes_and_does_not_override_transient_or_modal_placement() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings(r#"window-rules {
        rule app-id="test.mode" { open-floating #true; floating-size width=600 height=300; focus-on-open #false; }
    }"#)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let parent = client.window_with(&mut server, (1000, 600), |top| {
        top.set_app_id("test.mode".into());
        top.set_fullscreen(None);
    });
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&parent.id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert!(server.keyboard_focus().is_none());
    parent.top.unset_fullscreen();
    client.sync(&mut server);
    client.commit(&mut server, &parent.surface, (600, 300));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&parent.id).unwrap().mode(),
        WindowMode::Normal
    );
    assert!(server.window(&parent.id).unwrap().has_floating_override());
    let child = client.window_with(&mut server, (100, 80), |top| {
        top.set_app_id("test.mode".into());
        top.set_parent(Some(&parent.top));
    });
    let modal = client.probe.dialogs.as_ref().unwrap().get_xdg_dialog(
        &child.top,
        &client.queue.handle(),
        (),
    );
    modal.set_modal();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    let window = server.window(&child.id).unwrap();
    assert_eq!(window.parent(), Some(&parent.id));
    assert_eq!(window.geometry().unwrap().size, (100, 80).into());
    assert!(!window.has_floating_override());
    assert!(window.tiled_geometry().is_none());
    assert_eq!(server.keyboard_focus(), Some(&child.id));
    server.set_keyboard_focus(Some(&parent.id));
    assert_eq!(server.keyboard_focus(), Some(&child.id));
}

#[test]
fn glob_title_merging_open_on_space_always_on_top_and_initial_modes() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"
layout {
    default "scrolling"
}
window-rules {
    rule app-id="org.example.*" {
        column-width 0.5
        open-on-space 2
    }
    rule app-id="org.example.Player" title="*Picture-in-Picture*" {
        open-on-space 1
        open-floating #true
        always-on-top #true
        floating-size width=320 height=180
    }
    rule app-id="org.example.Max" {
        open-maximized #true
    }
    rule app-id="org.example.Full" {
        open-fullscreen #true
    }
    rule app-id="org.example.FocusSpace" {
        open-on-space 3
        focus-on-open #true
    }
}
"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let space1 = server.active_space();

    // Background open-on-space preserves the active space while laying out the target space width.
    let bg = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Editor".into());
        top.set_title("Notes".into());
    });
    policy.reconcile_windows(&mut server, true);
    assert_eq!(server.active_space(), space1);
    let bg_space = server.window(&bg.id).unwrap().space();
    assert_ne!(bg_space, space1);
    assert!(server.keyboard_focus().is_none());

    // Picture-in-Picture overrides the broad rule with floating + always-on-top on space 1.
    let pip = client.window_with(&mut server, (400, 300), |top| {
        top.set_app_id("org.example.Player".into());
        top.set_title("Clip - Picture-in-Picture".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&pip]);
    let pip_window = server.window(&pip.id).unwrap();
    assert_eq!(pip_window.space(), space1);
    assert!(pip_window.has_floating_override());
    assert_eq!(pip_window.geometry().unwrap().size, (320, 180).into());
    assert!(server.window_always_on_top(&pip.id));

    let max = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Max".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&max]);
    assert_eq!(server.window(&max.id).unwrap().mode(), WindowMode::Maximized);

    let full = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Full".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&full]);
    assert_eq!(
        server.window(&full.id).unwrap().mode(),
        WindowMode::Fullscreen
    );

    // Explicit focus-on-open #true switches to the rule's target space.
    let focused_space = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.FocusSpace".into());
    });
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.active_space(),
        server.window(&focused_space.id).unwrap().space()
    );
    assert_ne!(server.active_space(), space1);
    assert_eq!(server.keyboard_focus(), Some(&focused_space.id));

    // Switching to space 2 applies the initialized 0.5 column-width from the broad rule.
    assert!(server.switch_space(bg_space));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&bg]);
    assert_eq!(tile_width(&server, &bg), 488);
}

#[test]
fn glob_and_title_rules_govern_tabbed_columns_and_live_titlebar_overrides() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"
layout {
    default "scrolling"
}
window-rules {
    rule app-id="org.example.*" {
        tabbed #true
    }
    rule app-id="org.example.*" title="*Split*" {
        tabbed #false
    }
    rule app-id="org.example.*" {
        titlebar #true
    }
    rule title="*Frameless*" {
        titlebar #false
    }
}
"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Alpha".into());
        top.set_title("Tab A".into());
    });
    let b = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Beta".into());
        top.set_title("Tab B".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&a, &b]);

    // Join `b` into `a`'s column; both match wildcard `tabbed #true` so the column tabs automatically.
    commands::execute(&mut server, Command::Focus(b.id.clone()));
    policy.reconcile_windows(&mut server, true);
    command(
        &mut policy,
        &mut server,
        &b,
        afar_control::Action::LayoutJoin {
            direction: afar_control::HorizontalDirection::Left,
        },
    );
    settle(&mut client, &mut server, &mut policy, &[&a, &b]);
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        server.window(&b.id).unwrap().location(),
        "stacked column matching glob tabbed rule must collapse into a tab group"
    );

    // Updating `b`'s title to match `tabbed #false` untabs the stacked column cleanly.
    b.top.set_title("Tab B - Split".into());
    b.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&a, &b]);
    assert_ne!(
        server.window(&a.id).unwrap().location().unwrap().y,
        server.window(&b.id).unwrap().location().unwrap().y,
        "later title-matching tabbed #false override must expand back to stacked rows"
    );

    // Hot-reload to Floating layout: wildcard `titlebar #true` and dynamic title `titlebar #false` apply.
    assert!(
        policy
            .offer_configuration(
                &mut server,
                settings(
                    r#"
layout {
    default "floating"
}
window-rules {
    rule app-id="org.example.*" {
        titlebar #true
    }
    rule title="*Frameless*" {
        titlebar #false
    }
}
"#,
                ),
            )
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(
        server.window(&a.id).unwrap().effective_decoration(),
        afar_core::wayland::EffectiveDecoration::ServerSideTitlebar
    );
    a.top.set_title("Doc - Frameless".into());
    a.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&a.id).unwrap().effective_decoration(),
        afar_core::wayland::EffectiveDecoration::ClientSide
    );
}

#[test]
fn fixed_size_toplevel_opens_floating_drags_freely_and_respects_rules() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"
layout {
    default "scrolling"
}
window-rules {
    rule app-id="test.fixed.tile" {
        open-floating #false
    }
}
"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());

    let fixed = client.window_with(&mut server, (480, 270), |top| {
        top.set_app_id("test.fixed.default".into());
        top.set_min_size(480, 270);
        top.set_max_size(480, 270);
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&fixed]);

    let window = server.window(&fixed.id).unwrap();
    assert!(window.has_floating_override());
    assert!(window.tiled_geometry().is_none());
    assert_eq!(window.geometry().unwrap().size, (480, 270).into());
    assert_eq!(window.location(), Some((260, 165).into()));
    let states = &client.probe.toplevel_states[&fixed.top.id().protocol_id()];
    for tiled in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        assert!(!states.contains(&(tiled as u32)));
    }

    // Interactive xdg_toplevel.move must drag freely and keep the dropped position.
    server.pointer_motion((300., 200.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    fixed.top._move(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
    );
    client.sync(&mut server);
    assert!(server.pointer_grabbed());
    server.pointer_motion((360., 160.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);

    let window = server.window(&fixed.id).unwrap();
    assert!(window.has_floating_override());
    assert!(window.tiled_geometry().is_none());
    assert_eq!(window.location(), Some((320, 125).into()));

    // Manual tiling remains allowed and must not be re-floated on later reconciles.
    command(
        &mut policy,
        &mut server,
        &fixed,
        afar_control::Action::SetFloating { floating: false },
    );
    settle(&mut client, &mut server, &mut policy, &[&fixed]);
    policy.reconcile_windows(&mut server, true);
    let window = server.window(&fixed.id).unwrap();
    assert!(!window.has_floating_override());
    assert!(window.tiled_geometry().is_some());

    // Explicit `open-floating #false` and ordinary resizable windows still open tiled.
    let fixed_tiled = client.window_with(&mut server, (480, 270), |top| {
        top.set_app_id("test.fixed.tile".into());
        top.set_min_size(480, 270);
        top.set_max_size(480, 270);
    });
    let resizable = client.window_with(&mut server, (320, 200), |top| {
        top.set_app_id("test.resizable".into());
        top.set_min_size(320, 200);
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&fixed, &fixed_tiled, &resizable],
    );

    assert!(!server.window(&fixed_tiled.id).unwrap().has_floating_override());
    assert!(server.window(&fixed_tiled.id).unwrap().tiled_geometry().is_some());
    assert!(!server.window(&resizable.id).unwrap().has_floating_override());
    assert!(server.window(&resizable.id).unwrap().tiled_geometry().is_some());
}

#[test]
fn late_title_update_applies_initial_title_rule_once_and_respects_manual_override() {
    let initial = settings(
        r#"window-rules {
        rule title="Android Emulator*" { open-floating #true; }
    }"#,
    );
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, initial).unwrap();
    output(&mut server, (1691, 1004), 1.);
    let mut client = Client::new(&mut server);

    // Window maps with a placeholder title, so it starts tiled.
    let first = client.window_with(&mut server, (456, 964), |top| {
        top.set_app_id("Emulator".into());
        top.set_title("Emulator".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&first]);
    assert!(!server.window(&first.id).unwrap().has_floating_override());
    assert!(server.window(&first.id).unwrap().tiled_geometry().is_some());

    // Late title update within the initial window matches the snapshot rule and preserves portrait size.
    first
        .top
        .set_title("Android Emulator - Pixel_10:5554".into());
    first.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&first]);
    let window = server.window(&first.id).unwrap();
    assert!(window.has_floating_override());
    assert!(window.tiled_geometry().is_none());
    assert_eq!(window.geometry().unwrap().size, (456, 964).into());

    // Manual tiling settles the initial rule; subsequent title updates stay tiled.
    command(
        &mut policy,
        &mut server,
        &first,
        afar_control::Action::SetFloating { floating: false },
    );
    settle(&mut client, &mut server, &mut policy, &[&first]);
    assert!(!server.window(&first.id).unwrap().has_floating_override());
    first
        .top
        .set_title("Android Emulator - Pixel_10:5555".into());
    first.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&first]);
    assert!(
        !server.window(&first.id).unwrap().has_floating_override(),
        "manual retile must not be undone by subsequent title changes"
    );

    // An explicit manual operation before the late title update also retires pending title matching.
    let second = client.window_with(&mut server, (456, 964), |top| {
        top.set_app_id("Emulator".into());
        top.set_title("Emulator".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&first, &second]);
    command(
        &mut policy,
        &mut server,
        &second,
        afar_control::Action::Resize { dx: -80, dy: 0 },
    );
    settle(&mut client, &mut server, &mut policy, &[&first, &second]);
    second
        .top
        .set_title("Android Emulator - Pixel_11:5556".into());
    second.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&first, &second]);
    assert!(
        !server.window(&second.id).unwrap().has_floating_override(),
        "manual layout/resize action must retire pending late-title rules"
    );

    // Hot-reloading a new title rule must not retroactively match windows mapped earlier.
    let unrelated = client.window_with(&mut server, (320, 200), |top| {
        top.set_app_id("org.example.Notes".into());
        top.set_title("Scratchpad".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&first, &second, &unrelated],
    );
    assert!(
        policy
            .offer_configuration(
                &mut server,
                settings(
                    r#"window-rules {
        rule title="Retroactive*" { open-floating #true; }
    }"#,
                ),
            )
            .unwrap()
    );
    unrelated.top.set_title("Retroactive Float".into());
    unrelated.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&first, &second, &unrelated],
    );
    assert!(
        !server.window(&unrelated.id).unwrap().has_floating_override(),
        "reloaded title rules must not apply retroactively to earlier mappings"
    );
}

#[test]
fn sticky_and_scratchpad_window_rules_float_and_respect_focus_and_visibility() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"
layout {
    default "scrolling"
}
window-rules {
    rule app-id="org.example.PiP" {
        sticky #true
    }
    rule app-id="org.example.Notes" {
        scratchpad "notes"
    }
}
"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let main = client.window_with(&mut server, (400, 300), |top| {
        top.set_app_id("org.example.Main".into());
    });
    let pip = client.window_with(&mut server, (320, 180), |top| {
        top.set_app_id("org.example.PiP".into());
    });
    let notes = client.window_with(&mut server, (500, 350), |top| {
        top.set_app_id("org.example.Notes".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&main, &pip, &notes]);

    assert!(server.window(&pip.id).unwrap().has_floating_override());
    assert!(server.window_sticky(&pip.id));
    assert!(server.window(&notes.id).unwrap().has_floating_override());
    assert_eq!(server.window_scratchpad(&notes.id), Some("notes"));
    assert!(server.window_scratchpad_hidden(&notes.id));
    assert_ne!(server.keyboard_focus(), Some(&notes.id));

    // Toggling the named scratchpad reveals and focuses `notes`.
    assert!(server.toggle_scratchpad("notes"));
    assert!(!server.window_scratchpad_hidden(&notes.id));
    assert_eq!(server.keyboard_focus(), Some(&notes.id));
}

#[test]
fn open_on_output_and_directional_output_actions_place_and_move_windows_across_outputs() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"
layout {
    default "scrolling"
}
window-rules {
    rule app-id="org.example.Right" {
        open-on-output "DP-2"
        opacity 0.8
    }
}
bindings {
    bind "Super+Alt+Left" { focus.output direction="left"; }
    bind "Super+Alt+Right" { focus.output direction="right"; }
    bind "Super+Shift+Alt+Left" { window.move_to_output direction="left"; }
    bind "Super+Shift+Alt+Right" { window.move_to_output direction="right"; }
}
"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let left_output = server.output_identity().unwrap();
    assert!(server.publish_output(
        OutputDescription {
            name: "DP-2".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (1000, 600).into(),
            location: (1000, 0).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
        },
    ));
    let right_output = server.output_by_name("DP-2").unwrap();
    server.select_output(&left_output);
    let mut client = Client::new(&mut server);

    let left_win = client.window_with(&mut server, (400, 300), |top| {
        top.set_app_id("org.example.Left".into());
    });
    let right_win = client.window_with(&mut server, (400, 300), |top| {
        top.set_app_id("org.example.Right".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&left_win, &right_win]);

    assert_eq!(
        server.window(&left_win.id).unwrap().output_name().as_deref(),
        Some("afar-nested-0")
    );
    assert_eq!(
        server.window(&right_win.id).unwrap().output_name().as_deref(),
        Some("DP-2")
    );
    assert!(
        server.window(&right_win.id).unwrap().location().unwrap().x >= 1000,
        "window opened via open-on-output must lay out inside DP-2 bounds"
    );

    // Super+Alt+Left focuses the left output and its window.
    chord(&mut server, &mut policy, &[125, 56, 105]);
    assert_eq!(server.output_identity(), Some(left_output.clone()));
    assert_eq!(server.keyboard_focus(), Some(&left_win.id));

    // Super+Shift+Alt+Right moves `left_win` to `DP-2` and re-lays it out there.
    chord(&mut server, &mut policy, &[125, 42, 56, 106]);
    settle(&mut client, &mut server, &mut policy, &[&left_win, &right_win]);
    assert_eq!(
        server.window(&left_win.id).unwrap().output_name().as_deref(),
        Some("DP-2")
    );
    assert_eq!(server.output_identity(), Some(right_output));
    assert!(
        server.window(&left_win.id).unwrap().location().unwrap().x >= 1000,
        "moved window must receive placement inside DP-2 bounds"
    );
}

#[test]
fn open_at_cursor_anchors_near_cursor_flips_at_edges_and_follows_cursor_output() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"
window-rules {
    rule app-id="org.example.Popup" {
        open-at-cursor #true
        floating-size width=300 height=200
    }
    rule app-id="org.example.PinnedLeft" {
        open-at-cursor #true
        open-on-output "afar-nested-0"
        floating-size width=300 height=200
    }
}
"#,
        ),
    )
    .unwrap();
    output(&mut server, (1000, 600), 1.);
    let left_output = server.output_identity().unwrap();
    assert!(server.publish_output(
        OutputDescription {
            name: "DP-2".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (1000, 600).into(),
            location: (1000, 0).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
        },
    ));
    server.select_output(&left_output);
    let mut client = Client::new(&mut server);

    // Without a cursor position, falls back cleanly to centered floating placement.
    let centered = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Popup".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&centered]);
    assert!(server.window(&centered.id).unwrap().has_floating_override());
    assert_eq!(
        server.window(&centered.id).unwrap().location(),
        Some((350, 200).into())
    );

    // Normal cursor position anchors bottom-right of cursor (+12, +12).
    server.pointer_motion((200., 150.).into(), InputTime::from_millis(1));
    let near = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Popup".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &mut policy, &[&centered, &near]);
    assert_eq!(
        server.window(&near.id).unwrap().location(),
        Some((212, 162).into())
    );

    // Near bottom-right edge of the output, flips to top-left of cursor without clipping.
    server.pointer_motion((900., 500.).into(), InputTime::from_millis(2));
    let flipped = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Popup".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&centered, &near, &flipped],
    );
    assert_eq!(
        server.window(&flipped.id).unwrap().location(),
        Some((588, 288).into())
    );

    // Cursor on secondary output DP-2 places popup on DP-2 anchored near cursor even while left_output is focused.
    server.pointer_motion((1200., 100.).into(), InputTime::from_millis(3));
    let on_second = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.Popup".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&centered, &near, &flipped, &on_second],
    );
    assert_eq!(
        server.window(&on_second.id).unwrap().output_name().as_deref(),
        Some("DP-2")
    );
    assert_eq!(
        server.window(&on_second.id).unwrap().location(),
        Some((1212, 112).into())
    );

    // Explicit open-on-output pointing at another monitor falls back to centered on that monitor.
    let pinned_left = client.window_with(&mut server, (300, 200), |top| {
        top.set_app_id("org.example.PinnedLeft".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(
        &mut client,
        &mut server,
        &mut policy,
        &[&centered, &near, &flipped, &on_second, &pinned_left],
    );
    assert_eq!(
        server
            .window(&pinned_left.id)
            .unwrap()
            .output_name()
            .as_deref(),
        Some("afar-nested-0")
    );
    assert_eq!(
        server.window(&pinned_left.id).unwrap().location(),
        Some((350, 200).into())
    );
}
