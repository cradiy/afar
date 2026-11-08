use super::*;

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    first: &wl_surface::WlSurface,
    second: &wl_surface::WlSurface,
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
