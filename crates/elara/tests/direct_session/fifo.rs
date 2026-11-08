use super::*;
use wayland_protocols::wp::fifo::v1::client::{wp_fifo_manager_v1, wp_fifo_v1};

delegate_noop!(Probe: wp_fifo_manager_v1::WpFifoManagerV1);
delegate_noop!(Probe: wp_fifo_v1::WpFifoV1);

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
) {
    let manager = state.layers.fifo.take().unwrap();
    let fifo = manager.get_fifo(surface, qh, ());
    let mut buffers = Vec::new();
    let previous = state.presented.values().map(|entry| entry.2).max().unwrap();
    // No damage, presentation feedback or frame callback can drive this refresh.
    // FIFO alone must pace the currently displayed blue framebuffer.
    fifo.set_barrier();
    surface.commit();
    for (index, color) in [0xff00ff00u32, 0xffff0000].into_iter().enumerate() {
        let mut file = File::from(memfd_create("native-fifo", MemfdFlags::CLOEXEC).unwrap());
        let pixels: Vec<_> = std::iter::repeat_n(color.to_ne_bytes(), 32 * 16)
            .flatten()
            .collect();
        file.write_all(&pixels).unwrap();
        let pool =
            state
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), pixels.len() as i32, qh, ());
        let buffer = pool.create_buffer(0, 32, 16, 128, wl_shm::Format::Xrgb8888, qh, ());
        fifo.wait_barrier();
        if index == 0 {
            fifo.set_barrier();
        }
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 32, 16);
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, qh, 400 + index as u32);
        surface.commit();
        buffers.push((buffer, pool));
    }
    fifo.destroy();
    manager.destroy();
    until(connection, queue, state, |state| {
        state.presented.contains_key(&400) && state.presented.contains_key(&401)
    });
    let green = state.presented[&400];
    let red = state.presented[&401];
    assert!(
        green.2 >= previous + 2,
        "unchanged FIFO content skipped its refresh cycle"
    );
    assert!(
        red.2 > green.2 && red.0 > green.0,
        "FIFO updates shared a display refresh"
    );
    super::capture::run(connection, queue, state, qh, surface, 0xffff0000, 10);
    for (buffer, pool) in buffers {
        buffer.destroy();
        pool.destroy();
    }
}
