use super::*;
use crate::wayland::KeyboardWindowOperation;

#[test]
fn slow_keyboard_resize_coalesces_without_ack_and_cancel_survives_older_commits() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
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
