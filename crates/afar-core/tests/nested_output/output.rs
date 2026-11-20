use super::*;
use std::collections::HashSet;
use wayland_client::{Proxy, WEnum, protocol::wl_output};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

#[derive(Default)]
pub(super) struct OutputProbe {
    pub resource: Option<wl_output::WlOutput>,
    pub manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    xdg: Option<zxdg_output_v1::ZxdgOutputV1>,
    mode: (i32, i32),
    logical_size: (i32, i32),
    scale: i32,
    done: usize,
    pub(super) members: HashSet<wayland_client::backend::ObjectId>,
}
impl OutputProbe {
    pub fn replace_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<Probe>) {
        if let Some(xdg) = self.xdg.take() {
            xdg.destroy();
        }
        if let Some(previous) = self.resource.replace(output) {
            previous.release();
        }
        self.bind_xdg(qh);
    }
    pub fn bind_xdg(&mut self, qh: &QueueHandle<Probe>) {
        if self.xdg.is_none()
            && let (Some(manager), Some(output)) = (&self.manager, &self.resource)
        {
            self.xdg = Some(manager.get_xdg_output(output, qh, ()));
        }
    }
    fn check(&self, configuration: OutputConfiguration) {
        assert_eq!(self.mode, (configuration.size.w, configuration.size.h));
        assert_eq!(self.scale, configuration.scale.ceil() as i32);
        assert_eq!(
            self.logical_size,
            (
                (f64::from(configuration.size.w) / configuration.scale).round() as i32,
                (f64::from(configuration.size.h) / configuration.scale).round() as i32
            )
        );
    }
}
impl Dispatch<wl_output::WlOutput, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Geometry {
                physical_width,
                physical_height,
                subpixel,
                make,
                model,
                transform,
                ..
            } => {
                assert_eq!((physical_width, physical_height), (0, 0));
                assert_eq!(subpixel, WEnum::Value(wl_output::Subpixel::Unknown));
                assert_eq!(transform, WEnum::Value(wl_output::Transform::Normal));
                assert_eq!((make.as_str(), model.as_str()), ("Afar", "Nested"));
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                assert!(
                    flags
                        .into_result()
                        .unwrap()
                        .contains(wl_output::Mode::Current | wl_output::Mode::Preferred)
                );
                assert_eq!(refresh, 0);
                probe.output.mode = (width, height);
            }
            wl_output::Event::Scale { factor } => probe.output.scale = factor,
            wl_output::Event::Done => probe.output.done += 1,
            wl_output::Event::Name { name } => assert_eq!(name, "afar-nested-0"),
            wl_output::Event::Description { description } => {
                assert_eq!(description, "Afar nested output")
            }
            _ => panic!("unexpected output event"),
        }
    }
}
delegate_noop!(Probe: zxdg_output_manager_v1::ZxdgOutputManagerV1);
impl Dispatch<zxdg_output_v1::ZxdgOutputV1, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                probe.output.logical_size = (width, height)
            }
            zxdg_output_v1::Event::LogicalPosition { x, y } => assert_eq!((x, y), (0, 0)),
            zxdg_output_v1::Event::Name { name } => assert_eq!(name, "afar-nested-0"),
            zxdg_output_v1::Event::Description { description } => {
                assert_eq!(description, "Afar nested output")
            }
            _ => panic!("xdg-output v3 must use wl_output.done"),
        }
    }
}
impl Dispatch<wl_surface::WlSurface, ()> for Probe {
    fn event(
        probe: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                assert_eq!(Some(&output), probe.output.resource.as_ref());
                assert!(probe.output.members.insert(surface.id()));
            }
            wl_surface::Event::Leave { output } => {
                assert_eq!(Some(&output), probe.output.resource.as_ref());
                assert!(probe.output.members.remove(&surface.id()));
            }
            _ => panic!("unexpected surface output event"),
        }
    }
}

fn sync(event_loop: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
}
pub(super) fn check(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    root: &afar_core::wayland::WindowId,
) {
    // Replacing the output needs one roundtrip to bind the new global and
    // another to receive its wl_output and xdg_output metadata.
    sync(event_loop, runtime, client);
    sync(event_loop, runtime, client);
    let before = runtime.output.geometry();
    client.probe.output.check(
        dispatcher
            .as_source_ref()
            .server()
            .output_configuration()
            .unwrap(),
    );
    let before_events = runtime.resize_events;
    runtime.output.window().set_maximized(false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while runtime.resize_events == before_events || runtime.output.geometry() == before {
        assert!(
            Instant::now() < deadline,
            "host unmaximize did not produce a new output geometry"
        );
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap();
    }
    sync(event_loop, runtime, client);
    let geometry = runtime.output.geometry();
    let actual = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 0,
        size: geometry.size,
        scale: geometry.scale.x,
        location: (0, 0).into(),
    };
    assert_eq!(
        dispatcher.as_source_ref().server().output_configuration(),
        Some(actual)
    );
    client.probe.output.check(actual);
    let done = client.probe.output.done;
    dispatcher.as_source_mut().server_mut().handle_output_event(
        &WinitEvent::Resized {
            size: geometry.size,
            scale_factor: 2.25,
        },
        (0, 0).into(),
    );
    sync(event_loop, runtime, client);
    client.probe.output.check(OutputConfiguration {
        scale: 2.25,
        ..actual
    });
    assert!(client.probe.output.done > done);
    let identity = dispatcher
        .as_source_ref()
        .server()
        .output_identity()
        .unwrap();
    dispatcher
        .as_source_mut()
        .server_mut()
        .configure_output(&identity, actual);
    sync(event_loop, runtime, client);
    client.probe.output.check(actual);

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
    surface.commit();
    sync(event_loop, runtime, client);
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    let file = File::from(memfd_create(c"afar-output-scale-test", MemfdFlags::CLOEXEC).unwrap());
    file.set_len(64).unwrap();
    let row = [
        0xffff0000_u32,
        0xffff0000,
        0xff00ff00,
        0xff00ff00,
        0xff0000ff,
        0xff0000ff,
        0xffffffff,
        0xffffffff,
    ];
    let bytes: Vec<_> = row
        .into_iter()
        .cycle()
        .take(16)
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&bytes, 0).unwrap();
    let pool = client.probe.shm.as_ref().unwrap().create_pool(
        file.as_fd(),
        64,
        &client.queue.handle(),
        (),
    );
    let buffer = pool.create_buffer(
        0,
        8,
        2,
        32,
        wl_shm::Format::Xrgb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    surface.set_buffer_scale(2);
    xdg.set_window_geometry(0, 0, 4, 1);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 8, 2);
    surface.commit();
    sync(event_loop, runtime, client);
    let borrow = dispatcher.as_source_ref();
    let root_surface = borrow.server().window(root).unwrap().surface_id();
    let id = borrow
        .server()
        .windows()
        .find(|window| {
            window.surface_id().same_client_as(root_surface)
                && window.surface_id().protocol_id() == surface.id().protocol_id()
        })
        .unwrap()
        .id()
        .clone();
    drop(borrow);
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&id, (0, 0).into());
    sync(event_loop, runtime, client);
    assert!(client.probe.output.members.contains(&surface.id()));
    let scene = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &scene, RGBW);
    drop(scene);
    let scene = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(
            runtime.output.renderer(),
            None,
            (0, 0).into(),
            geometry.scale,
        )
        .unwrap();
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(runtime, &scene, Color32F::new(0.0, 0.0, 0.0, 1.0));
    drop(retire_scene(event_loop, runtime, frame.sync, scene));
    top.destroy();
    sync(event_loop, runtime, client);
    assert!(!client.probe.output.members.contains(&surface.id()));
    xdg.destroy();
    surface.destroy();
    buffer.destroy();
    sync(event_loop, runtime, client);
    println!(
        "passed: client output metadata, real host resize, injected fractional scale, surface membership and scale-2 GLES pixels"
    );
}
