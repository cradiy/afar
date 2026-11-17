use super::*;
use afar_core::wayland::WindowId;
use smithay::utils::Point;

fn wait(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    condition: impl Fn(&Client, &WaylandServer) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(client, dispatcher.as_source_ref().server()) {
        assert!(
            Instant::now() < deadline,
            "native move/resize input timed out"
        );
        pointer::dispatch_passive(event_loop, runtime, client);
    }
}

pub(super) fn check(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    window: &WindowId,
    native: (
        &wl_surface::WlSurface,
        &xdg_surface::XdgSurface,
        &xdg_toplevel::XdgToplevel,
    ),
) {
    let (surface, xdg, top) = native;
    let old_serial = client.probe.pointer.press_serial;
    println!("ready: native move press");
    wait(event_loop, runtime, client, dispatcher, |client, _| {
        client.probe.pointer.press_serial != old_serial
    });
    let initial = dispatcher
        .as_source_ref()
        .server()
        .window(window)
        .unwrap()
        .location()
        .unwrap();
    let start = dispatcher
        .as_source_ref()
        .server()
        .cursor_position()
        .unwrap();
    top._move(
        client.probe.keyboard.seat.as_ref().unwrap(),
        client.probe.pointer.press_serial,
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert!(!client.probe.pointer.focused);
    println!("ready: native move drag");
    wait(event_loop, runtime, client, dispatcher, |_, server| {
        server.window(window).unwrap().location() != Some(initial)
    });
    let server = dispatcher.as_source_ref();
    let moved = server.server().window(window).unwrap().location().unwrap();
    assert_eq!(
        moved,
        (initial.to_f64() + server.server().cursor_position().unwrap() - start).to_i32_round()
    );
    assert!(moved.x > initial.x && moved.y > initial.y);
    drop(server);
    println!("ready: native move release");
    wait(event_loop, runtime, client, dispatcher, |client, _| {
        client.probe.pointer.focused
    });
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(window)
    );
    println!("passed: native client interactive move");

    let old_serial = client.probe.pointer.press_serial;
    println!("ready: native resize press");
    wait(event_loop, runtime, client, dispatcher, |client, _| {
        client.probe.pointer.press_serial != old_serial
    });
    let initial_size = dispatcher
        .as_source_ref()
        .server()
        .window(window)
        .unwrap()
        .geometry()
        .unwrap()
        .size;
    top.resize(
        client.probe.keyboard.seat.as_ref().unwrap(),
        client.probe.pointer.press_serial,
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert!(client.probe.resizing);
    assert!(!client.probe.pointer.focused);
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    println!("ready: native resize drag");
    wait(event_loop, runtime, client, dispatcher, |client, _| {
        client.probe.size != (initial_size.w, initial_size.h)
    });
    assert!(client.probe.size.0 < initial_size.w && client.probe.size.1 < initial_size.h);
    assert_eq!(
        dispatcher
            .as_source_ref()
            .server()
            .window(window)
            .unwrap()
            .geometry()
            .unwrap()
            .size,
        initial_size
    );
    println!("ready: native resize release");
    wait(event_loop, runtime, client, dispatcher, |client, _| {
        !client.probe.resizing
    });
    let (width, height) = (client.probe.size.0 - 1, client.probe.size.1 - 1);
    assert!(width > 4 && height > 1);
    let file = File::from(memfd_create(c"afar-resized-window", MemfdFlags::CLOEXEC).unwrap());
    let bytes = 0xff123456_u32
        .to_ne_bytes()
        .repeat((width * height) as usize);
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
        width,
        height,
        width * 4,
        wl_shm::Format::Xrgb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    xdg.set_window_geometry(0, 0, width, height);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    let location = dispatcher
        .as_source_ref()
        .server()
        .window(window)
        .unwrap()
        .location()
        .unwrap();
    assert_eq!(
        location,
        moved + initial_size.to_point() - Point::from((width, height))
    );
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &elements, [0xff000000; 4]);
    drop(elements);
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, location, 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &elements, [0xff563412; 4]);
    drop(elements);
    let scale = runtime.output.geometry().scale;
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), scale)
        .unwrap();
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(runtime, &elements, Color32F::new(0.0, 0.0, 0.0, 1.0));
    drop(retire_scene(event_loop, runtime, frame.sync, elements));
    buffer.destroy();
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(window)
    );
    println!(
        "passed: native client interactive resize, deferred commit, opposite-corner anchoring and GLES pixels"
    );
}
