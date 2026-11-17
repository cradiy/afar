use afar_core::wayland::{WindowId, WindowMode};

use super::*;

fn sync(loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| loop_.dispatch(Duration::from_millis(20), runtime).unwrap());
}

struct App {
    client: Client,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    top: xdg_toplevel::XdgToplevel,
    owner: WindowId,
}

impl App {
    fn new(
        loop_: &mut EventLoop<Runtime>,
        runtime: &mut Runtime,
        dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
        size: (i32, i32),
        location: (i32, i32),
    ) -> Self {
        let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&client.queue.handle(), ());
        let xdg = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &client.queue.handle(),
            (),
        );
        let top = xdg.get_toplevel(&client.queue.handle(), ());
        surface.commit();
        sync(loop_, runtime, &mut client);
        xdg.ack_configure(*client.probe.configures.last().unwrap());
        let buffer = input_method::bitmap(&client, size, 0xffff0000);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        sync(loop_, runtime, &mut client);
        let owner = {
            let source = dispatcher.as_source_ref();
            source
                .server()
                .windows()
                .find(|window| {
                    source
                        .server()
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
            .place_window(&owner, location.into());
        Self {
            client,
            surface,
            xdg,
            top,
            owner,
        }
    }

    fn commit(
        &mut self,
        loop_: &mut EventLoop<Runtime>,
        runtime: &mut Runtime,
        size: (i32, i32),
        format: wl_shm::Format,
        color: u32,
    ) {
        self.xdg
            .ack_configure(*self.client.probe.configures.last().unwrap());
        self.xdg.set_window_geometry(0, 0, size.0, size.1);
        let file =
            File::from(memfd_create(c"afar-fullscreen-native", MemfdFlags::CLOEXEC).unwrap());
        let bytes = color.to_ne_bytes().repeat((size.0 * size.1) as usize);
        file.set_len(bytes.len() as u64).unwrap();
        file.write_all_at(&bytes, 0).unwrap();
        let pool = self.client.probe.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            bytes.len() as i32,
            &self.client.queue.handle(),
            (),
        );
        let buffer = pool.create_buffer(
            0,
            size.0,
            size.1,
            size.0 * 4,
            format,
            &self.client.queue.handle(),
            Arc::new(AtomicUsize::new(0)),
        );
        pool.destroy();
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, size.0, size.1);
        self.surface.commit();
        buffer.destroy();
        sync(loop_, runtime, &mut self.client);
    }

    fn destroy(self, loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime) {
        self.top.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        let mut client = self.client;
        sync(loop_, runtime, &mut client);
    }
}

fn pixels(
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    origin: (i32, i32),
    expected: [u32; 4],
) {
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, origin.into(), 1.0.into())
        .unwrap();
    check_gpu_pixels_with_clear(
        runtime.output.renderer(),
        &elements,
        expected,
        Color32F::new(1.0, 1.0, 1.0, 1.0),
    );
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
) {
    let configuration = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let size = configuration
        .size
        .to_f64()
        .to_logical(configuration.scale)
        .to_i32_round();
    let mut below = App::new(loop_, runtime, dispatcher, (size.w, size.h), (0, 0));
    let mut app = App::new(loop_, runtime, dispatcher, (4, 2), (11, 13));
    let focus = dispatcher
        .as_source_ref()
        .server()
        .keyboard_focus()
        .cloned();
    let stack = dispatcher
        .as_source_ref()
        .server()
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect::<Vec<_>>();
    app.top.set_fullscreen(None);
    sync(loop_, runtime, &mut app.client);
    assert_eq!(app.client.probe.size, (size.w, size.h));
    assert_eq!(
        dispatcher
            .as_source_ref()
            .server()
            .window(&app.owner)
            .unwrap()
            .mode(),
        WindowMode::Normal
    );
    app.commit(loop_, runtime, (4, 2), wl_shm::Format::Argb8888, 0);
    let location = ((size.w - 4) / 2, (size.h - 2) / 2);
    {
        let source = dispatcher.as_source_ref();
        let server = source.server();
        assert_eq!(
            server.window(&app.owner).unwrap().location(),
            Some(location.into())
        );
        assert_eq!(server.keyboard_focus(), focus.as_ref());
        assert_eq!(
            server
                .stacked_windows()
                .map(|window| window.id().clone())
                .collect::<Vec<_>>(),
            stack
        );
        assert_eq!(
            server
                .window_under((f64::from(location.0) + 0.5, f64::from(location.1) + 0.5).into())
                .unwrap()
                .window,
            app.owner
        );
        assert!(server.window_under((1.0, 1.0).into()).is_none());
    }
    pixels(runtime, dispatcher, (1, 1), [0xff000000; 4]);
    pixels(runtime, dispatcher, location, [0xff000000; 4]);
    // Premultiplied blue over opaque black, with unrelated red below it.
    // Repeated fullscreen replies must not restore the old floating size.
    app.top.set_fullscreen(None);
    sync(loop_, runtime, &mut app.client);
    app.commit(loop_, runtime, (4, 2), wl_shm::Format::Argb8888, 0x80000080);
    pixels(runtime, dispatcher, location, [0xff800000; 4]);
    let hidden = Arc::new(AtomicBool::new(false));
    below
        .surface
        .frame(&below.client.queue.handle(), hidden.clone());
    below.surface.commit();
    sync(loop_, runtime, &mut below.client);
    let below_surface = dispatcher
        .as_source_ref()
        .server()
        .window(&below.owner)
        .unwrap()
        .surface_id()
        .clone();
    let callbacks = compose_callbacks(loop_, runtime, dispatcher, &below_surface);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(10)),
        0
    );
    sync(loop_, runtime, &mut below.client);
    assert!(!hidden.load(Ordering::Relaxed));
    app.top.unset_fullscreen();
    sync(loop_, runtime, &mut app.client);
    assert_eq!(app.client.probe.size, (4, 2));
    app.commit(loop_, runtime, (4, 2), wl_shm::Format::Xrgb8888, 0xff0000ff);
    assert_eq!(
        dispatcher
            .as_source_ref()
            .server()
            .window(&app.owner)
            .unwrap()
            .location(),
        Some((11, 13).into())
    );
    let callbacks = compose_callbacks(loop_, runtime, dispatcher, &below_surface);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(11)),
        1
    );
    sync(loop_, runtime, &mut below.client);
    assert!(hidden.load(Ordering::Relaxed));
    app.top.set_maximized();
    sync(loop_, runtime, &mut app.client);
    app.commit(
        loop_,
        runtime,
        (size.w, size.h),
        wl_shm::Format::Xrgb8888,
        0xff00ff00,
    );
    assert_eq!(
        dispatcher
            .as_source_ref()
            .server()
            .window(&app.owner)
            .unwrap()
            .location(),
        Some(configuration.location)
    );
    pixels(
        runtime,
        dispatcher,
        (size.w - 4, size.h - 1),
        [0xff00ff00; 4],
    );
    app.top.unset_maximized();
    sync(loop_, runtime, &mut app.client);
    assert_eq!(app.client.probe.size, (4, 2));
    app.commit(loop_, runtime, (4, 2), wl_shm::Format::Xrgb8888, 0xff0000ff);
    app.destroy(loop_, runtime);
    below.destroy(loop_, runtime);
    println!(
        "passed: native maximize/fullscreen commits and restore, transparent GLES isolation, centered content, black border, hit mask and occluded callback ownership"
    );
}
