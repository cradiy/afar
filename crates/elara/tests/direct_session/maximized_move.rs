use super::*;

pub(super) fn present(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
    buffer: &wl_buffer::WlBuffer,
    tag: u32,
) {
    surface.attach(Some(buffer), 0, 0);
    surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, tag);
    surface.commit();
    until(connection, queue, state, |s| s.presented.contains_key(&tag));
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
    for (index, kind) in [0, 1, 2].into_iter().enumerate() {
        let early = kind == 1;
        let floating_point = state.pointer_position.unwrap();
        top.set_maximized();
        // The state payload precedes xdg_surface.configure. Complete the request
        // roundtrip before committing content against its acknowledgement.
        queue.roundtrip(state).unwrap();
        until(connection, queue, state, |s| {
            s.window_configurations[&top_id].0 > 64 && s.window_configurations[&top_id].1 > 64
        });
        let (width, height, _) = state.window_configurations[&top_id];
        let mut file =
            File::from(memfd_create("native-maximized-move", MemfdFlags::CLOEXEC).unwrap());
        let bytes: Vec<_> =
            std::iter::repeat_n(0xff0000ffu32.to_ne_bytes(), (width * height) as usize)
                .flatten()
                .collect();
        file.write_all(&bytes).unwrap();
        let pool =
            state
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        present(
            connection,
            queue,
            state,
            qh,
            surface,
            &buffer,
            0xfffb_0000 + index as u32 * 2,
        );
        assert_eq!(state.pointer_surface, Some(target));
        if kind == 2 {
            let keys = state.keys.len();
            let released = state.key_releases.len();
            marker("MAX_KEYBOARD_MOVE");
            until(connection, queue, state, |s| {
                s.window_configurations[&top_id] == (64, 64, false)
            });
            queue.roundtrip(state).unwrap();
            marker("MAX_KEYBOARD_CONFIRM");
            until(connection, queue, state, |s| {
                s.key_releases[released..].contains(&(target, 44))
            });
            present(
                connection,
                queue,
                state,
                qh,
                surface,
                original,
                0xfffb_0001 + index as u32 * 2,
            );
            let actual = state.pointer_position.unwrap();
            assert!(
                (actual.0 - (floating_point.0 - 16.)).abs() <= 0.5 + 1. / 256.
                    && (actual.1 - floating_point.1).abs() <= 0.5 + 1. / 256.,
                "keyboard restoration changed the pointer or lost its relative move: {floating_point:?} -> {actual:?}"
            );
            for events in [&state.keys[keys..], &state.key_releases[released..]] {
                assert!(!events.iter().any(|(_, code)| [65, 38, 28].contains(code)));
            }
            buffer.destroy();
            pool.destroy();
            queue.roundtrip(state).unwrap();
            continue;
        }
        let point = state.pointer_position.unwrap();
        let before = state.keys.len();
        marker(if early {
            "MAX_MOVE_EARLY_ARM"
        } else {
            "MAX_MOVE_ARM"
        });
        until(connection, queue, state, |s| {
            s.keys[before..].contains(&(target, 56))
        });
        marker(if early {
            "MAX_MOVE_EARLY_DRAG"
        } else {
            "MAX_MOVE_DRAG"
        });
        until(connection, queue, state, |s| {
            s.window_configurations[&top_id] == (64, 64, false)
        });
        queue.roundtrip(state).unwrap();
        let before = state.key_releases.len();
        let enters = state.pointer_enters;
        if !early {
            present(
                connection,
                queue,
                state,
                qh,
                surface,
                original,
                0xfffb_0001 + index as u32 * 2,
            );
        }
        marker(if early {
            "MAX_MOVE_EARLY_RELEASE"
        } else {
            "MAX_MOVE_RELEASE"
        });
        until(connection, queue, state, |s| {
            s.pointer_enters > enters
                && s.pointer_surface == Some(target)
                && s.key_releases[before..].contains(&(target, 56))
        });
        if early {
            present(
                connection,
                queue,
                state,
                qh,
                surface,
                original,
                0xfffb_0001 + index as u32 * 2,
            );
        }
        let expected = (
            point.0 * 64. / f64::from(width),
            point.1 * 64. / f64::from(height),
        );
        let actual = state.pointer_position.unwrap();
        let tolerance = 0.5 + 1. / 256.;
        assert!(
            (actual.0 - expected.0).abs() <= tolerance
                && (actual.1 - expected.1).abs() <= tolerance,
            "restoring a maximized move lost the relative grab point: {expected:?} -> {actual:?}, early={early}"
        );
        assert_eq!(state.focus, Some(target));
        buffer.destroy();
        pool.destroy();
        queue.roundtrip(state).unwrap();
    }
    assert_eq!(state.buttons.len(), presses);
    assert_eq!(state.released_buttons, releases);
    println!(
        "native session: Alt-drag and Alt+F7 restore maximized windows on committed buffers, retain pointer anchors or keyboard deltas after early confirmation, present restored content and consume binding edges"
    );
}
