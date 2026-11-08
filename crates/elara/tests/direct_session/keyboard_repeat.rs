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
    let id = top.id().protocol_id();
    let target = surface.id().protocol_id();
    let presses = state.keys.len();
    let releases = state.key_releases.len();
    let mut buffers = Vec::new();
    marker("KEY_REPEAT_GROW");
    until(connection, queue, state, |s| {
        s.window_configurations
            .get(&id)
            .is_some_and(|&(w, h, _)| w > 64 && h == 64)
    });
    let first = state.window_configurations[&id];
    let mut commit = |queue: &mut EventQueue<Probe>, state: &mut Probe, round: u32| {
        let (width, height, _) = state.window_configurations[&id];
        let mut file = File::from(memfd_create("native-key-repeat", MemfdFlags::CLOEXEC).unwrap());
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
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, qh, 0xfffd_0000 + round);
        surface.commit();
        until(connection, queue, state, |s| {
            s.presented.contains_key(&(0xfffd_0000 + round))
        });
        queue.roundtrip(state).unwrap();
        buffers.push((buffer, pool));
        (width, height)
    };
    commit(queue, state, 0);
    until(connection, queue, state, |s| {
        s.window_configurations[&id].0 > first.0
    });
    marker("KEY_REPEAT_RELEASE");
    until(connection, queue, state, |s| {
        s.key_releases[releases..].contains(&(target, 56))
    });
    // The owner retains at most one later size while a configure is in flight.
    let current = commit(queue, state, 1);
    if state.window_configurations[&id].0 != current.0 {
        let latest = commit(queue, state, 2);
        assert_eq!(
            (
                state.window_configurations[&id].0,
                state.window_configurations[&id].1
            ),
            latest
        );
    }
    let settled = state.window_configurations[&id];
    thread::sleep(Duration::from_millis(120));
    queue.roundtrip(state).unwrap();
    assert_eq!(
        state.window_configurations[&id], settled,
        "released binding kept resizing"
    );
    assert!(!state.keys[presses..].contains(&(target, 106)));
    assert!(!state.key_releases[releases..].contains(&(target, 106)));
    surface.attach(Some(original), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, 0xfffd_0010);
    surface.commit();
    until(connection, queue, state, |s| {
        s.presented.contains_key(&0xfffd_0010)
    });
    for (buffer, pool) in buffers {
        buffer.destroy();
        pool.destroy();
    }
    queue.roundtrip(state).unwrap();
    state.keys.truncate(presses);
    state.key_releases.truncate(releases);
    println!(
        "native session: a held physical resize binding wakes the idle compositor, presents repeated sizes and stops on release without forwarding arrow keys"
    );
}
