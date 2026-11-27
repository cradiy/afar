use super::switching::{Keys, key, tap};
use super::*;
use crate::config::Settings;

fn settings(source: &str) -> Settings {
    Settings::parse(
        std::path::Path::new("<configuration-test>"),
        &format!("{source}\nlayout {{ default \"floating\"; }}"),
    )
    .unwrap()
}

#[test]
fn defaults_use_super_for_window_operations_and_both_alt_and_super_for_switching() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let left = client.window(&mut server, (100, 80));
    let right = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&left.id, (30, 50).into());
    server.place_window(&right.id, (300, 50).into());
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 62]);
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 0);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 62)
            .count(),
        2
    );
    chord(&mut server, &mut policy, &[56, 15]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    chord(&mut server, &mut policy, &[125, 15]);
    assert_eq!(server.keyboard_focus(), Some(&right.id));
    chord(&mut server, &mut policy, &[125, 35]);
    assert_eq!(server.keyboard_focus(), Some(&left.id));
    server.pointer_motion((50., 70.).into(), InputTime::now());
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    assert!(!super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    key(&mut server, &mut policy, 56, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(client.probe.buttons.len(), 2);
    key(&mut server, &mut policy, 125, KeyState::Pressed);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((70., 80.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    key(&mut server, &mut policy, 125, KeyState::Released);
    assert_eq!(
        server.window(&left.id).unwrap().location(),
        Some((50, 60).into())
    );
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &left.surface, (800, 600));
    assert_eq!(
        server.window(&left.id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    chord(&mut server, &mut policy, &[125, 42, 33]);
    client.sync(&mut server);
    client.commit(&mut server, &left.surface, (100, 80));
    chord(&mut server, &mut policy, &[125, 50]);
    client.sync(&mut server);
    client.commit(&mut server, &left.surface, (800, 600));
    assert_eq!(
        server.window(&left.id).unwrap().mode(),
        WindowMode::Maximized
    );
    chord(&mut server, &mut policy, &[125, 16]);
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 1);
    assert!(
        keys.lock()
            .unwrap()
            .iter()
            .all(|(code, _)| ![35, 33, 50, 16].contains(code))
    );
    assert_eq!(
        client.probe.buttons.len(),
        2,
        "Super drag leaked a captured button edge"
    );
}

#[test]
fn replacing_bindings_keeps_old_press_release_ownership_and_retires_held_repeat() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(r#"bindings { bind "Super+Ctrl+Right" { window.move dx=10 dy=0; } }"#),
    )
    .unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    // This ordinary press must retain its client release after becoming bound.
    key(&mut server, &mut policy, 56, KeyState::Pressed);
    key(&mut server, &mut policy, 62, KeyState::Pressed);
    assert!(policy.offer_configuration(&mut server, settings(r#"bindings { bind "Alt+F4" { window.close; }; bind "Super+Ctrl+Right" { window.move dx=10 dy=0; } }"#)).unwrap());
    key(&mut server, &mut policy, 62, KeyState::Released);
    key(&mut server, &mut policy, 56, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 0);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 62)
            .count(),
        2
    );
    chord(&mut server, &mut policy, &[56, 62]);
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 1);
    for code in [125, 29, 106] {
        key(&mut server, &mut policy, code, KeyState::Pressed);
    }
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((110, 100).into())
    );
    assert!(
        policy
            .offer_configuration(
                &mut server,
                settings(r#"bindings { bind "Super+Ctrl+Right" { window.move dx=3 dy=0; } }"#)
            )
            .unwrap()
    );
    let fd = policy.repeat_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_millis(650)).unwrap())
        )
        .unwrap(),
        0
    );
    for code in [106, 29, 125] {
        key(&mut server, &mut policy, code, KeyState::Released);
    }
    client.sync(&mut server);
    assert!(keys.lock().unwrap().iter().all(|(code, _)| *code != 106));
    chord(&mut server, &mut policy, &[125, 29, 106]);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((113, 100).into())
    );
}

#[test]
fn reload_defers_active_moves_and_switches_then_uses_the_new_steps_and_modifier() {
    let mut server = WaylandServer::new().unwrap();
    let initial = settings(
        r#"bindings { bind "Super+G" { window.begin_move; }; bind "Super+Tab" { focus.switch; } }"#,
    );
    let mut policy = DesktopPolicy::new(&mut server, initial).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&b.id, (100, 100).into());
    chord(&mut server, &mut policy, &[125, 34]);
    let revision = policy.configuration_revision();
    let next = settings(
        r#"bindings { bind "Super+G" { window.begin_move; }; bind "Super+Tab" { focus.switch; } }; keyboard { operation { step 7; fine-step 2; } }; pointer { move-modifier "Ctrl"; }"#,
    );
    assert!(
        !policy
            .offer_configuration(&mut server, next.clone())
            .unwrap()
    );
    assert_eq!(policy.configuration_revision(), revision);
    assert!(policy.configuration_deferred());
    tap(&mut server, &mut policy, 106);
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((116, 100).into())
    );
    tap(&mut server, &mut policy, 28);
    assert_eq!(policy.configuration_revision(), revision + 1);
    assert!(!policy.configuration_deferred());
    chord(&mut server, &mut policy, &[125, 34]);
    tap(&mut server, &mut policy, 106);
    tap(&mut server, &mut policy, 28);
    assert_eq!(
        server.window(&b.id).unwrap().location(),
        Some((123, 100).into())
    );
    key(&mut server, &mut policy, 125, KeyState::Pressed);
    tap(&mut server, &mut policy, 15);
    assert_eq!(policy.switching.selected().unwrap().id(), &a.id);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert!(
        !policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    tap(&mut server, &mut policy, 1);
    key(&mut server, &mut policy, 125, KeyState::Released);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert!(policy.pending_settings.is_none());
    assert_eq!(policy.configuration_revision(), revision + 2);
    assert!(
        !policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    assert_eq!(policy.configuration_revision(), revision + 2);
    chord(&mut server, &mut policy, &[125, 34]);
    assert!(
        !server.window_interacting(),
        "removed binding survived configuration activation"
    );
}

#[test]
fn pointer_settings_survive_capture_and_disabled_top_edge_does_not_maximize() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    server.pointer_motion((120., 120.).into(), InputTime::now());
    key(&mut server, &mut policy, 125, KeyState::Pressed);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    let next = settings(
        r#"pointer { move-modifier "Ctrl"; top-edge-maximize #false; edge-threshold 3; }"#,
    );
    assert!(!policy.offer_configuration(&mut server, next).unwrap());
    server.pointer_motion((130., 130.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    key(&mut server, &mut policy, 125, KeyState::Released);
    assert!(!press_new(&mut server, &policy, 125));
    assert!(press_new(&mut server, &policy, 29));
    server.pointer_motion((200., 0.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    key(&mut server, &mut policy, 29, KeyState::Released);
    policy.recover_windows(&mut server);
    assert!(!server.window(&window.id).unwrap().is_changing_mode());
}

fn press_new(server: &mut WaylandServer, policy: &DesktopPolicy, modifier: u32) -> bool {
    server.keyboard_key(
        Keycode::new(modifier + 8),
        KeyState::Pressed,
        InputTime::now(),
    );
    let consumed = super::pointer::press(server, policy, 0x110);
    if !consumed {
        server.pointer_button(0x110, ButtonState::Released, InputTime::now());
        server.keyboard_key(
            Keycode::new(modifier + 8),
            KeyState::Released,
            InputTime::now(),
        );
    }
    consumed
}

#[test]
fn a_prepared_replacement_cannot_change_the_drop_policy_of_the_move_just_completed() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    server.pointer_motion((120., 120.).into(), InputTime::now());
    key(&mut server, &mut policy, 125, KeyState::Pressed);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    assert!(
        !policy
            .offer_configuration(
                &mut server,
                settings("pointer { top-edge-maximize #false; }")
            )
            .unwrap()
    );
    server.pointer_motion((200., 0.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert!(server.window(&window.id).unwrap().is_changing_mode());
    assert!(!policy.settings.borrow().pointer.top_edge_maximize);
}

#[test]
fn titlebar_style_and_window_rules_hot_reload_update_floating_windows() {
    use afar_core::wayland::EffectiveDecoration;
    use std::sync::Mutex;
    use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode;

    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let manager = client.probe.decorations.clone().unwrap();
    let queue = client.queue.handle();
    let ssd_modes = Arc::new(Mutex::new(Vec::<Mode>::new()));

    let ssd = client.window_with(&mut server, (200, 140), |top| {
        top.set_app_id("org.example.Ssd".into());
        let decoration = manager.get_toplevel_decoration(top, &queue, ssd_modes.clone());
        decoration.set_mode(Mode::ServerSide);
    });
    let bare = client.window_with(&mut server, (200, 140), |top| {
        top.set_app_id("org.example.Bare".into());
    });
    policy.reconcile_windows(&mut server, true);

    assert_eq!(
        server.window(&ssd.id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );
    assert_eq!(server.window(&ssd.id).unwrap().titlebar_height(), 34);
    assert_eq!(
        server.window(&bare.id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );
    assert_eq!(server.window(&bare.id).unwrap().titlebar_height(), 0);

    let updated = settings(
        r#"
appearance {
    titlebar {
        height 28
        theme "light"
        buttons-side "left"
    }
}
window-rules {
    rule app-id="org.example.Ssd" { titlebar #false; }
    rule app-id="org.example.Bare" { titlebar #true; }
}
"#,
    );
    assert!(policy.offer_configuration(&mut server, updated).unwrap());

    assert_eq!(
        server.window(&ssd.id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );
    assert_eq!(server.window(&ssd.id).unwrap().titlebar_height(), 0);
    assert_eq!(
        server.window(&bare.id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );
    assert_eq!(server.window(&bare.id).unwrap().titlebar_height(), 28);

    let disabled = settings("appearance { titlebar { enabled #false; } }");
    assert!(policy.offer_configuration(&mut server, disabled).unwrap());
    assert_eq!(
        server.window(&ssd.id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );
    assert_eq!(
        server.window(&bare.id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );
    assert_eq!(server.window(&ssd.id).unwrap().titlebar_height(), 0);
    assert_eq!(server.window(&bare.id).unwrap().titlebar_height(), 0);
}
