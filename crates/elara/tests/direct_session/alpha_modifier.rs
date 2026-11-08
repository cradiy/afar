use super::*;
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1, wp_alpha_modifier_v1,
};

delegate_noop!(Probe: wp_alpha_modifier_v1::WpAlphaModifierV1);
delegate_noop!(Probe: wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1);

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
) {
    let background = state.compositor.as_ref().unwrap().create_surface(qh, ());
    let child = state
        .subcompositor
        .as_ref()
        .unwrap()
        .get_subsurface(&background, surface, qh, ());
    child.place_below(surface);
    let mut file = File::from(memfd_create("native-alpha-underlay", MemfdFlags::CLOEXEC).unwrap());
    let bytes: Vec<_> = std::iter::repeat_n(0xff0000ffu32.to_ne_bytes(), 32 * 16)
        .flatten()
        .collect();
    file.write_all(&bytes).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, 32, 16, 128, wl_shm::Format::Xrgb8888, qh, ());
    background.attach(Some(&buffer), 0, 0);
    background.commit();
    let manager = state.layers.alpha.take().unwrap();
    let alpha = manager.get_surface(surface, qh, ());
    manager.destroy();
    alpha.set_multiplier(0x80808080);
    // Capture commits only alpha and feedback: no new root buffer or damage.
    super::capture::run(connection, queue, state, qh, surface, 0xff80007f, 20);
    alpha.destroy();
    super::capture::run(connection, queue, state, qh, surface, 0xffff0000, 21);
    child.destroy();
    background.destroy();
    buffer.destroy();
    pool.destroy();
    surface.commit();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: alpha-only commits blend XRGB over a subsurface and destruction restores opacity in captured KMS pixels"
    );
}
