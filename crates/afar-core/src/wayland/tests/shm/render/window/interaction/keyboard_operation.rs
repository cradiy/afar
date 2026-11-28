use super::*;
use crate::wayland::KeyboardWindowOperation;

#[test]
fn releasing_a_modifier_consumed_during_an_operation_updates_the_returned_keyboard_focus() {
    for code in [29, 42, 56, 125] {
        let (mut server, mut client, _native, _image, id, events) = super::client_keyboard::setup();
        server.set_keyboard_filter(|_, _, _, _, _, operation| {
            if operation.is_some() {
                crate::wayland::KeyboardAction::Consume
            } else {
                crate::wayland::KeyboardAction::Forward
            }
        });
        assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
        keyboard::key(
            &mut server,
            code,
            smithay::backend::input::KeyState::Pressed,
            1,
        );
        assert!(server.finish_keyboard_window_interaction(&id));
        client.sync(&mut server);
        assert!(events.lock().unwrap().iter().any(|event| matches!(event, keyboard::Event::Modifiers(depressed, _, _, _) if *depressed != 0)));
        keyboard::take(&events);
        keyboard::key(
            &mut server,
            code,
            smithay::backend::input::KeyState::Released,
            2,
        );
        client.sync(&mut server);
        let events = keyboard::take(&events);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, keyboard::Event::Modifiers(0, 0, 0, 0))),
            "consumed modifier {code} remained active in the returned client's wire state"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, keyboard::Event::Key(..)))
        );
    }
}

#[test]
fn slow_keyboard_resize_coalesces_without_ack_and_cancel_survives_older_commits() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (32, 24).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    native.top.set_max_size(9, 9);
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Resize));
    client.sync(&mut server);
    let (first, initial, resizing) = latest(&native);
    assert!(resizing);
    assert_eq!(initial, (4, 4));
    let count = native.events.lock().unwrap().serials.len();
    for delta in [(2, 0), (2, 0), (2, 2)] {
        assert!(server.step_keyboard_window_interaction(&id, delta.into()));
    }
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 4).into()
    );
    native.xdg.ack_configure(first);
    client.sync(&mut server);
    let (queued, size, resizing) = latest(&native);
    assert!(resizing);
    assert_eq!(size, (9, 6));
    // Escape ends ownership even while the previous resizing buffer is delayed.
    server.keyboard_key(
        smithay::input::keyboard::Keycode::new(9),
        smithay::backend::input::KeyState::Pressed,
        InputTime::now(),
    );
    server.keyboard_key(
        smithay::input::keyboard::Keycode::new(9),
        smithay::backend::input::KeyState::Released,
        InputTime::now(),
    );
    client.sync(&mut server);
    let (cancelled, size, resizing) = latest(&native);
    assert!(!resizing);
    assert_eq!(size, (4, 4));
    assert!(!server.window_interacting());
    let _late = commit_size(&native, &mut client, &mut server, queued, 9, 6);
    assert!(server.window(&id).unwrap().is_resizing());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    let _restored = commit_size(&native, &mut client, &mut server, cancelled, 4, 4);
    assert!(!server.window(&id).unwrap().is_resizing());
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 4).into()
    );
    assert!(!server.step_keyboard_window_interaction(&id, (1, 1).into()));
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Resize));
    assert!(server.step_keyboard_window_interaction(&id, (1, 1).into()));
    let replacement = server.configure_window(&id, (7, 7).into()).unwrap();
    client.sync(&mut server);
    assert!(
        !server.window_interacting(),
        "explicit owner sizing did not retire keyboard ownership"
    );
    assert_eq!(latest(&native).1, (7, 7));
    assert!(!latest(&native).2);
    let _replacement = commit_size(&native, &mut client, &mut server, replacement.into(), 7, 7);
    assert!(!server.step_keyboard_window_interaction(&id, (-1, -1).into()));
}

#[test]
fn maximized_keyboard_move_accumulates_intent_until_commit_without_capturing_or_warping_the_pointer()
 {
    let (mut server, mut client, native, id, _image, _events) = super::restore::maximized();
    let pointer = server.cursor_position();
    let count = native.events.lock().unwrap().serials.len();
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    for delta in [(16, 0), (0, 1), (64, 0)] {
        assert!(server.step_keyboard_window_interaction(&id, delta.into()));
    }
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 1);
    assert_eq!(
        server.window(&id).unwrap().mode(),
        crate::wayland::WindowMode::Maximized
    );
    assert_eq!(server.window(&id).unwrap().location(), Some((5, 7).into()));
    assert!(!server.pointer_grabbed());
    let _floating = commit_size(&native, &mut client, &mut server, latest(&native).0, 8, 5);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((90, 11).into())
    );
    assert!(server.step_keyboard_window_interaction(&id, (16, 0).into()));
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((106, 11).into())
    );
    assert_eq!(server.cursor_position(), pointer);
    assert!(server.finish_keyboard_window_interaction(&id));
    assert!(!server.pointer_grabbed());
}

#[test]
fn confirming_a_keyboard_move_before_restore_commit_preserves_its_target_across_focus_changes() {
    let (mut server, mut client, native, id, _image, _events) = super::restore::maximized();
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    assert!(server.step_keyboard_window_interaction(&id, (16, 2).into()));
    client.sync(&mut server);
    let restoring = latest(&native).0;
    assert!(server.finish_keyboard_window_interaction(&id));
    let (_other_native, _other_image, other) = placed(&mut client, &mut server);
    server.set_keyboard_focus(Some(&other));
    let _floating = commit_size(&native, &mut client, &mut server, restoring, 8, 5);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((26, 12).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&other));
    assert!(!server.window_interacting());
}

#[test]
fn keyboard_move_cancellation_restores_maximization_and_the_original_floating_record() {
    for committed in [false, true] {
        let (mut server, mut client, native, id, _image, _events) = super::restore::maximized();
        assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
        assert!(server.step_keyboard_window_interaction(&id, (16, 2).into()));
        client.sync(&mut server);
        let restoring = latest(&native).0;
        let _floating =
            committed.then(|| commit_size(&native, &mut client, &mut server, restoring, 8, 5));
        for state in [
            smithay::backend::input::KeyState::Pressed,
            smithay::backend::input::KeyState::Released,
        ] {
            keyboard::key(&mut server, 1, state, 1);
        }
        let _late =
            (!committed).then(|| commit_size(&native, &mut client, &mut server, restoring, 8, 5));
        client.sync(&mut server);
        assert!(!server.window_interacting() && !server.pointer_grabbed());
        assert_eq!(latest(&native).1, (40, 30));
        let _max = commit_size(&native, &mut client, &mut server, latest(&native).0, 40, 30);
        assert_eq!(
            server.window(&id).unwrap().mode(),
            crate::wayland::WindowMode::Maximized
        );
        native.top.unset_maximized();
        client.sync(&mut server);
        assert_eq!(latest(&native).1, (4, 4));
        let _original = commit_size(&native, &mut client, &mut server, latest(&native).0, 4, 4);
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((10, 10).into())
        );
    }
}

#[test]
fn a_new_client_mode_retires_pending_keyboard_displacement() {
    let (mut server, mut client, native, id, _image, _events) = super::restore::maximized();
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    assert!(server.step_keyboard_window_interaction(&id, (16, 2).into()));
    client.sync(&mut server);
    let restoring = latest(&native).0;
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    assert!(!server.window_interacting());
    let _late = commit_size(&native, &mut client, &mut server, restoring, 8, 5);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    let _full = commit_size(&native, &mut client, &mut server, latest(&native).0, 40, 30);
    assert_eq!(
        server.window(&id).unwrap().mode(),
        crate::wayland::WindowMode::Fullscreen
    );
}
