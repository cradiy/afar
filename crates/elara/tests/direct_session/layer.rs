use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

#[derive(Default)]
pub(super) struct Layers {
    pub manager: Option<shell::ZwlrLayerShellV1>,
    configures: Vec<(u32, u32, u32)>,
}
delegate_noop!(Probe: shell::ZwlrLayerShellV1);
impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            layer::Event::Configure {
                serial,
                width,
                height,
            } => state.layers.configures.push((serial, width, height)),
            layer::Event::Closed => panic!("the native shell layer closed before acceptance"),
            _ => unreachable!(),
        }
    }
}

pub(super) fn client() {
    let connection = Connection::connect_to_env().unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let mut state = Probe::default();
    connection.display().get_registry(&qh, ());
    queue.roundtrip(&mut state).unwrap();
    queue.roundtrip(&mut state).unwrap();
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let role = state.layers.manager.as_ref().unwrap().get_layer_surface(
        &surface,
        None,
        shell::Layer::Bottom,
        "elara-native-validation".into(),
        &qh,
        (),
    );
    let empty = state.compositor.as_ref().unwrap().create_region(&qh, ());
    surface.set_input_region(Some(&empty));
    let mut previous = None;
    for (round, color) in [0xff00ff00u32, 0xffff0000].into_iter().enumerate() {
        role.set_size(32, 16);
        role.set_anchor(layer::Anchor::Bottom | layer::Anchor::Right);
        role.set_exclusive_zone(-1);
        let count = state.layers.configures.len();
        surface.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.layers.configures.len() > count
        });
        let (serial, width, height) = *state.layers.configures.last().unwrap();
        assert_eq!((width, height), (32, 16));
        role.ack_configure(serial);
        let mut file = File::from(memfd_create("native-layer", MemfdFlags::CLOEXEC).unwrap());
        let bytes: Vec<_> = std::iter::repeat_n(color.to_ne_bytes(), 32 * 16)
            .flatten()
            .collect();
        file.write_all(&bytes).unwrap();
        let pool =
            state
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), bytes.len() as i32, &qh, ());
        let buffer = pool.create_buffer(0, 32, 16, 128, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 32, 16);
        let frames = state.frames;
        surface.frame(&qh, ());
        let id = 100 + round as u32;
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(&surface, &qh, id);
        surface.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.frames > frames && state.presented.contains_key(&id)
        });
        let (time, refresh, sequence, flags) = state.presented[&id];
        assert!(refresh > 0 && sequence > 0);
        assert!(flags.contains(
            wp_presentation_feedback::Kind::Vsync | wp_presentation_feedback::Kind::HwCompletion
        ));
        if let Some((old_time, old_sequence)) = previous {
            assert!(time > old_time && sequence > old_sequence);
        }
        previous = Some((time, sequence));
        assert_eq!(state.presentation_outputs[&id].len(), 1);
        super::capture::run(
            &connection,
            &mut queue,
            &mut state,
            &qh,
            &surface,
            color,
            round as u32,
        );
        surface.attach(None, 0, 0);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        buffer.destroy();
        pool.destroy();
    }
    role.destroy();
    surface.destroy();
    queue.roundtrip(&mut state).unwrap();
    std::fs::write(
        std::env::var_os("ELARA_NATIVE_SHELL_READY").unwrap(),
        b"presented and remapped\n",
    )
    .unwrap();
}
