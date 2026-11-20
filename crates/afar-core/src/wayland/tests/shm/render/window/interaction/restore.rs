use super::*;
use crate::wayland::WindowMode;

pub(super) fn maximized() -> (
    WaylandServer,
    TestClient,
    Native,
    WindowId,
    TestBuffer,
    pointer::Events,
) {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (60, 45).into(),
            scale: 1.5,
            location: (5, 7).into(),
            refresh_millihertz: 0,
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (native, _floating, id) = placed(&mut client, &mut server);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    native.top.set_maximized();
    client.sync(&mut server);
    let buffer = commit_size(&native, &mut client, &mut server, latest(&native).0, 40, 30);
    motion(&mut server, 15., 13.);
    (server, client, native, id, buffer, events)
}
fn start(server: &mut WaylandServer, id: &WindowId) {
    assert!(server.begin_pointer_window_interaction(id, 0x110, InputTime::now(), None));
}
fn escape(server: &mut WaylandServer) {
    for state in [
        smithay::backend::input::KeyState::Pressed,
        smithay::backend::input::KeyState::Released,
    ] {
        keyboard::key(server, 1, state, 1);
    }
}

#[test]
fn maximized_owner_move_waits_for_committed_restore_and_anchors_the_actual_client_size() {
    let (mut server, mut client, native, id, _image, events) = maximized();
    let decorated = client.buffer(42, 31, wl_shm::Format::Xrgb8888);
    native.xdg.set_window_geometry(2, 1, 40, 30);
    decorated.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    let count = native.events.lock().unwrap().serials.len();
    start(&mut server, &id);
    client.sync(&mut server);
    assert_eq!(
        native.events.lock().unwrap().serials.len(),
        count,
        "a modifier click without movement must not restore a maximized window"
    );
    motion(&mut server, 19., 17.);
    client.sync(&mut server);
    let first = latest(&native).0;
    assert_eq!(latest(&native).1, (4, 4));
    motion(&mut server, 25., 23.);
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 1);
    native.xdg.ack_configure(first);
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(server.window(&id).unwrap().location(), Some((5, 7).into()));
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (40, 30).into()
    );
    // The client may choose another floating size. Preserve the relative grab
    // point using that actual committed geometry, rather than the size hint.
    let restored = client.buffer(10, 7, wl_shm::Format::Xrgb8888);
    native.xdg.set_window_geometry(1, 2, 8, 5);
    restored.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((23, 22).into())
    );
    motion(&mut server, 28., 25.);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((26, 24).into())
    );
    let _redrawn = commit_pixels(&native, &mut client, &mut server, 8, 5);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((26, 24).into())
    );
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
    assert!(!server.pointer_grabbed() && !server.window_interacting());
    assert_eq!(server.keyboard_focus(), Some(&id));
    assert!(
        !pointer::take(&events)
            .iter()
            .any(|event| matches!(event, Event::Button(..)))
    );
}

#[test]
fn releasing_before_restore_commit_keeps_the_release_position_without_holding_other_windows() {
    let (mut server, mut client, native, id, _image, _events) = maximized();
    start(&mut server, &id);
    motion(&mut server, 25., 23.);
    client.sync(&mut server);
    let serial = latest(&native).0;
    button(&mut server, 0x110, ButtonState::Released);
    assert!(!server.pointer_grabbed() && !server.window_interacting());
    let (_other, _other_image, other) = placed(&mut client, &mut server);
    server.place_window(&other, (31, 26).into());
    motion(&mut server, 32., 27.);
    start(&mut server, &other);
    motion(&mut server, 33., 28.);
    button(&mut server, 0x110, ButtonState::Released);
    let _restored = commit_size(&native, &mut client, &mut server, serial, 8, 5);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((23, 22).into())
    );
    assert_eq!(
        server.window(&other).unwrap().location(),
        Some((32, 27).into())
    );
}

#[test]
fn escape_restores_maximization_and_the_original_floating_record_before_or_after_restore_commit() {
    for committed in [false, true] {
        let (mut server, mut client, native, id, _image, _events) = maximized();
        start(&mut server, &id);
        motion(&mut server, 25., 23.);
        client.sync(&mut server);
        let restoring = latest(&native).0;
        let _restored =
            committed.then(|| commit_size(&native, &mut client, &mut server, restoring, 8, 5));
        escape(&mut server);
        client.sync(&mut server);
        assert!(!server.pointer_grabbed() && !server.window_interacting());
        let _late =
            (!committed).then(|| commit_size(&native, &mut client, &mut server, restoring, 8, 5));
        let max = latest(&native).0;
        assert_eq!(latest(&native).1, (40, 30));
        let _maximized = commit_size(&native, &mut client, &mut server, max, 40, 30);
        assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
        assert_eq!(server.window(&id).unwrap().location(), Some((5, 7).into()));
        native.top.unset_maximized();
        client.sync(&mut server);
        assert_eq!(
            latest(&native).1,
            (4, 4),
            "cancelled movement changed the saved floating size"
        );
        let _original = commit_size(&native, &mut client, &mut server, latest(&native).0, 4, 4);
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((10, 10).into())
        );
    }
}

#[test]
fn a_standard_client_move_uses_the_same_restore_plan_and_new_modes_retire_its_anchor() {
    let (mut server, mut client, native, id, _image, events) = maximized();
    let serial = press(&mut client, &mut server, &events, 0x110);
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert!(server.window_interacting());
    motion(&mut server, 25., 23.);
    client.sync(&mut server);
    let restoring = latest(&native).0;
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    let _late = commit_size(&native, &mut client, &mut server, restoring, 8, 5);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into()),
        "a superseded restore plan moved content under an old pointer anchor"
    );
    let full = latest(&native).0;
    let _fullscreen = commit_size(&native, &mut client, &mut server, full, 40, 30);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    motion(&mut server, 15., 13.);
    assert!(!server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
}

#[test]
fn output_loss_retires_live_restore_capture_and_late_buffer_commits_cannot_replay_its_placement() {
    for keyboard in [false, true] {
        let (mut server, mut client, native, id, _image, _events) = maximized();
        if keyboard {
            assert!(server.begin_keyboard_window_interaction(
                &id,
                crate::wayland::KeyboardWindowOperation::Move
            ));
            assert!(server.step_keyboard_window_interaction(&id, (16, 2).into()));
        } else {
            start(&mut server, &id);
            motion(&mut server, 25., 23.);
        }
        client.sync(&mut server);
        let restoring = latest(&native).0;
        server.remove_output(&server.output_identity().unwrap());
        client.sync(&mut server);
        assert!(!server.window_interacting() && !server.pointer_grabbed());
        let barrier = latest(&native).0;
        let _late = commit_size(&native, &mut client, &mut server, restoring, 8, 5);
        let _floating = commit_size(&native, &mut client, &mut server, barrier, 4, 4);
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((10, 10).into())
        );
        assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    }
}

#[test]
fn an_initially_maximized_client_can_choose_its_first_floating_size_during_a_move() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (60, 45).into(),
            scale: 1.5,
            location: (5, 7).into(),
            refresh_millihertz: 0,
        },
    );
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    native.top.set_maximized();
    let serial = native.initial(&mut client, &mut server);
    let _max = commit_size(&native, &mut client, &mut server, serial, 40, 30);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    let (_pointer, _events) = pointer::bind(&mut client, &mut server);
    motion(&mut server, 15., 13.);
    start(&mut server, &id);
    motion(&mut server, 25., 23.);
    client.sync(&mut server);
    assert_eq!(
        latest(&native).1,
        (0, 0),
        "there is no saved floating size to invent"
    );
    button(&mut server, 0x110, ButtonState::Released);
    let _floating = commit_size(&native, &mut client, &mut server, latest(&native).0, 8, 5);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((23, 22).into())
    );
}
