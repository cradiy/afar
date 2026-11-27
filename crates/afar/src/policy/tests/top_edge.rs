use super::*;
use afar_core::wayland::WindowModeAction;

#[test]
fn native_titlebar_drop_maximizes_on_the_logical_output_edge_after_release_and_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (900, 600), 1.5);
    server.configure_output(
        &server.output_identity().unwrap(),
        OutputConfiguration {
            location: (-40, 70).into(),
            ..server.output_configuration().unwrap()
        },
    );
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 130).into());
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((120., 145.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    let serial = client.probe.button_serial.unwrap();
    // A real client may request the move only after crossing its own drag threshold.
    server.pointer_motion((130., 135.).into(), InputTime::now());
    window
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    server.pointer_motion((200., 77.5).into(), InputTime::now());
    policy.recover_windows(&mut server);
    assert!(!server.window(&window.id).unwrap().is_changing_mode());
    let moved = server.window(&window.id).unwrap().location();
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.recover_windows(&mut server);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(600, 400)));
    assert_eq!(server.window(&window.id).unwrap().location(), moved);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Normal
    );
    client.commit(&mut server, &window.surface, (600, 400));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((-40, 70).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    assert!(!server.pointer_grabbed());
    assert!(server.change_window_mode(&window.id, WindowModeAction::Restore));
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(100, 80)));
    client.commit(&mut server, &window.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Normal
    );
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((170, 70).into())
    );
}

#[test]
fn top_edge_requires_a_move_with_real_displacement_and_does_not_capture_resize_or_jitter() {
    for (start, end, button) in [
        ((120., 130.), (200., 8.), 0x110),
        ((120., 3.), (127., 1.), 0x110),
        ((120., 130.), (200., 1.), 0x111),
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
        output(&mut server, (800, 600), 1.);
        let mut client = Client::new(&mut server);
        let window = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        server.place_window(&window.id, (100, if start.1 < 8. { 0 } else { 100 }).into());
        let _pointer = client
            .probe
            .seat
            .as_ref()
            .unwrap()
            .get_pointer(&client.queue.handle(), ());
        server.pointer_motion(start.into(), InputTime::now());
        server.keyboard_key(Keycode::new(64), KeyState::Pressed, InputTime::now());
        assert!(super::pointer::press(&mut server, &policy, button));
        server.pointer_motion(end.into(), InputTime::now());
        server.pointer_button(button, ButtonState::Released, InputTime::now());
        policy.recover_windows(&mut server);
        assert!(!server.window(&window.id).unwrap().is_changing_mode());
        assert_eq!(
            server.window(&window.id).unwrap().mode(),
            WindowMode::Normal
        );
    }
}

#[test]
fn dropping_at_the_top_supersedes_an_uncommitted_maximized_drag_restore() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    window.top.set_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (800, 600));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    server.pointer_motion((400., 20.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(64), KeyState::Pressed, InputTime::now());
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((410., 30.).into(), InputTime::now());
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(100, 80)));
    server.pointer_motion((420., 1.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.recover_windows(&mut server);
    // The old restore is valid, but its placement cannot replay after the newer maximize.
    client.commit(&mut server, &window.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(client.probe.sizes.last(), Some(&(800, 600)));
    client.commit(&mut server, &window.surface, (800, 600));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 0).into())
    );
    assert!(!server.window(&window.id).unwrap().is_changing_mode());
}
