use super::*;

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    first: &wl_surface::WlSurface,
    second: &wl_surface::WlSurface,
) {
    let first = first.id().protocol_id();
    let second = second.id().protocol_id();
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    let decoded = state.decoded_keys.len();
    marker("XKB_PLACE");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(second, 56))
    });
    let before = state.key_releases.len();
    marker("XKB_SWITCH");
    until(connection, queue, state, |s| {
        s.keyboard_group == 1 && s.key_releases[before..].contains(&(second, 127))
    });
    marker("XKB_TEXT");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(second, 35))
    });
    assert!(
        state.decoded_keys[decoded..]
            .iter()
            .any(|(target, code, text)| *target == second && *code == 35 && text == "р")
    );
    for (phase, target) in [("XKB_LEFT", first), ("XKB_RIGHT", second)] {
        let before = state.key_releases.len();
        marker(phase);
        until(connection, queue, state, |s| {
            s.focus == Some(target) && s.key_releases[before..].contains(&(target, 56))
        });
        assert_eq!(state.keyboard_group, 1);
    }
    let before = state.key_releases.len();
    marker("XKB_RESTORE");
    until(connection, queue, state, |s| {
        s.keyboard_group == 0 && s.key_releases[before..].contains(&(second, 56))
    });
    for events in [&state.keys[presses..], &state.key_releases[releases..]] {
        assert_eq!(events.iter().filter(|(_, code)| *code == 35).count(), 1);
        assert!(!events.iter().any(|(_, code)| *code == 38));
    }
    state.keys.truncate(presses);
    state.key_releases.truncate(releases);
    state.decoded_keys.truncate(decoded);
    println!(
        "native session: standard XKB environment selects US/RU, the physical group switch reaches clients, Cyrillic text decodes from the wire keymap and HJKL navigation consumes its binding edges"
    );
}
