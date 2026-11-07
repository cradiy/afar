use crate::wayland::WindowModeAction;

use super::*;

fn apply(
    native: &Native,
    id: &WindowId,
    client: &mut TestClient,
    server: &mut WaylandServer,
    action: WindowModeAction,
) -> TestBuffer {
    assert!(server.change_window_mode(id, action));
    client.sync(server);
    let (serial, size, _) = latest(native);
    commit(native, client, server, serial, size)
}

#[test]
fn owner_mode_toggles_use_desired_state_and_preserve_the_floating_restore_record() {
    use WindowModeAction::*;
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (12, 9), 1.5, (5, 7));
    let mut client = TestClient::connect(&mut server);
    let (native, id, _buffer) = floating(&mut client, &mut server);
    let count = native.events.lock().unwrap().serials.len();
    assert!(server.change_window_mode(&id, ToggleMaximize));
    assert!(server.change_window_mode(&id, ToggleMaximize));
    client.sync(&mut server);
    assert_eq!(
        native.events.lock().unwrap().serials.len(),
        count + 1,
        "owner toggles coalesce while the first configure is uncommitted"
    );
    let (serial, size, _) = latest(&native);
    native.xdg.ack_configure(serial);
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Floating);
    assert!(server.window(&id).unwrap().is_changing_mode());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    let _max_first = content(&native, &mut client, &mut server, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    let (serial, size, states) = latest(&native);
    assert_eq!(size, (4, 3));
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Floating);
    assert!(!server.window(&id).unwrap().is_changing_mode());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    assert!(!server.change_window_mode(&id, Restore));

    let _max = apply(&native, &id, &mut client, &mut server, ToggleMaximize);
    let _full = apply(&native, &id, &mut client, &mut server, ToggleFullscreen);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    let _back_to_max = apply(&native, &id, &mut client, &mut server, ToggleFullscreen);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    let _full_again = apply(&native, &id, &mut client, &mut server, ToggleFullscreen);
    let _max_from_full = apply(&native, &id, &mut client, &mut server, ToggleMaximize);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    let _restore = apply(&native, &id, &mut client, &mut server, Restore);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Floating);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 3).into()
    );
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    native.destroy();
    client.sync(&mut server);
    assert!(!server.change_window_mode(&id, ToggleFullscreen));
}
