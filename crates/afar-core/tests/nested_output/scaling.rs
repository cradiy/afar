use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    viewporter::client::{wp_viewport, wp_viewporter},
};

use super::*;

#[derive(Default)]
pub(super) struct ScaleProbe {
    pub viewporter: Option<wp_viewporter::WpViewporter>,
    pub manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    pub events: Vec<u32>,
}

delegate_noop!(Probe: wp_viewporter::WpViewporter);
delegate_noop!(Probe: wp_viewport::WpViewport);
delegate_noop!(Probe: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            panic!("unexpected fractional-scale event");
        };
        probe.scaling.events.push(scale);
    }
}

pub(super) fn viewport(
    client: &Client,
    surface: &wl_surface::WlSurface,
    size: (i32, i32),
) -> wp_viewport::WpViewport {
    let viewport = client
        .probe
        .scaling
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(surface, &client.queue.handle(), ());
    viewport.set_destination(size.0, size.1);
    viewport
}
pub(super) fn fractional(
    client: &Client,
    surface: &wl_surface::WlSurface,
) -> wp_fractional_scale_v1::WpFractionalScaleV1 {
    client
        .probe
        .scaling
        .manager
        .as_ref()
        .unwrap()
        .get_fractional_scale(surface, &client.queue.handle(), ())
}
fn sync(loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| loop_.dispatch(Duration::from_millis(20), runtime).unwrap());
}
fn pixels(
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    scale: f64,
    side: usize,
    color: u32,
) {
    let renderer = runtime.output.renderer();
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(renderer, None, (17, 19).into(), scale.into())
        .unwrap();
    let mut texture: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, (8, 8).into())
        .unwrap();
    let mut target = renderer.bind(&mut texture).unwrap();
    let mut compositor = OutputCompositor::new(OutputGeometry {
        size: (8, 8).into(),
        scale: scale.into(),
        transform: Transform::Normal,
    });
    let frame = compositor
        .render(
            renderer,
            &mut target,
            0,
            &elements,
            Color32F::new(0., 0., 0., 1.),
        )
        .unwrap();
    frame.sync.wait().unwrap();
    let image = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size((8, 8).into()),
            Fourcc::Abgr8888,
        )
        .unwrap();
    let pixels = renderer.map_texture(&image).unwrap();
    for (i, bytes) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let expected = if i % 8 < side && i / 8 < side {
            color
        } else {
            0xff000000
        };
        assert_eq!(
            u32::from_ne_bytes(*bytes),
            expected,
            "scale {scale}, pixel ({},{})",
            i % 8,
            i / 8
        );
    }
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    restore: &afar_core::wayland::WindowId,
) {
    let previous = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let old_location = dispatcher
        .as_source_ref()
        .server()
        .window(restore)
        .unwrap()
        .location()
        .unwrap();
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(restore, (2000, 2000).into());
    let identity = dispatcher
        .as_source_ref()
        .server()
        .output_identity()
        .unwrap();
    dispatcher.as_source_mut().server_mut().configure_output(
        &identity,
        OutputConfiguration {
            scale: 1.0,
            ..previous
        },
    );
    let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg =
        client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
    let top = xdg.get_toplevel(&client.queue.handle(), ());
    let view = viewport(&client, &surface, (4, 4));
    let fractional = fractional(&client, &surface);
    surface.commit();
    sync(loop_, runtime, &mut client);
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    client.probe.scaling.events.clear();
    for (scale, side, wire) in [(1.25, 5, 150), (1.5, 6, 180), (1.75, 7, 210)] {
        dispatcher
            .as_source_mut()
            .server_mut()
            .set_output_scale(
                "afar-nested-0",
                afar_core::wayland::OutputScale::new(scale).unwrap(),
            )
            .unwrap();
        runtime.output.set_scale(Some(scale));
        sync(loop_, runtime, &mut client);
        assert_eq!(std::mem::take(&mut client.probe.scaling.events), [wire]);
        let side_i32 = side as i32;
        let file = File::from(memfd_create(c"afar-native-viewport", MemfdFlags::CLOEXEC).unwrap());
        let row = [vec![0xffff0000u32; side], vec![0xff00ff00u32; side]].concat();
        let bytes: Vec<_> = row
            .repeat(side)
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect();
        file.set_len(bytes.len() as u64).unwrap();
        file.write_all_at(&bytes, 0).unwrap();
        let pool = client.probe.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            bytes.len() as i32,
            &client.queue.handle(),
            (),
        );
        let buffer = pool.create_buffer(
            0,
            side_i32 * 2,
            side_i32,
            side_i32 * 8,
            wl_shm::Format::Xrgb8888,
            &client.queue.handle(),
            Arc::new(AtomicUsize::new(0)),
        );
        pool.destroy();
        view.set_source(
            f64::from(side_i32),
            0.,
            f64::from(side_i32),
            f64::from(side_i32),
        );
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, side_i32 * 2, side_i32);
        surface.commit();
        sync(loop_, runtime, &mut client);
        let owner = {
            let source = dispatcher.as_source_ref();
            let server = source.server();
            server
                .windows()
                .find(|window| {
                    server
                        .surface(window.surface_id())
                        .unwrap()
                        .client()
                        .unwrap()
                        .id()
                        == client.server_id
                })
                .unwrap()
                .id()
                .clone()
        };
        dispatcher
            .as_source_mut()
            .server_mut()
            .place_window(&owner, (17, 19).into());
        {
            let source = dispatcher.as_source_ref();
            let server = source.server();
            assert_eq!(
                server.window(&owner).unwrap().geometry().unwrap().size,
                (4, 4).into()
            );
            assert_eq!(
                server.window_under((20.5, 22.5).into()).unwrap().position,
                (3.5, 3.5).into()
            );
            assert!(
                server
                    .window_under((21.5, 22.5).into())
                    .is_none_or(|hit| hit.window != owner)
            );
        }
        pixels(runtime, dispatcher, scale, side, 0xff00ff00);
        view.set_source(0., 0., f64::from(side_i32), f64::from(side_i32));
        sync(loop_, runtime, &mut client);
        pixels(runtime, dispatcher, scale, side, 0xff00ff00);
        surface.commit();
        sync(loop_, runtime, &mut client);
        pixels(runtime, dispatcher, scale, side, 0xff0000ff);
        let elements = dispatcher
            .as_source_ref()
            .server()
            .scene_render_elements(
                runtime.output.renderer(),
                None,
                (17, 19).into(),
                scale.into(),
            )
            .unwrap();
        let frame = render_scene(runtime, &elements, Color32F::new(0., 0., 0., 1.));
        assert!(
            frame.submitted,
            "scale change must repaint the physical target"
        );
        let elements = retire_scene(loop_, runtime, frame.sync, elements);
        drop(settle_output(
            loop_,
            runtime,
            elements,
            Color32F::new(0., 0., 0., 1.),
        ));
        buffer.destroy();
    }
    fractional.destroy();
    view.destroy();
    top.destroy();
    xdg.destroy();
    surface.destroy();
    sync(loop_, runtime, &mut client);
    let identity = dispatcher
        .as_source_ref()
        .server()
        .output_identity()
        .unwrap();
    dispatcher
        .as_source_mut()
        .server_mut()
        .configure_output(&identity, previous);
    {
        let mut source = dispatcher.as_source_mut();
        let server = source.server_mut();
        server
            .configure_outputs(
                &[(
                    server.output_name().unwrap(),
                    afar_core::wayland::ConfiguredOutput {
                        scale: Some(afar_core::wayland::OutputScale::new(1.).unwrap()),
                        ..Default::default()
                    },
                )]
                .into(),
            )
            .unwrap();
        server.configure_outputs(&Default::default()).unwrap();
        server.place_window(restore, old_location);
    }
    runtime.output.set_scale(None);
    println!(
        "passed: 1.25/1.5/1.75 runtime output scales, fractional-scale events, cropped GLES pixels and damage settling, viewport-only commits, physical bounds and logical pointer coordinates"
    );
}
