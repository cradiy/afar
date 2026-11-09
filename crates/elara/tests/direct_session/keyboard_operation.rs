use super::*;

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    window: (
        &wl_surface::WlSurface,
        &xdg_toplevel::XdgToplevel,
        &wl_buffer::WlBuffer,
    ),
) {
    let (surface, top, original) = window;
    let target = surface.id().protocol_id();
    let top_id = top.id().protocol_id();
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    let buttons = state.buttons.len();
    let button_releases = state.released_buttons;
    assert_eq!(state.pointer_surface, Some(target));
    let point = state.pointer_position.unwrap();
    marker("KEYBOARD_MOVE_STEP");
    until(connection, queue, state, |s| {
        s.pointer_surface == Some(target)
            && s.pointer_position
                .is_some_and(|p| (p.0 - (point.0 - 1.)).abs() < 1. / 256. && p.1 == point.1)
    });
    marker("KEYBOARD_MOVE_CANCEL");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(target, 44))
    });
    assert_eq!(state.pointer_position, Some(point));
    marker("KEYBOARD_RESIZE_START");
    until(connection, queue, state, |s| {
        s.window_configurations.get(&top_id) == Some(&(64, 64, true))
    });
    marker("KEYBOARD_RESIZE_STEP");
    until(connection, queue, state, |s| {
        s.window_configurations.get(&top_id) == Some(&(80, 80, true))
    });
    marker("KEYBOARD_RESIZE_CONFIRM");
    until(connection, queue, state, |s| {
        s.window_configurations.get(&top_id) == Some(&(80, 80, false))
    });
    let before = state.key_releases.len();
    marker("KEYBOARD_AFTER_CONFIRM");
    until(connection, queue, state, |s| {
        s.key_releases[before..].contains(&(target, 44))
    });
    // The client chooses its own buffer size; completing the final configure
    // must release resize ownership without changing the fixed top-left corner.
    let frame = 0xfffc_0000;
    surface.attach(Some(original), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, frame);
    surface.commit();
    until(connection, queue, state, |s| {
        s.presented.contains_key(&frame)
    });
    assert_eq!(state.pointer_position, Some(point));
    assert_eq!(state.focus, Some(target));
    assert_eq!(state.buttons.len(), buttons);
    assert_eq!(state.released_buttons, button_releases);
    for events in [&state.keys[presses..], &state.key_releases[releases..]] {
        assert!(
            !events
                .iter()
                .any(|(_, code)| [65, 66, 106, 108, 1].contains(code))
        );
    }
    state.keys.truncate(presses);
    state.key_releases.truncate(releases);
    println!(
        "native session: physical Alt+F7 moves with fine keyboard steps and Escape restores placement; Alt+F8 resizes, click confirms, committed content presents and operation key/button edges stay consumed"
    );
}
