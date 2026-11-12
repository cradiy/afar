use super::*;

pub(super) fn cursor_feedback(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
) {
    let mut console = OpenOptions::new().write(true).open("/dev/console").unwrap();
    let mut phase = |name| writeln!(console, "NATIVE_PHASE {name}").unwrap();
    let surface = state.compositor.as_ref().unwrap().create_surface(qh, ());
    let target = surface.id().protocol_id();
    let xdg = state
        .xdg
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, qh, target);
    let top = xdg.get_toplevel(qh, ());
    let top_id = top.id().protocol_id();
    surface.commit();
    until(connection, queue, state, |s| s.configured.contains(&target));
    queue.roundtrip(state).unwrap();
    let mut file = File::from(memfd_create("native-cursor-feedback", MemfdFlags::CLOEXEC).unwrap());
    let bytes: Vec<_> = std::iter::repeat_n(0xff127856u32.to_ne_bytes(), 64 * 64)
        .flatten()
        .collect();
    file.write_all(&bytes).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, qh, ());
    maximized_move::present(connection, queue, state, qh, &surface, &buffer, 0xfffa_0010);
    until(connection, queue, state, |s| {
        s.focus == Some(target) && s.pointer_surface == Some(target)
    });
    let point = state.pointer_position.unwrap();
    state
        .pointer
        .as_ref()
        .unwrap()
        .set_cursor(state.pointer_enter.unwrap(), None, 0, 0);
    queue.roundtrip(state).unwrap();
    let hidden = capture::snapshot(connection, queue, state, qh, 0xfffa_0000);
    let colors: std::collections::HashSet<_> = hidden.iter().copied().collect();
    let signature = |pixels: &[u32]| -> Vec<_> {
        pixels
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, pixel)| !colors.contains(pixel))
            .collect()
    };
    phase("CURSOR_FEEDBACK_MOVE");
    until(connection, queue, state, |s| {
        s.focus.is_none()
            && s.pointer_position
                .is_some_and(|p| (p.0 - (point.0 - 16.)).abs() < 1. / 256. && p.1 == point.1)
    });
    let moved = capture::snapshot(connection, queue, state, qh, 0xfffa_0001);
    let move_cursor = signature(&moved);
    assert!(
        !move_cursor.is_empty(),
        "keyboard move did not render a cursor over a hidden client cursor"
    );
    let before = state.key_releases.len();
    phase("CURSOR_FEEDBACK_CANCEL");
    until(connection, queue, state, |s| {
        s.key_releases[before..].contains(&(target, 44))
    });
    assert_eq!(state.pointer_position, Some(point));
    let restored = capture::snapshot(connection, queue, state, qh, 0xfffa_0002);
    assert!(
        restored == hidden,
        "keyboard cancellation did not restore the hidden cursor and original scene"
    );
    phase("CURSOR_FEEDBACK_RESIZE");
    until(connection, queue, state, |s| {
        s.focus.is_none() && s.window_configurations[&top_id] == (64, 64, true)
    });
    let resized = capture::snapshot(connection, queue, state, qh, 0xfffa_0003);
    let resize_cursor = signature(&resized);
    assert!(
        !resize_cursor.is_empty() && resize_cursor != move_cursor,
        "keyboard resize did not render its distinct directional cursor"
    );
    let before = state.key_releases.len();
    phase("CURSOR_FEEDBACK_FINISH");
    until(connection, queue, state, |s| {
        s.key_releases[before..].contains(&(target, 44))
    });
    queue.roundtrip(state).unwrap();
    maximized_move::present(connection, queue, state, qh, &surface, &buffer, 0xfffa_0011);
    top.destroy();
    xdg.destroy();
    surface.destroy();
    buffer.destroy();
    pool.destroy();
    queue.roundtrip(state).unwrap();
    writeln!(console,
        "native session: GPU readback shows distinct keyboard move/resize cursors over a hidden client cursor; cancellation restores the original pixels"
    ).unwrap();
}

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
    modifier_release(connection, queue, state, target);
    keyboard_repeat::live_modifiers(connection, queue, state, qh, window);
    client_requests(connection, queue, state, qh, window);
    dnd::pointer_toplevel_drag(connection, queue, state, qh, surface, top);
    state.keys.truncate(presses);
    state.key_releases.truncate(releases);
    println!(
        "native session: physical Alt+F7 moves with fine keyboard steps and Escape restores placement; Alt+F8 resizes, click confirms, committed content presents and operation key/button edges stay consumed"
    );
}

fn modifier_release(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    target: u32,
) {
    let focus = state.focus_changes;
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    marker("KEYBOARD_MODIFIER_CONFIRM");
    until(connection, queue, state, |s| {
        s.focus_changes > focus
            && s.focus == Some(target)
            && s.keyboard_state
                .as_ref()
                .unwrap()
                .mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_DEPRESSED)
    });
    marker("KEYBOARD_MODIFIER_RELEASE");
    until(connection, queue, state, |s| {
        s.keyboard_state
            .as_ref()
            .unwrap()
            .serialize_mods(xkb::STATE_MODS_DEPRESSED)
            == 0
    });
    let before = state.key_releases.len();
    marker("KEYBOARD_MODIFIER_TEXT");
    until(connection, queue, state, |s| {
        s.key_releases[before..].contains(&(target, 30))
    });
    assert_eq!(
        state.decoded_keys.last().unwrap(),
        &(target, 30, "a".into())
    );
    for events in [&state.keys[presses..], &state.key_releases[releases..]] {
        assert!(!events.iter().any(|(_, code)| [29, 65, 28].contains(code)));
    }
    println!(
        "native session: confirming a keyboard move while Control is held preserves the modifier mask; consuming its later release clears the client's mask before the next key and emits no unmatched key edges"
    );
}

fn client_requests(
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
    let point = state.pointer_position.unwrap();
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    marker("CLIENT_KEYBOARD_REQUEST_KEY");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(target, 30))
    });
    top._move(state.seat.as_ref().unwrap(), state.key_serial.unwrap());
    queue.roundtrip(state).unwrap();
    assert!(state.focus.is_none());
    marker("CLIENT_KEYBOARD_MOVE_STEP");
    until(connection, queue, state, |s| {
        s.pointer_position
            .is_some_and(|p| (p.0 - (point.0 - 16.)).abs() < 1. / 256. && p.1 == point.1)
    });
    let before = state.key_releases.len();
    marker("CLIENT_KEYBOARD_MOVE_CANCEL");
    until(connection, queue, state, |s| {
        s.key_releases[before..].contains(&(target, 44))
    });
    assert_eq!(state.pointer_position, Some(point));
    top.resize(
        state.seat.as_ref().unwrap(),
        state.key_serial.unwrap(),
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    queue.roundtrip(state).unwrap();
    assert_eq!(state.window_configurations[&top_id], (64, 64, true));
    assert!(state.focus.is_none());
    marker("CLIENT_KEYBOARD_RESIZE_STEP");
    until(connection, queue, state, |s| {
        s.window_configurations[&top_id] == (80, 80, true)
    });
    queue.roundtrip(state).unwrap();
    let mut file = File::from(memfd_create("native-keyboard-resize", MemfdFlags::CLOEXEC).unwrap());
    let bytes: Vec<_> = std::iter::repeat_n(0xff00ffffu32.to_ne_bytes(), 80 * 80)
        .flatten()
        .collect();
    file.write_all(&bytes).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, 80, 80, 320, wl_shm::Format::Argb8888, qh, ());
    maximized_move::present(connection, queue, state, qh, surface, &buffer, 0xfffc_0001);
    let actual = state.pointer_position.unwrap();
    assert!(
        (actual.0 - (point.0 + 16.)).abs() < 1. / 256.
            && (actual.1 - (point.1 + 16.)).abs() < 1. / 256.
    );
    let before = state.key_releases.len();
    marker("CLIENT_KEYBOARD_RESIZE_CANCEL");
    until(connection, queue, state, |s| {
        s.window_configurations[&top_id] == (64, 64, false)
            && s.key_releases[before..].contains(&(target, 44))
    });
    queue.roundtrip(state).unwrap();
    maximized_move::present(connection, queue, state, qh, surface, original, 0xfffc_0002);
    assert_eq!(state.pointer_position, Some(point));
    assert_eq!(state.focus, Some(target));
    for events in [&state.keys[presses..], &state.key_releases[releases..]] {
        assert!(
            !events
                .iter()
                .any(|(_, code)| [106, 105, 103, 1].contains(code))
        );
    }
    buffer.destroy();
    pool.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: delivered keyboard serials start client move/resize, operation focus is withdrawn, physical arrows move the selected edges, cancellation restores presented geometry and returns keyboard focus"
    );
}
