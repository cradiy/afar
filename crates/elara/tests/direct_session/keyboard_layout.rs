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

pub(super) fn vt_remapping(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    resumed: &AtomicUsize,
    target: u32,
) {
    let before = resumed.load(Ordering::SeqCst);
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    let focus_changes = state.focus_changes;
    marker("VT_REMAP_SWITCH");
    until(connection, queue, state, |s| {
        resumed.load(Ordering::SeqCst) > before
            && s.focus_changes > focus_changes
            && s.focus == Some(target)
    });
    let before = resumed.load(Ordering::SeqCst);
    marker("VT_REMAP_FORWARD");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(target, 44))
    });
    assert_eq!(
        resumed.load(Ordering::SeqCst),
        before,
        "the physical Ctrl key ignored its Caps Lock remap"
    );
    assert_eq!(
        state.keys[presses..]
            .iter()
            .filter(|(_, code)| *code == 59)
            .count(),
        1
    );
    assert_eq!(
        state.key_releases[releases..]
            .iter()
            .filter(|(_, code)| *code == 59)
            .count(),
        1
    );
    let lock = session_lock::request(state, qh);
    let locked = session_lock::map(connection, queue, state, qh, lock, None);
    let lock_surface = locked.surface.id().protocol_id();
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    let before = resumed.load(Ordering::SeqCst);
    let focus_changes = state.focus_changes;
    marker("VT_REMAP_LOCK");
    until(connection, queue, state, |s| {
        resumed.load(Ordering::SeqCst) > before
            && s.focus_changes > focus_changes
            && s.focus == Some(lock_surface)
    });
    assert!(session_lock::confirmed(state));
    marker("VT_REMAP_LOCK_TEXT");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(lock_surface, 44))
    });
    assert!(!state.keys[presses..].iter().any(|(_, code)| *code == 59));
    assert!(
        !state.key_releases[releases..]
            .iter()
            .any(|(_, code)| *code == 59)
    );
    locked.finish(connection, queue, state);
    println!(
        "native session: remapped Caps+Alt+F1 switches the device session and keeps its function-key pair consumed, physical Ctrl+Alt+F1 stays ordinary input, and remapped VT switching remains available under session lock"
    );
}
