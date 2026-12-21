use super::*;
use std::sync::Mutex;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{self, Mode};

delegate_noop!(Probe: ZxdgDecorationManagerV1);

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, Arc<Mutex<Vec<Mode>>>>
    for Probe
{
    fn event(
        _: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        modes: &Arc<Mutex<Vec<Mode>>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            modes.lock().unwrap().push(mode.into_result().unwrap());
        }
    }
}

fn rules(width: i32, height: i32) -> Settings {
    Settings::parse(
        std::path::Path::new("floating.kdl"),
        &format!(
            r#"window-rules {{
            rule app-id="test.float" {{ floating-size width={width} height={height}; }}
        }}"#
        ),
    )
    .unwrap()
}

fn control(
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

fn commit_float(
    client: &mut Client,
    server: &mut WaylandServer,
    window: &Native,
    size: (i32, i32),
) {
    client.sync(server);
    assert_eq!(
        server.window_pending(&window.id).unwrap().size,
        Some(size.into())
    );
    let states = &client.probe.toplevel_states[&window.top.id().protocol_id()];
    for state in [
        xdg_toplevel::State::Fullscreen,
        xdg_toplevel::State::Maximized,
        xdg_toplevel::State::TiledLeft,
    ] {
        assert!(!states.contains(&(state as u32)));
    }
    client.commit(server, &window.surface, size);
    assert!(
        server
            .window(&window.id)
            .unwrap()
            .tiled_geometry()
            .is_none()
    );
}

#[test]
fn client_decorations_follow_the_desktop_layout_instead_of_super_v() {
    let mut server = WaylandServer::new().unwrap();
    let scrolling = rules(160, 100);
    let mut policy = DesktopPolicy::new(&mut server, scrolling.clone()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let manager = client.probe.decorations.clone().unwrap();
    let queue = client.queue.handle();
    let modes = Arc::new(Mutex::new(Vec::new()));
    let window = client.window_with(&mut server, (160, 100), |top| {
        let decoration = manager.get_toplevel_decoration(top, &queue, modes.clone());
        decoration.set_mode(Mode::ClientSide);
    });
    assert_eq!(*modes.lock().unwrap(), [Mode::ServerSide]);
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&window]);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &window, (160, 100));
    assert!(server.window(&window.id).unwrap().has_floating_override());
    assert_eq!(*modes.lock().unwrap(), [Mode::ServerSide]);

    assert!(
        policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ServerSide, Mode::ClientSide]);

    assert!(policy.offer_configuration(&mut server, scrolling).unwrap());
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [Mode::ServerSide, Mode::ClientSide, Mode::ServerSide]
    );
}

#[test]
fn super_v_uses_exact_app_rules_and_preserves_user_size_across_full_width_and_reload() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, rules(600, 300)).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window_with(&mut server, (320, 200), |top| {
        top.set_app_id("test.float".into())
    });
    let b = client.window_with(&mut server, (240, 180), |top| {
        top.set_app_id("test.float.extra".into())
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&a, &b]);
    // A prefix match must not apply the other application's explicit dimensions.
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &b, (240, 180));
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((380, 210).into())
    );
    chord(&mut server, &mut policy, &[125, 47]);
    settle(&mut client, &mut server, &[&a, &b]);
    server.activate_window(&a.id);
    policy.dispatch_shortcuts(&mut server).unwrap();
    settle(&mut client, &mut server, &[&a, &b]);
    assert_eq!(slot(&server, &a).size.w, 984);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &a, (600, 300));
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((200, 150).into())
    );
    assert_eq!(server.window(&a.id).unwrap().floating_user_size(), None);
    assert!(
        policy
            .offer_configuration(&mut server, rules(640, 320))
            .unwrap()
    );
    assert!(
        server.window_pending(&a.id).is_none(),
        "reloading must not resize a live floating window"
    );
    assert_eq!(
        server.window(&a.id).unwrap().geometry().unwrap().size,
        (600, 300).into()
    );
    chord(&mut server, &mut policy, &[125, 47]);
    settle(&mut client, &mut server, &[&a, &b]);
    control(
        &mut policy,
        &mut server,
        &a,
        afar_control::Action::SetFloating { floating: true },
    );
    commit_float(&mut client, &mut server, &a, (640, 320));
    control(
        &mut policy,
        &mut server,
        &a,
        afar_control::Action::Resize { dx: 40, dy: 30 },
    );
    client.sync(&mut server);
    assert_eq!(
        server.window_pending(&a.id).unwrap().size,
        Some((680, 350).into())
    );
    // Normal-mode clients may choose a different committed size than the suggestion.
    client.commit(&mut server, &a.surface, (670, 340));
    assert!(
        policy
            .offer_configuration(&mut server, rules(800, 500))
            .unwrap()
    );
    assert!(server.place_window(&a.id, (50, 60).into()));
    chord(&mut server, &mut policy, &[125, 47]);
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &a, (670, 340));
    assert_eq!(
        server.window(&a.id).unwrap().location(),
        Some((50, 60).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(
        server.window(&a.id).unwrap().floating_natural_size(),
        Some((320, 200).into())
    );
    // Retiling before the owner's resize commits must retain its latest floating intent.
    control(
        &mut policy,
        &mut server,
        &a,
        afar_control::Action::Resize { dx: 20, dy: 10 },
    );
    chord(&mut server, &mut policy, &[125, 47]);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (680, 345));
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &a, (680, 345));
    // An application overriding a layout suggestion must not rewrite the user's own size.
    chord(&mut server, &mut policy, &[125, 47]);
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 47]);
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (700, 355));
    chord(&mut server, &mut policy, &[125, 47]);
    settle(&mut client, &mut server, &[&a, &b]);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &a, (680, 345));
}

#[test]
fn a_client_without_unconstrained_geometry_uses_a_work_area_fraction_and_remap_forgets_history() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1500, 900), 1.5);
    let mut client = Client::new(&mut server);
    let window = client.window_with(&mut server, (1000, 600), |top| top.set_fullscreen(None));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert_eq!(
        server.window(&window.id).unwrap().floating_natural_size(),
        None
    );
    control(
        &mut policy,
        &mut server,
        &window,
        afar_control::Action::SetFloating { floating: true },
    );
    // Floating membership can change while constrained; mode restoration uses the accepted normal size.
    control(
        &mut policy,
        &mut server,
        &window,
        afar_control::Action::SetMode {
            mode: afar_control::Mode::Normal,
        },
    );
    commit_float(&mut client, &mut server, &window, (700, 420));
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((150, 90).into())
    );
    control(
        &mut policy,
        &mut server,
        &window,
        afar_control::Action::Resize { dx: 30, dy: 20 },
    );
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (730, 440));
    let old = server.window(&window.id).unwrap().mapping();
    window.surface.attach(None, 0, 0);
    window.surface.commit();
    client.sync(&mut server);
    window.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (280, 190));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&window]);
    assert_ne!(server.window(&window.id).unwrap().mapping(), old);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &window, (280, 190));
    assert_eq!(
        server.window(&window.id).unwrap().floating_user_size(),
        None
    );
}

#[test]
fn pointer_resizes_survive_cancelled_grabs_modes_and_smaller_outputs_in_both_tiling_layouts() {
    for kind in [
        crate::config::LayoutKind::Scrolling,
        crate::config::LayoutKind::MasterStack,
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut settings = rules(600, 300);
        settings.layout.selected = kind;
        settings.layout.master_ratio = 0.5;
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        output(&mut server, (1500, 900), 1.5);
        let mut client = Client::new(&mut server);
        let other = client.window(&mut server, (100, 80));
        let window = client.window_with(&mut server, (320, 200), |top| {
            top.set_app_id("test.float".into())
        });
        policy.reconcile_windows(&mut server, true);
        settle(&mut client, &mut server, &[&other, &window]);
        chord(&mut server, &mut policy, &[125, 47]);
        commit_float(&mut client, &mut server, &window, (600, 300));
        window.top.set_min_size(400, 250);
        window.top.set_max_size(650, 0);
        window.surface.commit();
        let _pointer = client
            .probe
            .seat
            .as_ref()
            .unwrap()
            .get_pointer(&client.queue.handle(), ());
        client.sync(&mut server);
        for cancelled in [false, true] {
            let start = if cancelled {
                (840., 480.)
            } else {
                (790., 440.)
            };
            server.pointer_motion(start.into(), InputTime::now());
            server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
            assert!(pointer::press(&mut server, &policy, 0x111));
            server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
            server.pointer_motion((start.0 + 70., start.1 + 40.).into(), InputTime::now());
            if cancelled {
                chord(&mut server, &mut policy, &[1]);
            } else {
                server.pointer_button(0x111, ButtonState::Released, InputTime::now());
            }
            client.sync(&mut server);
            client.commit(&mut server, &window.surface, (650, 340));
            policy.dispatch_shortcuts(&mut server).unwrap();
            assert_eq!(
                server.window(&window.id).unwrap().floating_user_size(),
                Some((650, 340).into())
            );
        }
        chord(&mut server, &mut policy, &[125, 47]);
        settle(&mut client, &mut server, &[&other, &window]);
        chord(&mut server, &mut policy, &[125, 42, 33]);
        client.sync(&mut server);
        client.commit(&mut server, &window.surface, (1000, 600));
        chord(&mut server, &mut policy, &[125, 42, 33]);
        client.sync(&mut server);
        let size = slot(&server, &window).size;
        client.commit(&mut server, &window.surface, (size.w, size.h));
        // Clamp to the smaller logical work area without overwriting the remembered size.
        output(&mut server, (900, 600), 1.5);
        control(
            &mut policy,
            &mut server,
            &window,
            afar_control::Action::SetFloating { floating: true },
        );
        commit_float(&mut client, &mut server, &window, (600, 340));
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some((0, 60).into())
        );
        output(&mut server, (1500, 900), 1.5);
        chord(&mut server, &mut policy, &[125, 47]);
        settle(&mut client, &mut server, &[&other, &window]);
        chord(&mut server, &mut policy, &[125, 47]);
        commit_float(&mut client, &mut server, &window, (650, 340));
        assert_eq!(server.keyboard_focus(), Some(&window.id));
    }
}

#[test]
fn oversized_startup_geometry_uses_the_screen_proportions_for_the_first_float() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (2560, 1600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (1268, 1584));
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&window]);
    chord(&mut server, &mut policy, &[125, 33]);
    settle(&mut client, &mut server, &[&window]);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &window, (1792, 1120));
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((384, 240).into())
    );
    // The screen-relative initial limit must not cap a later user-selected size.
    control(
        &mut policy,
        &mut server,
        &window,
        afar_control::Action::Resize { dx: 208, dy: 280 },
    );
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (2000, 1400));
    chord(&mut server, &mut policy, &[125, 47]);
    settle(&mut client, &mut server, &[&window]);
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &window, (2000, 1400));
}

#[test]
fn pending_float_resize_keeps_its_requested_position_through_recovery_and_client_size_changes() {
    for kind in [
        crate::config::LayoutKind::Scrolling,
        crate::config::LayoutKind::MasterStack,
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut settings = rules(600, 300);
        settings.layout.selected = kind;
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        output(&mut server, (1000, 600), 1.);
        let mut client = Client::new(&mut server);
        let window = client.window_with(&mut server, (320, 200), |top| {
            top.set_app_id("test.float".into())
        });
        policy.reconcile_windows(&mut server, true);
        settle(&mut client, &mut server, &[&window]);
        if kind == crate::config::LayoutKind::Scrolling {
            chord(&mut server, &mut policy, &[125, 33]);
            settle(&mut client, &mut server, &[&window]);
        }
        server.enable_motion();
        chord(&mut server, &mut policy, &[125, 47]);
        let expected = (200, 150).into();
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some(expected)
        );
        // Production runs recovery before the client can replace its large tiled buffer.
        policy.recover_windows(&mut server);
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some(expected),
            "recovery clamped the new floating placement against the old tiled buffer"
        );
        client.sync(&mut server); // A configure ack still is not a new buffer commit.
        window.surface.commit(); // A metadata-only commit may precede the resized buffer.
        client.sync(&mut server);
        policy.reconcile_windows(&mut server, true);
        assert_eq!(
            server
                .window(&window.id)
                .unwrap()
                .floating_restore_location(),
            Some(expected)
        );
        server.take_placement_update();
        client.commit(&mut server, &window.surface, (750, 500));
        assert!(
            server.take_placement_update(),
            "a later client buffer did not wake position recovery"
        );
        policy.reconcile_windows(&mut server, true);
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some((200, 100).into()),
            "recovery retired before the client's actual floating size was known"
        );
        server.take_placement_update();
        window.surface.commit();
        client.sync(&mut server);
        assert!(
            !server.take_placement_update(),
            "unchanged commits continuously scheduled layout recovery"
        );
        chord(&mut server, &mut policy, &[125, 47]);
        settle(&mut client, &mut server, &[&window]);
        chord(&mut server, &mut policy, &[125, 47]);
        policy.recover_windows(&mut server);
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some(expected),
            "retiling replaced floating history with a tile-sized clamp"
        );
        commit_float(&mut client, &mut server, &window, (600, 300));
        policy.recover_windows(&mut server);
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some(expected)
        );
        server.place_window(&window.id, (80, 90).into());
        chord(&mut server, &mut policy, &[125, 47]);
        settle(&mut client, &mut server, &[&window]);
        chord(&mut server, &mut policy, &[125, 47]);
        commit_float(&mut client, &mut server, &window, (600, 300));
        policy.reconcile_windows(&mut server, true);
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some((80, 90).into()),
            "a user move must replace the previous floating anchor"
        );
    }
}

#[test]
fn floating_windows_stack_above_tiled_windows_only_in_tiling_layouts() {
    for kind in [
        crate::config::LayoutKind::Scrolling,
        crate::config::LayoutKind::MasterStack,
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut settings = rules(600, 300);
        settings.layout.selected = kind;
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        output(&mut server, (1000, 600), 1.);
        let mut client = Client::new(&mut server);
        let tiled = client.window(&mut server, (100, 80));
        let floating = client.window_with(&mut server, (320, 200), |top| {
            top.set_app_id("test.float".into())
        });
        policy.reconcile_windows(&mut server, true);
        settle(&mut client, &mut server, &[&tiled, &floating]);
        chord(&mut server, &mut policy, &[125, 47]);
        commit_float(&mut client, &mut server, &floating, (600, 300));
        policy.reconcile_windows(&mut server, true);

        let tiled_rect = server.window(&tiled.id).unwrap().geometry().unwrap();
        server.place_window(&floating.id, tiled_rect.loc);
        let overlap = (
            f64::from(tiled_rect.loc.x + 20),
            f64::from(tiled_rect.loc.y + 20),
        )
            .into();

        server.activate_window(&tiled.id);
        policy.reconcile_windows(&mut server, true);
        assert_eq!(server.keyboard_focus(), Some(&tiled.id));
        assert!(!server.window_always_on_top(&floating.id));
        assert_eq!(server.window_under(overlap).unwrap().window, floating.id);

        assert!(
            policy
                .offer_configuration(&mut server, floating_settings())
                .unwrap()
        );
        server.place_window(&tiled.id, tiled_rect.loc);
        server.activate_window(&tiled.id);
        assert_eq!(server.window_under(overlap).unwrap().window, tiled.id);
    }
}

#[test]
fn portrait_natural_size_is_preserved_when_floated_unless_both_axes_exceed_fraction() {
    let settings = Settings::parse(
        std::path::Path::new("portrait.kdl"),
        r#"window-rules {
            rule app-id="test.portrait" { open-floating #true; }
            rule app-id="test.large" { open-floating #true; }
        }"#,
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1691, 1004), 1.);
    let mut client = Client::new(&mut server);

    let portrait = client.window_with(&mut server, (456, 964), |top| {
        top.set_app_id("test.portrait".into());
    });
    let large = client.window_with(&mut server, (1500, 950), |top| {
        top.set_app_id("test.large".into());
    });
    policy.reconcile_windows(&mut server, true);

    client.sync(&mut server);
    assert!(server.window(&portrait.id).unwrap().has_floating_override());
    assert_eq!(
        server.window(&portrait.id).unwrap().geometry().unwrap().size,
        (456, 964).into()
    );
    assert!(server.window_pending(&portrait.id).is_none());
    assert_eq!(
        server.window_pending(&large.id).unwrap().size,
        Some((1183, 702).into())
    );
    client.commit(&mut server, &large.surface, (1183, 702));

    // Toggling floating manually via Super+V on a previously tiled portrait window also preserves its portrait natural size.
    let tiled_portrait = client.window_with(&mut server, (456, 964), |top| {
        top.set_app_id("test.tiled_portrait".into());
    });
    policy.reconcile_windows(&mut server, true);
    settle(&mut client, &mut server, &[&tiled_portrait]);
    assert!(
        server
            .window(&tiled_portrait.id)
            .unwrap()
            .tiled_geometry()
            .is_some()
    );
    chord(&mut server, &mut policy, &[125, 47]);
    commit_float(&mut client, &mut server, &tiled_portrait, (456, 964));
    assert!(
        server
            .window(&tiled_portrait.id)
            .unwrap()
            .has_floating_override()
    );
}
