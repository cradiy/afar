use super::*;
use afar_core::wayland::WindowModeAction;

#[test]
fn rapid_mode_restore_keeps_recovery_pending_after_an_older_resize_changes_floating_geometry() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (900, 600), 1.5);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (500, 320).into());
    chord(&mut server, &mut policy, &[56, 29, 106]);
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 68]);
    chord(&mut server, &mut policy, &[56, 68]);
    policy.recover_windows(&mut server);
    assert!(server.window(&window.id).unwrap().is_changing_mode());
    assert!(!server.window(&window.id).unwrap().is_resizing());
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((500, 320).into())
    );
    // The resize acknowledgement predates the mode configure. Its delayed
    // buffer commit is still a valid floating update, including its new size.
    client.commit(&mut server, &window.surface, (132, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Normal
    );
    assert_eq!(client.probe.sizes.last(), Some(&(600, 400)));
    client.commit(&mut server, &window.surface, (600, 400));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(client.probe.sizes.last(), Some(&(132, 80)));
    client.commit(&mut server, &window.surface, (132, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Normal
    );
    assert!(!server.window(&window.id).unwrap().is_changing_mode());
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((468, 320).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&window.id));
}

#[test]
fn keyboard_modes_preserve_maximize_under_fullscreen_and_honor_grabs_and_inhibition() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.set_keyboard_focus(Some(&window.id));
    server.raise_window(&window.id);
    let initial = server.window(&window.id).unwrap().location();
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    server.pointer_motion(
        (initial.unwrap() + Point::from((1, 1))).to_f64(),
        InputTime::now(),
    );
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    chord(&mut server, &mut policy, &[56, 68]);
    assert!(!server.window(&window.id).unwrap().is_changing_mode());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 68]);
    chord(&mut server, &mut policy, &[56, 87]);
    assert!(!server.window(&window.id).unwrap().is_changing_mode());
    chord(&mut server, &mut policy, &[56, 42, 88]);
    for (keys, mode, size) in [
        (&[56, 68][..], WindowMode::Maximized, (600, 400)),
        (&[56, 87][..], WindowMode::Fullscreen, (600, 400)),
        (&[56, 87][..], WindowMode::Maximized, (600, 400)),
        (&[56, 42, 68][..], WindowMode::Normal, (100, 80)),
    ] {
        chord(&mut server, &mut policy, keys);
        client.sync(&mut server);
        assert_eq!(client.probe.sizes.last(), Some(&size));
        client.commit(&mut server, &window.surface, size);
        policy.reconcile_windows(&mut server, true);
        assert_eq!(server.window(&window.id).unwrap().mode(), mode);
        assert_eq!(server.keyboard_focus(), Some(&window.id));
    }
    assert_eq!(server.window(&window.id).unwrap().location(), initial);
    inhibitor.destroy();
    client.sync(&mut server);
    // An operation captured before focus changes must keep its original target.
    for key in [56, 87] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Pressed, InputTime::now());
    }
    server.set_keyboard_focus(Some(&other.id));
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    for key in [87, 56] {
        server.keyboard_key(Keycode::new(key + 8), KeyState::Released, InputTime::now());
    }
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (600, 400));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert_eq!(server.window(&other.id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(server.keyboard_focus(), Some(&other.id));
    server.remove_output(&server.output_identity().unwrap());
    assert!(!commands::execute(
        &mut server,
        Command::Mode(window.id, WindowModeAction::ToggleMaximize)
    ));
}
