use super::*;
use wayland_protocols::wp::{
    alpha_modifier::v1::client::wp_alpha_modifier_v1,
    commit_timing::v1::client::{wp_commit_timer_v1, wp_commit_timing_manager_v1},
    fifo::v1::client::wp_fifo_manager_v1,
    single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1 as pixels,
    viewporter::client::{wp_viewport, wp_viewporter},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

#[derive(Default)]
pub(super) struct Layers {
    pub manager: Option<shell::ZwlrLayerShellV1>,
    pub pixels: Option<pixels::WpSinglePixelBufferManagerV1>,
    pub viewporter: Option<wp_viewporter::WpViewporter>,
    pub timing: Option<wp_commit_timing_manager_v1::WpCommitTimingManagerV1>,
    pub fifo: Option<wp_fifo_manager_v1::WpFifoManagerV1>,
    pub alpha: Option<wp_alpha_modifier_v1::WpAlphaModifierV1>,
    pub(super) configures: Vec<(u32, u32, u32)>,
}
delegate_noop!(Probe: shell::ZwlrLayerShellV1);
delegate_noop!(Probe: pixels::WpSinglePixelBufferManagerV1);
delegate_noop!(Probe: wp_viewporter::WpViewporter);
delegate_noop!(Probe: wp_viewport::WpViewport);
delegate_noop!(Probe: wp_commit_timing_manager_v1::WpCommitTimingManagerV1);
delegate_noop!(Probe: wp_commit_timer_v1::WpCommitTimerV1);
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
    until(&connection, &mut queue, &mut state, |state| {
        state.output_mode.is_some()
    });
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let viewport = state
        .layers
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&surface, &qh, ());
    let role = state.layers.manager.as_ref().unwrap().get_layer_surface(
        &surface,
        None,
        shell::Layer::Bottom,
        "afar-native-validation".into(),
        &qh,
        (),
    );
    let empty = state.compositor.as_ref().unwrap().create_region(&qh, ());
    surface.set_input_region(Some(&empty));
    let mut previous = None;
    for (round, color) in [0xff00ff00u32, 0xffff0000, 0xff0000ff]
        .into_iter()
        .enumerate()
    {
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
        let (buffer, pool) = if round == 2 {
            viewport.set_destination(32, 16);
            let pixels = state.layers.pixels.take().unwrap();
            let buffer = pixels.create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &qh, ());
            pixels.destroy();
            (buffer, None)
        } else {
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
            (buffer, Some(pool))
        };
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
        let deadline = if round == 2 {
            let timer = state
                .layers
                .timing
                .as_ref()
                .unwrap()
                .get_timer(&surface, &qh, ());
            let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
            let deadline =
                Duration::new(now.tv_sec as u64, now.tv_nsec as u32) + Duration::from_millis(100);
            timer.set_timestamp(
                (deadline.as_secs() >> 32) as u32,
                deadline.as_secs() as u32,
                deadline.subsec_nanos(),
            );
            // Pending constraints survive destroying the controller before commit.
            timer.destroy();
            Some(deadline)
        } else {
            None
        };
        surface.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.frames > frames && state.presented.contains_key(&id)
        });
        let (time, refresh, sequence, flags) = state.presented[&id];
        if let Some(deadline) = deadline {
            assert!(
                time >= deadline,
                "KMS presented a timed commit before its deadline"
            );
            println!(
                "native session: timed single-pixel content reached KMS after its deadline without client wakeups"
            );
        }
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
        if round == 2 {
            super::fifo::run(&connection, &mut queue, &mut state, &qh, &surface);
            super::alpha_modifier::run(&connection, &mut queue, &mut state, &qh, &surface);
        }
        surface.attach(None, 0, 0);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        buffer.destroy();
        if let Some(pool) = pool {
            pool.destroy();
        }
    }
    role.destroy();
    viewport.destroy();
    surface.destroy();
    queue.roundtrip(&mut state).unwrap();
    super::keyboard_operation::cursor_feedback(&connection, &mut queue, &mut state, &qh);
    std::fs::write(
        std::env::var_os("AFAR_NATIVE_SHELL_READY").unwrap(),
        b"presented and remapped\n",
    )
    .unwrap();
}
