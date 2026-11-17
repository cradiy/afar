use super::*;

#[test]
fn keyboard_window_repeats_change_speed_without_repressing_the_direction_or_restarting_its_delay() {
    for binding in [65, 66] {
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
        output(&mut server, (800, 600), 1.);
        let mut client = Client::new(&mut server);
        let window = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        server.place_window(&window.id, (100, 100).into());
        chord(&mut server, &mut policy, &[56, binding]);
        key(&mut server, &mut policy, 106, KeyState::Pressed);
        let mut distance = 16;
        for (index, (code, state, step)) in [
            (29, KeyState::Pressed, 1),
            (42, KeyState::Pressed, 1),
            (29, KeyState::Released, 64),
            (42, KeyState::Released, 16),
            (97, KeyState::Pressed, 1),
            (29, KeyState::Pressed, 1),
            (97, KeyState::Released, 1),
            (29, KeyState::Released, 16),
        ]
        .into_iter()
        .enumerate()
        {
            server.keyboard_key(Keycode::new(code + 8), state, InputTime::now());
            assert!(ready(
                &policy,
                Duration::from_millis(if index == 0 { 2000 } else { 200 })
            ));
            assert!(
                policy.dispatch_shortcuts(&mut server).unwrap(),
                "modifier {code} {state:?} retired the held direction"
            );
            distance += step;
            if binding == 65 {
                assert_eq!(position(&server, &window), (100 + distance, 100).into());
            }
        }
        key(&mut server, &mut policy, 106, KeyState::Released);
        for state in [KeyState::Pressed, KeyState::Released] {
            key(&mut server, &mut policy, 29, state);
        }
        assert!(
            !ready(&policy, Duration::from_millis(100)),
            "a modifier resurrected a released direction"
        );
        key(&mut server, &mut policy, 106, KeyState::Pressed);
        distance += 16;
        chord(&mut server, &mut policy, &[30]);
        chord(&mut server, &mut policy, &[42]);
        assert!(
            !ready(&policy, Duration::from_millis(100)),
            "modifiers revived a direction retired by another key"
        );
        key(&mut server, &mut policy, 106, KeyState::Released);
        chord(&mut server, &mut policy, &[28]);
        assert!(!server.window_interacting());
        client.sync(&mut server);
        if binding == 66 {
            client.sync(&mut server);
            assert_eq!(client.probe.sizes.last(), Some(&(100 + distance, 80)));
            assert_eq!(
                server.window(&window.id).unwrap().geometry().unwrap().size,
                (100, 80).into()
            );
            client.commit(&mut server, &window.surface, (100 + distance, 80));
            assert!(!server.window(&window.id).unwrap().is_resizing());
        }
    }
}

#[test]
fn releasing_a_modifier_held_before_keyboard_admission_keeps_the_direction_repeating() {
    for code in [29, 42] {
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
        output(&mut server, (800, 600), 1.);
        let mut client = Client::new(&mut server);
        let window = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        server.place_window(&window.id, (100, 100).into());
        key(&mut server, &mut policy, code, KeyState::Pressed);
        assert!(commands::execute(
            &mut server,
            Command::KeyboardInteraction {
                target: window.id.clone(),
                operation: afar_core::wayland::KeyboardWindowOperation::Move,
            }
        ));
        key(&mut server, &mut policy, 106, KeyState::Pressed);
        let before = position(&server, &window);
        server.keyboard_key(Keycode::new(code + 8), KeyState::Released, InputTime::now());
        assert!(ready(&policy, Duration::from_secs(2)));
        assert!(policy.dispatch_shortcuts(&mut server).unwrap());
        assert_eq!(position(&server, &window), (before.x + 16, before.y).into());
        key(&mut server, &mut policy, 106, KeyState::Released);
        chord(&mut server, &mut policy, &[28]);
    }
}

fn key(server: &mut WaylandServer, policy: &mut DesktopPolicy, key: u32, state: KeyState) {
    server.keyboard_key(Keycode::new(key + 8), state, InputTime::now());
    policy.dispatch_shortcuts(server).unwrap();
}

fn ready(policy: &DesktopPolicy, timeout: Duration) -> bool {
    poll(
        &mut [PollFd::new(&policy.repeat_fd(), PollFlags::IN)],
        Some(&Timespec::try_from(timeout).unwrap()),
    )
    .unwrap()
        == 1
}

fn position(server: &WaylandServer, window: &Native) -> Point<i32, Logical> {
    server.window(&window.id).unwrap().location().unwrap()
}

#[test]
fn held_movement_uses_the_timer_without_catching_up_or_repeating_close() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    for code in [56, 42, 106] {
        key(&mut server, &mut policy, code, KeyState::Pressed);
    }
    assert_eq!(position(&server, &window), (132, 100).into());
    assert!(!ready(&policy, Duration::from_millis(100)));
    assert!(ready(&policy, Duration::from_secs(2)));
    std::thread::sleep(Duration::from_millis(100));
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    assert_eq!(
        position(&server, &window),
        (164, 100).into(),
        "a late wake replayed multiple steps"
    );
    assert!(ready(&policy, Duration::from_secs(1)));
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    assert_eq!(position(&server, &window), (196, 100).into());
    for code in [106, 42, 56] {
        key(&mut server, &mut policy, code, KeyState::Released);
    }
    assert!(!ready(&policy, Duration::from_millis(100)));
    for code in [56, 62] {
        key(&mut server, &mut policy, code, KeyState::Pressed);
    }
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 1);
    assert!(!ready(&policy, Duration::from_millis(700)));
    assert!(!policy.dispatch_shortcuts(&mut server).unwrap());
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 1);
    for code in [62, 56] {
        key(&mut server, &mut policy, code, KeyState::Released);
    }
}

#[test]
fn repeats_do_not_resume_when_the_original_focus_modifiers_seat_or_inhibition_returns() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    for cause in ["focus", "modifiers", "seat", "inhibition", "output"] {
        server.set_keyboard_focus(Some(&window.id));
        server.place_window(&window.id, (100, 100).into());
        for code in [56, 42, 106] {
            key(&mut server, &mut policy, code, KeyState::Pressed);
        }
        assert!(ready(&policy, Duration::from_secs(2)));
        assert!(policy.dispatch_shortcuts(&mut server).unwrap());
        let before = position(&server, &window);
        match cause {
            "focus" => {
                server.set_keyboard_focus(Some(&other.id));
                server.set_keyboard_focus(Some(&window.id));
            }
            "modifiers" => {
                server.keyboard_key(Keycode::new(50), KeyState::Released, InputTime::now());
                server.keyboard_key(Keycode::new(50), KeyState::Pressed, InputTime::now());
            }
            "seat" => {
                server.set_input_active(false);
                server.set_input_active(true);
                server.set_keyboard_focus(Some(&window.id));
            }
            "inhibition" => {
                let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
                    &window.surface,
                    client.probe.seat.as_ref().unwrap(),
                    &client.queue.handle(),
                    (),
                );
                client.sync(&mut server);
                inhibitor.destroy();
                client.sync(&mut server);
            }
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
                output(&mut server, (1000, 700), 1.);
            }
            _ => unreachable!(),
        }
        assert!(!policy.dispatch_shortcuts(&mut server).unwrap());
        assert!(
            !ready(&policy, Duration::from_millis(100)),
            "repeat resumed after context change {cause}"
        );
        assert_eq!(position(&server, &window), before);
        for code in [106, 42, 56] {
            key(&mut server, &mut policy, code, KeyState::Released);
        }
    }
}

#[test]
fn held_resize_coalesces_intent_until_acknowledged_buffers_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    for code in [56, 29, 106] {
        key(&mut server, &mut policy, code, KeyState::Pressed);
    }
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(132, 80)));
    let count = client.probe.sizes.len();
    assert!(ready(&policy, Duration::from_secs(2)));
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.len(), count);
    assert_eq!(
        server.window(&window.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
    for code in [106, 29, 56] {
        key(&mut server, &mut policy, code, KeyState::Released);
    }
    client.commit(&mut server, &window.surface, (132, 80));
    assert_eq!(client.probe.sizes.last(), Some(&(164, 80)));
    client.commit(&mut server, &window.surface, (164, 80));
    assert!(!server.window(&window.id).unwrap().is_resizing());
    assert!(!ready(&policy, Duration::from_millis(100)));
}
