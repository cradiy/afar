use super::*;

pub(super) fn press(server: &mut WaylandServer, policy: &DesktopPolicy, button: u32) -> bool {
    let time = InputTime::now();
    let consumed = policy.pointer_press(server, button, time);
    if !consumed {
        server.pointer_button(button, ButtonState::Pressed, time);
    }
    consumed
}

fn alt(server: &mut WaylandServer, state: KeyState) {
    server.keyboard_key(Keycode::new(56 + 8), state, InputTime::now());
}

#[test]
fn modifier_move_focuses_its_hit_window_and_keeps_normal_clicks_and_inhibition_intact() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.5);
    let mut client = Client::new(&mut server);
    let native = client.window(&mut server, (100, 80));
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&native.id, (20, 20).into());
    server.place_window(&other.id, (300, 300).into());
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    server.pointer_motion((40., 40.).into(), InputTime::now());
    alt(&mut server, KeyState::Pressed);
    assert!(press(&mut server, &policy, 0x110));
    assert_eq!(server.keyboard_focus(), Some(&native.id));
    alt(&mut server, KeyState::Released);
    server.pointer_motion((65., 75.).into(), InputTime::now());
    assert_eq!(
        server.window(&native.id).unwrap().location(),
        Some((45, 55).into())
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert!(!server.window_interacting());
    assert!(client.probe.buttons.is_empty());
    assert!(!press(&mut server, &policy, 0x110));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert_eq!(
        client.probe.buttons,
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released)
        ]
    );
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &native.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    alt(&mut server, KeyState::Pressed);
    let before = server.window(&native.id).unwrap().location();
    assert!(!press(&mut server, &policy, 0x110));
    server.pointer_motion((70., 80.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    alt(&mut server, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(server.window(&native.id).unwrap().location(), before);
    assert_eq!(client.probe.buttons.len(), 4);
    inhibitor.destroy();
}

#[test]
fn modifier_resize_selects_each_corner_and_waits_for_the_clients_committed_geometry() {
    for (point, size, position) in [
        ((110., 110.), (80, 70), (120, 110)),
        ((190., 110.), (120, 70), (100, 110)),
        ((110., 170.), (80, 90), (120, 100)),
        ((190., 170.), (120, 90), (100, 100)),
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
        output(&mut server, (1000, 700), 1.);
        let mut client = Client::new(&mut server);
        let native = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        server.place_window(&native.id, (100, 100).into());
        // Resize quadrants follow the displayed window during placement motion.
        server.enable_motion();
        server.place_window(&native.id, (400, 300).into());
        let _pointer = client
            .probe
            .seat
            .as_ref()
            .unwrap()
            .get_pointer(&client.queue.handle(), ());
        server.pointer_motion(point.into(), InputTime::now());
        alt(&mut server, KeyState::Pressed);
        assert!(press(&mut server, &policy, 0x111));
        client.sync(&mut server);
        server.pointer_motion((point.0 + 20., point.1 + 10.).into(), InputTime::now());
        client.sync(&mut server);
        assert_eq!(client.probe.sizes.last(), Some(&size));
        assert_eq!(
            server.window(&native.id).unwrap().location(),
            Some((100, 100).into())
        );
        client.commit(&mut server, &native.surface, size);
        assert_eq!(
            server.window(&native.id).unwrap().location(),
            Some(position.into())
        );
        server.pointer_button(0x111, ButtonState::Released, InputTime::now());
        alt(&mut server, KeyState::Released);
        client.sync(&mut server);
        assert!(server.window(&native.id).unwrap().is_resizing());
        client.commit(&mut server, &native.surface, size);
        assert!(!server.window_interacting() && !server.window(&native.id).unwrap().is_resizing());
        assert!(client.probe.buttons.is_empty());
    }
}

#[test]
fn modifier_drag_uses_the_clicked_windows_inhibition_after_focus_changes() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut origin_client = Client::new(&mut server);
    let origin = origin_client.window(&mut server, (100, 80));
    let mut target_client = Client::new(&mut server);
    let target = target_client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&origin.id, (20, 20).into());
    server.place_window(&target.id, (300, 200).into());
    let _pointer = target_client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&target_client.queue.handle(), ());
    let inhibitor = target_client
        .probe
        .shortcuts
        .as_ref()
        .unwrap()
        .inhibit_shortcuts(
            &target.surface,
            target_client.probe.seat.as_ref().unwrap(),
            &target_client.queue.handle(),
            (),
        );
    target_client.sync(&mut server);
    server.set_keyboard_focus(Some(&origin.id));
    server.pointer_motion((310., 210.).into(), InputTime::now());
    alt(&mut server, KeyState::Pressed);
    assert!(
        !press(&mut server, &policy, 0x110),
        "the uninhibited origin allowed a desktop drag in the inhibited target"
    );
    assert_eq!(server.keyboard_focus(), Some(&target.id));
    assert!(!server.window_interacting());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    alt(&mut server, KeyState::Released);
    target_client.sync(&mut server);
    assert_eq!(target_client.probe.buttons.len(), 2);

    inhibitor.destroy();
    target_client.sync(&mut server);
    let _origin_inhibitor = origin_client
        .probe
        .shortcuts
        .as_ref()
        .unwrap()
        .inhibit_shortcuts(
            &origin.surface,
            origin_client.probe.seat.as_ref().unwrap(),
            &origin_client.queue.handle(),
            (),
        );
    origin_client.sync(&mut server);
    server.set_keyboard_focus(Some(&origin.id));
    assert!(server.keyboard_shortcuts_inhibited());
    alt(&mut server, KeyState::Pressed);
    assert!(
        press(&mut server, &policy, 0x110),
        "the inhibited origin blocked a desktop drag in the uninhibited target"
    );
    assert_eq!(server.keyboard_focus(), Some(&target.id));
    alt(&mut server, KeyState::Released);
    server.pointer_motion((320., 220.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    target_client.sync(&mut server);
    assert_eq!(
        server.window(&target.id).unwrap().location(),
        Some((310, 210).into())
    );
    assert_eq!(
        target_client.probe.buttons.len(),
        2,
        "a desktop drag leaked a button edge to the target"
    );
}

#[test]
fn modifier_move_restores_maximized_windows_but_modifier_resize_preserves_their_mode() {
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
    client.sync(&mut server);
    server.pointer_motion((400., 300.).into(), InputTime::now());
    alt(&mut server, KeyState::Pressed);
    assert!(!press(&mut server, &policy, 0x111));
    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert!(press(&mut server, &policy, 0x110));
    server.pointer_motion((420., 320.).into(), InputTime::now());
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(100, 80)));
    client.commit(&mut server, &window.surface, (100, 80));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    alt(&mut server, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Normal
    );
    assert!(!server.pointer_grabbed());
    assert_eq!(
        client.probe.buttons,
        [
            (0x111, wl_pointer::ButtonState::Pressed),
            (0x111, wl_pointer::ButtonState::Released)
        ]
    );
}

#[test]
fn focus_follows_mouse_focuses_hovered_window_without_raising_or_fighting_keyboard() {
    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("ffm.kdl"),
        "layout { default \"floating\"; }\npointer { focus-follows-mouse #true; }\n",
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 700), 1.0);
    let mut client = Client::new(&mut server);
    let back = client.window(&mut server, (300, 200));
    let front = client.window(&mut server, (300, 200));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&back.id, (40, 40).into());
    server.place_window(&front.id, (200, 40).into());
    let _ = server.activate_window(&front.id);
    assert_eq!(server.keyboard_focus(), Some(&front.id));
    let front_initial_hit = server.window_under((250., 100.).into()).unwrap().window;
    assert_eq!(front_initial_hit, front.id);

    // Moving the pointer onto the exposed region of `back` focuses `back` without raising it over `front`.
    server.pointer_motion((80., 100.).into(), InputTime::now());
    policy.pointer_motion(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&back.id));
    assert_eq!(
        server.window_under((250., 100.).into()).unwrap().window,
        front.id,
        "hover focus must not raise `back` above `front`"
    );

    // Further motion inside `back` does not fight an explicit keyboard focus change back to `front`.
    assert!(server.activate_window(&front.id));
    assert_eq!(server.keyboard_focus(), Some(&front.id));
    server.pointer_motion((90., 110.).into(), InputTime::now());
    policy.pointer_motion(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&front.id));

    // Entering `front` and then returning to `back` focuses `back` again.
    server.pointer_motion((250., 100.).into(), InputTime::now());
    policy.pointer_motion(&mut server);
    server.pointer_motion((80., 100.).into(), InputTime::now());
    policy.pointer_motion(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&back.id));
}

#[test]
fn warp_mouse_to_focus_and_window_center_handle_keyboard_focus_empty_output_and_floating() {
    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("warp-center.kdl"),
        r#"
        layout { default "floating"; }
        pointer {
            focus-follows-mouse #true
            warp-mouse-to-focus #true
        }
        bindings {
            bind "Super+Tab" { focus.cycle; }
            bind "Super+Alt+Right" { focus.output direction="right"; }
            bind "Super+C" { window.center; }
        }
        "#,
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (1000, 600), 1.0);
    let left_output = server.output_identity().unwrap();
    assert!(server.publish_output(
        OutputDescription {
            name: "DP-2".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (800, 600).into(),
            location: (1000, 0).into(),
            scale: 1.0,
            refresh_millihertz: 60_000,
        },
    ));
    server.select_output(&left_output);

    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (200, 100));
    let b = client.window(&mut server, (200, 100));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&a.id, (40, 40).into());
    server.place_window(&b.id, (500, 300).into());
    assert!(server.activate_window(&a.id));

    // Place pointer inside `a` so pointer_present is true.
    server.pointer_motion((60., 60.).into(), InputTime::now());
    policy.pointer_motion(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&a.id));

    // Keyboard cycle (Super+Tab -> evdev 125, 15) moves focus to `b` and warps cursor to `b`'s center.
    chord(&mut server, &mut policy, &[125, 15]);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    assert_eq!(server.cursor_position(), Some((600., 350.).into()));
    // Hover check does not bounce focus back away from `b`.
    policy.pointer_motion(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&b.id));

    // Keyboard output focus (Super+Alt+Right -> 125, 56, 106) onto empty DP-2 warps cursor to DP-2 center.
    chord(&mut server, &mut policy, &[125, 56, 106]);
    assert_eq!(server.keyboard_focus(), None);
    assert_eq!(server.cursor_position(), Some((1400., 300.).into()));

    // Hovering back onto `a` focuses `a` via focus-follows-mouse WITHOUT warping to `a`'s center.
    server.pointer_motion((60., 60.).into(), InputTime::now());
    policy.pointer_motion(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    assert_eq!(server.cursor_position(), Some((60., 60.).into()));

    // `window.center` (Super+C -> evdev 125, 46) centers floating window `a` in 1000x600 work area.
    chord(&mut server, &mut policy, &[125, 46]);
    assert_eq!(server.window(&a.id).unwrap().location(), Some((400, 250).into()));
    // Centering does not unexpectedly yank the pointer.
    assert_eq!(server.cursor_position(), Some((60., 60.).into()));
}
