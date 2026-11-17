use afar_core::wayland::{CursorImage, WindowId};
use smithay::{
    backend::input::{ButtonState, InputTime},
    reexports::winit::cursor::Cursor,
};
use wayland_client::protocol::wl_pointer;

use super::*;

#[derive(Default)]
pub(super) struct PointerProbe {
    pub resource: Option<wl_pointer::WlPointer>,
    pub focused: bool,
    serial: u32,
    pub(super) press_serial: u32,
    motions: usize,
    pub(super) buttons: Vec<(u32, wl_pointer::ButtonState)>,
    scroll: f64,
    v120: i32,
    source: Option<wl_pointer::AxisSource>,
    frames: usize,
}

impl Dispatch<wl_pointer::WlPointer, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let pointer = &mut probe.pointer;
        match event {
            wl_pointer::Event::Enter { serial, .. } => {
                pointer.serial = serial;
                pointer.focused = true;
                pointer.motions += 1;
            }
            wl_pointer::Event::Leave { .. } => pointer.focused = false,
            wl_pointer::Event::Motion { .. } => pointer.motions += 1,
            wl_pointer::Event::Button {
                button,
                state,
                serial,
                ..
            } => {
                assert!(pointer.focused);
                if state == wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed) {
                    pointer.press_serial = serial;
                }
                pointer.buttons.push((button, state.into_result().unwrap()));
            }
            wl_pointer::Event::Axis { value, .. } => {
                assert!(pointer.focused);
                pointer.scroll += value;
            }
            wl_pointer::Event::AxisValue120 { value120, .. } => pointer.v120 += value120,
            wl_pointer::Event::Frame => pointer.frames += 1,
            wl_pointer::Event::AxisSource { axis_source } => {
                pointer.source = Some(axis_source.into_result().unwrap())
            }
            wl_pointer::Event::AxisStop { .. }
            | wl_pointer::Event::AxisRelativeDirection { .. } => (),
            _ => panic!("unexpected pointer event"),
        }
    }
}

pub(super) fn apply_host_cursor(server: &WaylandServer, runtime: &mut Runtime) {
    let visible = matches!(server.cursor_image(), CursorImage::Named(_));
    if visible != runtime.host_cursor_visible {
        runtime.output.window().set_cursor_visible(visible);
        runtime.host_cursor_visible = visible;
    }
    if let CursorImage::Named(icon) = server.cursor_image() {
        runtime.output.window().set_cursor(Cursor::Icon(*icon));
    }
}

pub(super) fn dispatch_passive(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
) {
    event_loop
        .dispatch(Duration::from_millis(20), runtime)
        .unwrap();
    client.queue.dispatch_pending(&mut client.probe).unwrap();
    if let Some(read) = client.queue.prepare_read() {
        let client_fd = read.connection_fd();
        let mut fd = [PollFd::new(&client_fd, PollFlags::IN)];
        poll(&mut fd, Some(&Timespec::default())).unwrap();
        if fd[0].revents().contains(PollFlags::IN) {
            read.read().unwrap();
        }
    }
    client.queue.dispatch_pending(&mut client.probe).unwrap();
}

pub(super) fn check(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    window: &WindowId,
    surface: &wl_surface::WlSurface,
    xdg: &xdg_surface::XdgSurface,
) -> wl_buffer::WlBuffer {
    let geometry = runtime.output.geometry();
    let width = (f64::from(geometry.size.w) / geometry.scale.x).ceil() as i32;
    let height = (f64::from(geometry.size.h) / geometry.scale.y).ceil() as i32;
    let file = File::from(memfd_create(c"afar-pointer-window", MemfdFlags::CLOEXEC).unwrap());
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
    xdg.set_window_geometry(0, 0, width, height);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    if std::env::var_os("AFAR_TEST_POINTER_INPUT").is_some() {
        let motions = client.probe.pointer.motions;
        println!("ready: native pointer motion");
        let deadline = Instant::now() + Duration::from_secs(20);
        while client.probe.pointer.motions == motions {
            assert!(
                Instant::now() < deadline,
                "host pointer motion timed out: position={:?}, focus={:?}, host_focus={}, output={:?}",
                dispatcher.as_source_ref().server().cursor_position(),
                dispatcher.as_source_ref().server().pointer_focus(),
                runtime.host_focused,
                runtime.output.geometry()
            );
            dispatch_passive(event_loop, runtime, client);
        }
        assert!(client.probe.pointer.focused);
        client.probe.pointer.buttons.clear();
        client.probe.pointer.scroll = 0.0;
        client.probe.pointer.v120 = 0;
        client.probe.pointer.source = None;
        let frames = client.probe.pointer.frames;
        println!("ready: native pointer buttons and wheel");
        let deadline = Instant::now() + Duration::from_secs(20);
        while client.probe.pointer.buttons.len() < 2 || client.probe.pointer.v120 == 0 {
            assert!(
                Instant::now() < deadline,
                "host pointer button/scroll timed out: buttons={:?}, scroll={}, v120={}, focused={}, host_focus={}",
                client.probe.pointer.buttons,
                client.probe.pointer.scroll,
                client.probe.pointer.v120,
                client.probe.pointer.focused,
                runtime.host_focused
            );
            dispatch_passive(event_loop, runtime, client);
        }
        assert_eq!(
            client.probe.pointer.buttons,
            [
                (0x110, wl_pointer::ButtonState::Pressed),
                (0x110, wl_pointer::ButtonState::Released)
            ]
        );
        assert_ne!(client.probe.pointer.scroll, 0.0);
        assert_eq!(
            client.probe.pointer.source,
            Some(wl_pointer::AxisSource::Wheel)
        );
        assert!(client.probe.pointer.frames > frames);
        assert_eq!(
            dispatcher.as_source_ref().server().keyboard_focus(),
            Some(window)
        );
        println!("passed: host pointer motion, button and wheel to native client");
    }
    dispatcher
        .as_source_mut()
        .server_mut()
        .pointer_motion((1.0, 0.0).into(), InputTime::now());
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    let cursor = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let cursor_file = File::from(memfd_create(c"afar-test-cursor", MemfdFlags::CLOEXEC).unwrap());
    let view = scaling::viewport(client, &cursor, (1, 1));
    let fractional = scaling::fractional(client, &cursor);
    cursor_file.set_len(16).unwrap();
    cursor_file
        .write_all_at(&0xffffffff_u32.to_ne_bytes().repeat(4), 0)
        .unwrap();
    let pool = client.probe.shm.as_ref().unwrap().create_pool(
        cursor_file.as_fd(),
        16,
        &client.queue.handle(),
        (),
    );
    let cursor_buffer = pool.create_buffer(
        0,
        2,
        2,
        8,
        wl_shm::Format::Argb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    cursor.attach(Some(&cursor_buffer), 0, 0);
    cursor.damage_buffer(0, 0, 2, 2);
    cursor.commit();
    client.probe.pointer.resource.as_ref().unwrap().set_cursor(
        client.probe.pointer.serial,
        Some(&cursor),
        0,
        0,
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert!(!runtime.host_cursor_visible);
    // Host motion may arrive during the protocol round trip. Position this
    // synthetic sample immediately before capturing its scene snapshot.
    dispatcher
        .as_source_mut()
        .server_mut()
        .pointer_motion((1.0, 0.0).into(), InputTime::now());
    let pixels = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(
        runtime.output.renderer(),
        &pixels,
        [0xff563412, 0xffffffff, 0xff563412, 0xff563412],
    );
    drop(pixels);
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
    assert!(frame.submitted);
    drop(retire_scene(event_loop, runtime, frame.sync, scene));
    client.probe.pointer.resource.as_ref().unwrap().set_cursor(
        client.probe.pointer.serial,
        None,
        0,
        0,
    );
    fractional.destroy();
    view.destroy();
    cursor.destroy();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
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
    cursor_buffer.destroy();
    dispatcher.as_source_mut().server_mut().pointer_button(
        0x110,
        ButtonState::Pressed,
        InputTime::now(),
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    if std::env::var_os("AFAR_TEST_POINTER_INPUT").is_some() {
        println!("ready: native pointer leave");
        let deadline = Instant::now() + Duration::from_secs(20);
        while client.probe.pointer.focused {
            assert!(Instant::now() < deadline, "host pointer leave timed out");
            dispatch_passive(event_loop, runtime, client);
        }
        assert!(
            dispatcher
                .as_source_ref()
                .server()
                .pointer_focus()
                .is_none()
        );
        assert_eq!(
            client.probe.pointer.buttons.last(),
            Some(&(0x110, wl_pointer::ButtonState::Released))
        );
        assert!(runtime.host_cursor_visible);
        println!("passed: host pointer leave cancels grab and restores cursor");
    }
    buffer
}
