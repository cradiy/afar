use super::*;

fn key(server: &mut WaylandServer, policy: &mut FloatingPolicy, key: u32, state: KeyState) {
    server.keyboard_key(Keycode::new(key + 8), state, InputTime::now());
    policy.dispatch_shortcuts(server).unwrap();
}

fn ready(policy: &FloatingPolicy, timeout: Duration) -> bool {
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
    let mut policy = FloatingPolicy::new(&mut server).unwrap();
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
    let mut policy = FloatingPolicy::new(&mut server).unwrap();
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
                server.remove_output();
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
    let mut policy = FloatingPolicy::new(&mut server).unwrap();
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
