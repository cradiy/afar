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
    let floating = state.window_configurations[&top_id];
    let before = state.button_serial;
    let releases = state.released_buttons;
    marker("TOP_EDGE_PRESS");
    until(connection, queue, state, |s| s.button_serial != before);
    assert_eq!(state.pointer_surface, Some(target));
    top._move(state.seat.as_ref().unwrap(), state.button_serial.unwrap());
    queue.roundtrip(state).unwrap();
    assert!(state.pointer_surface.is_none());
    marker("TOP_EDGE_DROP");
    until(connection, queue, state, |s| {
        let (width, height, resizing) = s.window_configurations[&top_id];
        width > 64 && height > 64 && !resizing
    });
    queue.roundtrip(state).unwrap();
    let (width, height, _) = state.window_configurations[&top_id];
    let mut file = File::from(memfd_create("native-top-edge", MemfdFlags::CLOEXEC).unwrap());
    let bytes: Vec<_> = std::iter::repeat_n(0xff0000ffu32.to_ne_bytes(), (width * height) as usize)
        .flatten()
        .collect();
    file.write_all(&bytes).unwrap();
    let pool = state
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
    maximized_move::present(connection, queue, state, qh, surface, &buffer, 0xfff8_0000);
    assert_eq!(state.focus, Some(target));
    assert_eq!(state.pointer_surface, Some(target));
    assert_eq!(
        state.released_buttons, releases,
        "the captured release leaked to the client"
    );
    top.unset_maximized();
    queue.roundtrip(state).unwrap();
    until(connection, queue, state, |s| {
        s.window_configurations[&top_id] == floating
    });
    queue.roundtrip(state).unwrap();
    maximized_move::present(connection, queue, state, qh, surface, original, 0xfff8_0001);
    buffer.destroy();
    pool.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: client-initiated physical pointer move maximizes at the output top on release, presents the committed size and restores floating content"
    );
}
