use super::*;

fn modifier(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    target: u32,
    phase: &str,
    pressed: bool,
) {
    let count = |state: &Probe| {
        let keys = if pressed {
            &state.keys
        } else {
            &state.key_releases
        };
        keys.iter().filter(|key| **key == (target, 56)).count()
    };
    let before = count(state);
    marker(phase);
    until(connection, queue, state, |state| count(state) > before);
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
    let presses = state.buttons.len();
    let releases = state.released_buttons;
    for (phase, arm, release) in [
        ("OWNER_MOVE", "OWNER_MOVE_ARM", "OWNER_MOVE_RELEASE"),
        (
            "OWNER_MOVE_BACK",
            "OWNER_MOVE_BACK_ARM",
            "OWNER_MOVE_BACK_RELEASE",
        ),
    ] {
        modifier(connection, queue, state, target, arm, true);
        let point = state.pointer_position.unwrap();
        let enters = state.pointer_enters;
        marker(phase);
        until(connection, queue, state, |state| {
            state.pointer_enters > enters && state.pointer_surface == Some(target)
        });
        let actual = state.pointer_position.unwrap();
        // Placement rounds to integer logical coordinates; wl_pointer uses wl_fixed.
        let tolerance = 0.5 + 1. / 256.;
        assert!(
            (actual.0 - point.0).abs() <= tolerance && (actual.1 - point.1).abs() <= tolerance,
            "moving the window lost its grabbed content point: {point:?} -> {actual:?}"
        );
        modifier(connection, queue, state, target, release, false);
    }
    modifier(connection, queue, state, target, "OWNER_RESIZE_ARM", true);
    marker("OWNER_RESIZE");
    until(connection, queue, state, |state| {
        state
            .window_configurations
            .get(&top_id)
            .is_some_and(|(w, h, resizing)| *w > 64 && *h > 64 && *resizing)
    });
    let (width, height, _) = state.window_configurations[&top_id];
    let mut file = File::from(memfd_create("native-owner-resize", MemfdFlags::CLOEXEC).unwrap());
    let bytes: Vec<_> = std::iter::repeat_n(0xff0000ffu32.to_ne_bytes(), (width * height) as usize)
        .flatten()
        .collect();
    file.write_all(&bytes).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let larger = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    let grown = 0xffff_2000;
    surface.attach(Some(&larger), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.frame(qh, ());
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, grown);
    surface.commit();
    until(connection, queue, state, |state| {
        state.presented.contains_key(&grown)
    });
    marker("OWNER_RESIZE_BACK");
    until(connection, queue, state, |state| {
        state
            .window_configurations
            .get(&top_id)
            .is_some_and(|(_, _, resizing)| !resizing)
            && state.pointer_surface == Some(target)
    });
    let restored = 0xffff_2001;
    surface.attach(Some(original), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    surface.frame(qh, ());
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, restored);
    surface.commit();
    until(connection, queue, state, |state| {
        state.presented.contains_key(&restored)
    });
    assert!(state.presented[&restored].2 > state.presented[&grown].2);
    assert_eq!(state.buttons.len(), presses);
    assert_eq!(state.released_buttons, releases);
    assert_eq!(state.focus, Some(target));
    modifier(
        connection,
        queue,
        state,
        target,
        "OWNER_RESIZE_RELEASE",
        false,
    );
    larger.destroy();
    pool.destroy();
    queue.roundtrip(state).unwrap();
    let escape_presses = state.keys.iter().filter(|(_, key)| *key == 1).count();
    let escape_releases = state
        .key_releases
        .iter()
        .filter(|(_, key)| *key == 1)
        .count();
    modifier(connection, queue, state, target, "OWNER_CANCEL_ARM", true);
    let enters = state.pointer_enters;
    marker("OWNER_CANCEL");
    until(connection, queue, state, |state| {
        state.pointer_surface.is_none()
    });
    marker("OWNER_CANCEL_ESCAPE");
    until(connection, queue, state, |state| {
        state.pointer_enters > enters && state.pointer_surface == Some(target)
    });
    modifier(
        connection,
        queue,
        state,
        target,
        "OWNER_CANCEL_RELEASE",
        false,
    );
    assert_eq!(
        state.keys.iter().filter(|(_, key)| *key == 1).count(),
        escape_presses
    );
    assert_eq!(
        state
            .key_releases
            .iter()
            .filter(|(_, key)| *key == 1)
            .count(),
        escape_releases
    );
    assert_eq!(state.buttons.len(), presses);
    assert_eq!(state.released_buttons, releases);
    keyboard_operation::run(connection, queue, state, qh, (surface, top, original));
    maximized_move::run(connection, queue, state, qh, (surface, top, original));
    // Restore normal admission placement for the following independent input cases.
    surface.attach(None, 0, 0);
    surface.commit();
    queue.roundtrip(state).unwrap();
    let configurations = state.configured.iter().filter(|id| **id == target).count();
    surface.commit();
    until(connection, queue, state, |state| {
        state.configured.iter().filter(|id| **id == target).count() > configurations
    });
    let remapped = 0xffff_2002;
    surface.attach(Some(original), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    surface.frame(qh, ());
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, remapped);
    surface.commit();
    until(connection, queue, state, |state| {
        state.focus == Some(target) && state.presented.contains_key(&remapped)
    });
    println!(
        "native session: Alt mouse move and resize preserve the grabbed point, present committed geometry and consume button edges; Escape releases capture without leaking keys"
    );
}
