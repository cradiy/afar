use super::{
    switching::{Keys, key, tap},
    *,
};

fn setup() -> (WaylandServer, DesktopPolicy, Client, Native) {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    (server, policy, client, window)
}
fn position(server: &WaylandServer, window: &Native) -> Point<i32, Logical> {
    server.window(&window.id).unwrap().location().unwrap()
}

#[test]
fn latched_move_supports_fine_fast_steps_cancel_and_confirm_without_leaking_keys() {
    let (mut server, mut policy, mut client, window) = setup();
    let keys = Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 65]);
    tap(&mut server, &mut policy, 106);
    chord(&mut server, &mut policy, &[29, 108]);
    chord(&mut server, &mut policy, &[42, 38]);
    tap(&mut server, &mut policy, 30); // Ordinary text belongs to the explicit mode.
    assert_eq!(position(&server, &window), (180, 101).into());
    tap(&mut server, &mut policy, 1);
    assert!(!server.window_interacting());
    assert_eq!(position(&server, &window), (100, 100).into());
    chord(&mut server, &mut policy, &[56, 65]);
    tap(&mut server, &mut policy, 106);
    tap(&mut server, &mut policy, 28);
    assert!(!server.window_interacting());
    assert_eq!(position(&server, &window), (116, 100).into());
    client.sync(&mut server);
    assert!(
        !keys
            .lock()
            .unwrap()
            .iter()
            .any(|(code, _)| [65, 106, 108, 38, 30, 1, 28].contains(code))
    );
    tap(&mut server, &mut policy, 30);
    client.sync(&mut server);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 30)
            .count(),
        2
    );
    chord(&mut server, &mut policy, &[56, 65]);
    server.set_keyboard_focus(None);
    server.set_keyboard_focus(Some(&window.id));
    // Core focus changes and a following key can precede the owner's next drain.
    for state in [KeyState::Pressed, KeyState::Released] {
        server.keyboard_key(Keycode::new(48 + 8), state, InputTime::now());
    }
    client.sync(&mut server);
    assert_eq!(
        keys.lock()
            .unwrap()
            .iter()
            .filter(|(code, _)| *code == 48)
            .count(),
        2,
        "a retired keyboard mode consumed text before the owner reconciled focus"
    );
}

#[test]
fn click_confirms_without_stealing_focus_or_delivering_an_orphan_button_release() {
    let (mut server, mut policy, mut client, window) = setup();
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&other.id, (400, 100).into());
    server.set_keyboard_focus(Some(&window.id));
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    chord(&mut server, &mut policy, &[56, 65]);
    tap(&mut server, &mut policy, 106);
    server.pointer_motion((410., 110.).into(), InputTime::now());
    assert!(policy.pointer_press(&mut server, 0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert!(!server.window_interacting());
    assert_eq!(position(&server, &window), (116, 100).into());
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    assert!(client.probe.buttons.is_empty());
    assert!(!policy.pointer_press(&mut server, 0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&other.id));
    assert_eq!(client.probe.buttons.len(), 2);
}

#[test]
fn keyboard_resize_honors_constraints_and_escape_restores_the_initial_client_geometry() {
    let (mut server, mut policy, mut client, window) = setup();
    window.top.set_min_size(90, 70);
    window.top.set_max_size(120, 100);
    window.surface.commit();
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 66]);
    for _ in 0..3 {
        tap(&mut server, &mut policy, 106);
    }
    tap(&mut server, &mut policy, 108);
    client.sync(&mut server);
    // Flush the initial configure ack before observing the coalesced intent.
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(120, 96)));
    assert_eq!(
        server.window(&window.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
    client.commit(&mut server, &window.surface, (120, 96));
    assert_eq!(position(&server, &window), (100, 100).into());
    tap(&mut server, &mut policy, 1);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(100, 80)));
    assert!(server.window(&window.id).unwrap().is_resizing());
    client.commit(&mut server, &window.surface, (100, 80));
    assert!(!server.window(&window.id).unwrap().is_resizing());
    chord(&mut server, &mut policy, &[56, 66]);
    tap(&mut server, &mut policy, 105);
    tap(&mut server, &mut policy, 28);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(90, 80)));
    client.commit(&mut server, &window.surface, (90, 80));
    assert!(!server.window_interacting());
    assert!(!server.window(&window.id).unwrap().is_resizing());
}

#[test]
fn lifecycle_changes_retire_held_steps_and_inhibition_applies_only_before_admission() {
    let (mut server, mut policy, mut client, window) = setup();
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 65]);
    assert!(!server.window_interacting());
    inhibitor.destroy();
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 65]);
    let _inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &window.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    key(&mut server, &mut policy, 106, KeyState::Pressed);
    assert_eq!(position(&server, &window), (116, 100).into());
    assert_eq!(
        poll(
            &mut [PollFd::new(&policy.repeat_fd(), PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    assert_eq!(position(&server, &window), (132, 100).into());
    server.set_input_active(false);
    server.set_input_active(true);
    server.set_keyboard_focus(Some(&window.id));
    policy.dispatch_shortcuts(&mut server).unwrap();
    assert_eq!(position(&server, &window), (100, 100).into());
    assert!(!server.window_interacting());
    assert_eq!(
        poll(
            &mut [PollFd::new(&policy.repeat_fd(), PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_millis(100)).unwrap())
        )
        .unwrap(),
        0
    );
    key(&mut server, &mut policy, 106, KeyState::Released);
    _inhibitor.destroy();
    client.sync(&mut server);
    for cause in ["focus", "output", "unmap"] {
        server.set_keyboard_focus(Some(&window.id));
        chord(&mut server, &mut policy, &[56, 65]);
        tap(&mut server, &mut policy, 106);
        match cause {
            "focus" => {
                server.set_keyboard_focus(None);
            }
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
                output(&mut server, (800, 600), 1.);
            }
            "unmap" => {
                window.surface.attach(None, 0, 0);
                window.surface.commit();
                client.sync(&mut server);
            }
            _ => unreachable!(),
        }
        assert!(
            !server.window_interacting(),
            "{cause} left an owned keyboard operation"
        );
        tap(&mut server, &mut policy, 106);
        assert!(!server.window_interacting());
    }
}

#[test]
fn maximized_keyboard_moves_repeat_while_waiting_and_remain_reachable_after_commit_and_output_changes()
 {
    let (mut server, mut policy, mut client, window) = setup();
    server.place_window(&window.id, (900, 100).into());
    window.top.set_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (800, 600));
    chord(&mut server, &mut policy, &[56, 65]);
    key(&mut server, &mut policy, 106, KeyState::Pressed);
    assert_eq!(
        poll(
            &mut [PollFd::new(&policy.repeat_fd(), PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(policy.dispatch_shortcuts(&mut server).unwrap());
    key(&mut server, &mut policy, 106, KeyState::Released);
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (100, 80));
    assert_eq!(
        position(&server, &window),
        (932, 100).into(),
        "a held direction did not accumulate behind the restore commit"
    );
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &window), (700, 100).into());
    assert!(server.keyboard_window_interaction().is_some());
    output(&mut server, (400, 300), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &window), (300, 100).into());
    assert!(server.keyboard_window_interaction().is_some());
    chord(&mut server, &mut policy, &[29, 105]);
    assert_eq!(position(&server, &window), (299, 100).into());
    tap(&mut server, &mut policy, 28);
    assert!(!server.window_interacting());
    assert!(
        server.cursor_position().is_none(),
        "keyboard-only movement created a pointer"
    );
}

#[test]
fn client_requested_keyboard_moves_share_bindings_and_recover_after_confirmation_before_commit() {
    let (mut server, mut policy, mut client, window) = setup();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), Keys::default());
    client.sync(&mut server);
    server.place_window(&window.id, (900, 100).into());
    window.top.set_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (800, 600));
    tap(&mut server, &mut policy, 30);
    client.sync(&mut server);
    window.top._move(
        client.probe.seat.as_ref().unwrap(),
        client.probe.key_serial.unwrap(),
    );
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert!(server.keyboard_window_interaction().is_some());
    tap(&mut server, &mut policy, 106);
    tap(&mut server, &mut policy, 28);
    assert!(!server.window_interacting());
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (100, 80));
    assert_eq!(position(&server, &window), (916, 100).into());
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &window), (700, 100).into());
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    assert!(server.cursor_position().is_none());
}
