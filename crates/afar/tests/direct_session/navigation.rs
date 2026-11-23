use super::*;

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    first: &wl_surface::WlSurface,
    second: &wl_surface::WlSurface,
    control_socket: &std::path::Path,
) {
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    let first = first.id().protocol_id();
    let second = second.id().protocol_id();
    for (phase, target) in [
        ("DIRECTION_PLACE", second),
        ("DIRECTION_LEFT", first),
        ("DIRECTION_RIGHT", second),
        ("DIRECTION_RESTORE", second),
    ] {
        let before = state.key_releases.len();
        marker(phase);
        until(connection, queue, state, |s| {
            s.focus == Some(target) && s.key_releases[before..].contains(&(target, 56))
        });
    }
    let mut switcher = afar_control::Client::connect(control_socket).unwrap();
    switcher
        .call(
            "switcher.set_presenter",
            afar_control::json!({"enabled":true}),
        )
        .unwrap();
    let mut session = || {
        let afar_control::Notification::Switcher(event) = switcher.next_notification().unwrap()
        else {
            panic!("Expected a window switcher event");
        };
        event.session
    };
    marker("ALT_TAB_PREVIEW");
    let preview = session().unwrap();
    queue.roundtrip(state).unwrap();
    assert_eq!(state.focus, Some(second));
    marker("ALT_TAB_CANCEL");
    assert!(session().is_none());
    queue.roundtrip(state).unwrap();
    assert_eq!(state.focus, Some(second));
    marker("ALT_TAB_REVERSE");
    let reversed = session().unwrap();
    assert_ne!(preview.id, reversed.id);
    assert_eq!(preview.selected, reversed.selected);
    let before = state.key_releases.len();
    marker("ALT_TAB_COMMIT");
    assert!(session().is_none());
    until(connection, queue, state, |s| {
        s.focus == Some(first) && s.key_releases[before..].contains(&(second, 56))
    });
    let before = state.key_releases.len();
    marker("ALT_TAB_RETURN");
    let returned = session().unwrap();
    assert_ne!(returned.selected, preview.selected);
    assert!(session().is_none());
    until(connection, queue, state, |s| {
        s.focus == Some(second) && s.key_releases[before..].contains(&(first, 56))
    });
    assert!(
        !state.keys[presses..]
            .iter()
            .any(|&(_, key)| key == 15 || key == 1)
    );
    assert!(
        !state.key_releases[releases..]
            .iter()
            .any(|&(_, key)| key == 15 || key == 1)
    );
    println!(
        "native session: Alt+Tab moves the selection without changing focus, Escape cancels, Alt release activates and binding edges stay consumed"
    );
    assert!(
        !state.keys[presses..]
            .iter()
            .any(|&(_, key)| key == 35 || key == 38)
    );
    assert!(
        !state.key_releases[releases..]
            .iter()
            .any(|&(_, key)| key == 35 || key == 38)
    );
    state.keys.truncate(presses);
    state.key_releases.truncate(releases);
    println!(
        "native session: physical Alt+H/L focuses spatial neighbors and consumes both binding edges across focus changes"
    );
}
