use smithay::{
    backend::input::{Axis, AxisRelativeDirection, AxisSource, ButtonState, InputTime},
    input::pointer::{AxisFrame, CursorIcon},
    reexports::calloop::{Dispatcher, EventLoop, PostAction},
};
use wayland_client::protocol::wl_pointer;

use super::*;

mod constraints;
mod gestures;
mod relative;
mod shape;
mod virtual_pointer;
mod warp;
mod x11;

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Enter(u32, f64, f64, u32),
    Leave(u32),
    Motion(f64, f64),
    Button(u32, wl_pointer::ButtonState, u32),
    Axis(wl_pointer::Axis, f64),
    Source(wl_pointer::AxisSource),
    Stop(wl_pointer::Axis),
    V120(wl_pointer::Axis, i32),
    Direction(wl_pointer::Axis, wl_pointer::AxisRelativeDirection),
    Frame,
}
pub(super) type Events = Arc<Mutex<Vec<Event>>>;

impl Dispatch<wl_pointer::WlPointer, Events> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        events: &Events,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => Event::Enter(surface.id().protocol_id(), surface_x, surface_y, serial),
            wl_pointer::Event::Leave { surface, .. } => Event::Leave(surface.id().protocol_id()),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => Event::Motion(surface_x, surface_y),
            wl_pointer::Event::Button {
                button,
                state,
                serial,
                ..
            } => Event::Button(button, state.into_result().unwrap(), serial),
            wl_pointer::Event::Axis { axis, value, .. } => {
                Event::Axis(axis.into_result().unwrap(), value)
            }
            wl_pointer::Event::AxisSource { axis_source } => {
                Event::Source(axis_source.into_result().unwrap())
            }
            wl_pointer::Event::AxisStop { axis, .. } => Event::Stop(axis.into_result().unwrap()),
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                Event::V120(axis.into_result().unwrap(), value120)
            }
            wl_pointer::Event::AxisRelativeDirection { axis, direction } => Event::Direction(
                axis.into_result().unwrap(),
                direction.into_result().unwrap(),
            ),
            wl_pointer::Event::Frame => Event::Frame,
            _ => panic!("unexpected pointer event"),
        };
        events.lock().unwrap().push(event);
    }
}

pub(super) fn bind(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (wl_pointer::WlPointer, Events) {
    let events = Events::default();
    let pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), events.clone());
    client.sync(server);
    (pointer, events)
}
pub(super) fn take(events: &Events) -> Vec<Event> {
    std::mem::take(&mut *events.lock().unwrap())
}
fn time() -> InputTime {
    InputTime::from_millis(100)
}
fn motion(server: &mut WaylandServer, x: f64, y: f64) {
    server.pointer_motion((x, y).into(), time());
}
fn placed(
    client: &mut TestClient,
    server: &mut WaylandServer,
    x: i32,
) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let buffer = pixels(client, 3);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (x, 0).into());
    (native, buffer, id)
}
fn enter(events: &Events) -> u32 {
    events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| {
            if let Event::Enter(_, _, _, serial) = event {
                Some(*serial)
            } else {
                None
            }
        })
        .unwrap()
}
pub(super) fn buttons(events: &[Event]) -> Vec<(u32, wl_pointer::ButtonState)> {
    events
        .iter()
        .filter_map(|event| {
            if let Event::Button(button, state, _) = event {
                Some((*button, *state))
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn movement_scene_changes_and_stationary_commits_preserve_pointer_and_keyboard_separation() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (first, _ba, aid) = placed(&mut a, &mut server, 0);
    let (_second, _bb, bid) = placed(&mut b, &mut server, 3);
    let (_pa, ea) = bind(&mut a, &mut server);
    let (_pb, eb) = bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&aid));
    motion(&mut server, 1.25, 0.5);
    a.sync(&mut server);
    assert!(matches!(
        &take(&ea)[..],
        [Event::Enter(_, 1.25, 0.5, _), Event::Frame]
    ));
    first.surface.commit();
    a.sync(&mut server);
    assert!(
        take(&ea).is_empty(),
        "a callback-only commit must not fabricate motion"
    );
    motion(&mut server, 3.5, 0.5);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(matches!(&take(&ea)[..], [Event::Leave(_), Event::Frame]));
    assert!(matches!(
        &take(&eb)[..],
        [Event::Enter(_, 0.5, 0.5, _), Event::Frame]
    ));
    server.place_window(&aid, (3, 0).into());
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&ea).is_empty());
    assert!(take(&eb).is_empty());
    server.raise_window(&aid);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(matches!(&take(&eb)[..], [Event::Leave(_), Event::Frame]));
    assert!(matches!(
        &take(&ea)[..],
        [Event::Enter(_, 0.5, 0.5, _), Event::Frame]
    ));
    assert_eq!(server.keyboard_focus(), Some(&aid));
    server.place_window(&aid, (4, 0).into());
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        server.pointer_focus(),
        Some(server.window(&bid).unwrap().surface_id().clone())
    );
}

#[test]
fn multi_button_grab_keeps_its_target_and_tracks_its_origin_until_the_last_release() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (_wa, _ba, aid) = placed(&mut a, &mut server, 0);
    let (_wb, _bb, bid) = placed(&mut b, &mut server, 4);
    let (_pa, ea) = bind(&mut a, &mut server);
    let (_pb, eb) = bind(&mut b, &mut server);
    motion(&mut server, 1.0, 0.5);
    server.pointer_button(0x110, ButtonState::Pressed, time());
    server.pointer_button(0x111, ButtonState::Pressed, time());
    motion(&mut server, 4.5, 0.5);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        server.pointer_focus(),
        Some(server.window(&aid).unwrap().surface_id().clone())
    );
    assert!(take(&eb).is_empty());
    assert!(take(&ea).contains(&Event::Motion(4.5, 0.5)));
    server.place_window(&aid, (1, 0).into());
    a.sync(&mut server);
    assert_eq!(take(&ea), [Event::Motion(3.5, 0.5), Event::Frame]);
    server.pointer_button(0x110, ButtonState::Released, time());
    b.sync(&mut server);
    assert!(take(&eb).is_empty());
    server.pointer_button(0x111, ButtonState::Released, time());
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        buttons(&take(&ea)),
        [
            (0x110, wl_pointer::ButtonState::Released),
            (0x111, wl_pointer::ButtonState::Released)
        ]
    );
    assert!(matches!(
        &take(&eb)[..],
        [Event::Enter(_, 0.5, 0.5, _), Event::Frame]
    ));
    assert_eq!(
        server.pointer_focus(),
        Some(server.window(&bid).unwrap().surface_id().clone())
    );
    server.pointer_button(0x111, ButtonState::Released, time());
    b.sync(&mut server);
    assert!(buttons(&take(&eb)).is_empty());
}

#[test]
fn cursor_serial_and_client_checks_remain_enforced_during_grabs() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (_wa, _ba, _aid) = placed(&mut a, &mut server, 0);
    let (_wb, _bb, _bid) = placed(&mut b, &mut server, 4);
    let (pa, ea) = bind(&mut a, &mut server);
    let (pb, _eb) = bind(&mut b, &mut server);
    motion(&mut server, 1.0, 0.5);
    a.sync(&mut server);
    let serial = enter(&ea);
    let cursor = a.create_surface();
    let other = b.create_surface();
    a.sync(&mut server);
    b.sync(&mut server);
    pb.set_cursor(serial, Some(&other), 0, 0);
    b.sync(&mut server);
    assert!(matches!(server.cursor_image(), CursorImage::Named(_)));
    pa.set_cursor(serial, Some(&cursor), 1, 0);
    a.sync(&mut server);
    let saved = server.cursor_image().clone();
    assert!(matches!(&saved, CursorImage::Surface { hotspot, .. } if *hotspot == (1.0,0.0).into()));
    server.pointer_button(0x110, ButtonState::Pressed, time());
    pa.set_cursor(serial.wrapping_add(1), None, 0, 0);
    a.sync(&mut server);
    assert_eq!(server.cursor_image(), &saved);
    pb.set_cursor(serial, None, 0, 0);
    b.sync(&mut server);
    assert_eq!(server.cursor_image(), &saved);
    server.pointer_button(0x110, ButtonState::Released, time());
    motion(&mut server, 4.5, 0.5);
    b.sync(&mut server);
    assert!(matches!(server.cursor_image(), CursorImage::Named(_)));
    pa.set_cursor(serial, Some(&cursor), 0, 0);
    a.sync(&mut server);
    assert!(matches!(server.cursor_image(), CursorImage::Named(_)));
}

#[test]
fn cursor_pixels_hotspot_offsets_scale_and_visibility_do_not_intercept_input() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    motion(&mut server, 2.0, 0.0);
    client.sync(&mut server);
    let serial = enter(&events);
    let cursor = client.create_surface();
    let image = client.buffer(2, 1, wl_shm::Format::Argb8888);
    write_pixels(&image.file, 0, &[0xff0000ff, 0xff00ff00]);
    image.attach(&cursor);
    cursor.commit();
    pointer.set_cursor(serial, Some(&cursor), 1, 0);
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((5, 1), (0, 0), 1.0);
    assert_eq!(
        canvas.draw(&server).0,
        [0xff123456, 0xff0000ff, 0xff00ff00, 0xff000000, 0xff000000]
    );
    assert_eq!(server.window_under((2.0, 0.5).into()).unwrap().window, id);
    cursor.offset(1, 0);
    cursor.commit();
    client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        [0xff123456, 0xff123456, 0xff0000ff, 0xff00ff00, 0xff000000]
    );
    cursor.commit();
    client.sync(&mut server);
    assert!(!canvas.draw(&server).1);
    pointer.set_cursor(serial, None, 0, 0);
    client.sync(&mut server);
    assert!(matches!(server.cursor_image(), CursorImage::Hidden));
    assert_eq!(
        canvas.draw(&server).0,
        [0xff123456, 0xff123456, 0xff123456, 0xff000000, 0xff000000]
    );
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    let mut scaled = scene::Canvas::new((10, 2), (0, 0), 2.0);
    assert_eq!(
        scaled.draw(&server).0[4..8],
        [0xff0000ff, 0xff0000ff, 0xff00ff00, 0xff00ff00]
    );
    cursor.attach(None, 0, 0);
    cursor.commit();
    client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        [0xff123456, 0xff123456, 0xff123456, 0xff000000, 0xff000000]
    );
    cursor.destroy();
    client.sync(&mut server);
    assert!(matches!(
        server.cursor_image(),
        CursorImage::Named(CursorIcon::Default)
    ));
}

#[test]
fn wheel_and_finger_frames_preserve_axis_metadata_and_stop_order() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, _id) = placed(&mut client, &mut server, 0);
    let (_pointer, events) = bind(&mut client, &mut server);
    motion(&mut server, 1.0, 0.5);
    client.sync(&mut server);
    take(&events);
    server.pointer_axis(
        AxisFrame::new(time())
            .source(AxisSource::Wheel)
            .value(Axis::Vertical, 15.0)
            .v120(Axis::Vertical, 120)
            .relative_direction(Axis::Vertical, AxisRelativeDirection::Inverted),
    );
    client.sync(&mut server);
    let received = take(&events);
    assert_eq!(
        received,
        [
            Event::Source(wl_pointer::AxisSource::Wheel),
            Event::V120(wl_pointer::Axis::VerticalScroll, 120),
            Event::Direction(
                wl_pointer::Axis::VerticalScroll,
                wl_pointer::AxisRelativeDirection::Inverted
            ),
            Event::Axis(wl_pointer::Axis::VerticalScroll, 15.0),
            Event::Frame
        ]
    );
    server.pointer_axis(
        AxisFrame::new(time())
            .source(AxisSource::Finger)
            .stop(Axis::Vertical),
    );
    client.sync(&mut server);
    assert_eq!(
        take(&events),
        [
            Event::Source(wl_pointer::AxisSource::Finger),
            Event::Stop(wl_pointer::Axis::VerticalScroll),
            Event::Frame
        ]
    );
}

#[test]
fn disappearing_targets_and_host_lifecycle_release_buttons_without_retargeting_them() {
    for case in 0..6 {
        let mut server = WaylandServer::new().unwrap();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let (wa, _ba, _aid) = placed(&mut a, &mut server, 0);
        let (_wb, _bb, _bid) = placed(&mut b, &mut server, 4);
        let (_pa, _ea) = bind(&mut a, &mut server);
        let (_pb, eb) = bind(&mut b, &mut server);
        motion(&mut server, 1.0, 0.5);
        server.pointer_button(0x110, ButtonState::Pressed, time());
        a.sync(&mut server);
        match case {
            0 => {
                wa.surface.attach(None, 0, 0);
                wa.surface.commit();
                a.sync(&mut server);
            }
            1 => {
                wa.top.destroy();
                a.sync(&mut server);
            }
            2 => {
                wa.surface.destroy();
                a.sync(&mut server);
            }
            3 => a.disconnect(&mut server),
            4 => server.set_input_active(false),
            _ => server.handle_pointer_event(
                &smithay::backend::winit::WinitEvent::PointerLeft,
                (0, 0).into(),
                1.0.into(),
            ),
        }
        assert!(server.pointer_focus().is_none(), "case {case}");
        server.set_input_active(true);
        motion(&mut server, 4.5, 0.5);
        b.sync(&mut server);
        take(&eb);
        server.pointer_button(0x110, ButtonState::Released, time());
        b.sync(&mut server);
        assert!(buttons(&take(&eb)).is_empty());
        server.pointer_button(0x110, ButtonState::Pressed, time());
        b.sync(&mut server);
        assert_eq!(
            buttons(&take(&eb)),
            [(0x110, wl_pointer::ButtonState::Pressed)]
        );
        server.close_input();
        server.set_input_active(true);
        motion(&mut server, 1.0, 0.5);
        assert!(server.pointer_focus().is_none());
    }
}

#[test]
fn cursor_only_changes_wake_the_source_and_role_conflicts_disconnect_only_the_offender() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, _id) = placed(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    let mut healthy = TestClient::connect(&mut server);
    let (_other, _buffer, _other_id) = placed(&mut healthy, &mut server, 4);
    let (_other_pointer, other_events) = bind(&mut healthy, &mut server);
    motion(&mut server, 1.0, 0.5);
    client.sync(&mut server);
    let serial = enter(&events);
    server.take_output_update();
    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    let dispatcher = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        |event, _, count: &mut usize| {
            if event.output_update {
                *count += 1;
            }
            Ok(PostAction::Continue)
        },
    );
    loop_
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let mut count = 0;
    pointer.set_cursor(serial, None, 0, 0);
    client.sync_with(|| loop_.dispatch(Duration::ZERO, &mut count).unwrap());
    assert_eq!(count, 1);
    assert!(matches!(
        dispatcher.as_source_ref().server().cursor_image(),
        CursorImage::Hidden
    ));
    pointer.set_cursor(serial, Some(&native.surface), 0, 0);
    client.connection.flush().unwrap();
    loop_
        .dispatch(Duration::from_millis(100), &mut count)
        .unwrap();
    assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
    assert_eq!(
        client.connection.protocol_error().unwrap().code,
        wl_pointer::Error::Role as u32
    );
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .pointer_focus()
            .is_none()
    );
    dispatcher
        .as_source_mut()
        .server_mut()
        .pointer_motion((4.5, 0.5).into(), time());
    healthy.sync_with(|| loop_.dispatch(Duration::ZERO, &mut count).unwrap());
    assert!(matches!(
        &take(&other_events)[..],
        [Event::Enter(_, 0.5, 0.5, _), Event::Frame]
    ));
}

#[test]
fn hidden_cursor_callbacks_stay_queued_and_old_scene_buffers_retire_independently() {
    use crate::composition::{OutputCompositor, OutputGeometry};
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, _id) = placed(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    motion(&mut server, 1.0, 0.0);
    client.sync(&mut server);
    let serial = enter(&events);
    let cursor = client.create_surface();
    let buffer = pixels(&client, 1);
    let done = Arc::new(AtomicBool::new(false));
    cursor.frame(&client.queue.handle(), done.clone());
    buffer.attach(&cursor);
    cursor.commit();
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    let cursor_id = client.server_surface(&server, &cursor).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    let elements = server
        .scene_render_elements(&mut renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, (3, 1).into())
        .unwrap();
    let mut output = OutputCompositor::new(OutputGeometry {
        size: (3, 1).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let callbacks = {
        let mut target = renderer.bind(&mut image).unwrap();
        let result = output
            .render(
                &mut renderer,
                &mut target,
                0,
                &elements,
                Color32F::new(0.0, 0.0, 0.0, 1.0),
            )
            .unwrap();
        result.sync.wait().unwrap();
        server.capture_frame_callbacks(&cursor_id, &result.states)
    };
    pointer.set_cursor(serial, None, 0, 0);
    client.sync(&mut server);
    assert_eq!(
        server.send_frame_callbacks(callbacks, Duration::from_millis(1)),
        0
    );
    assert!(!done.load(Ordering::Relaxed));
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    let callbacks = {
        let mut target = renderer.bind(&mut image).unwrap();
        let result = output
            .render(
                &mut renderer,
                &mut target,
                1,
                &elements,
                Color32F::new(0.0, 0.0, 0.0, 1.0),
            )
            .unwrap();
        result.sync.wait().unwrap();
        server.capture_frame_callbacks(&cursor_id, &result.states)
    };
    assert_eq!(
        server.send_frame_callbacks(callbacks, Duration::from_millis(2)),
        1
    );
    client.sync(&mut server);
    assert!(done.load(Ordering::Relaxed));
    cursor.destroy();
    client.sync(&mut server);
    assert_eq!(buffer.releases(), 0);
    drop(elements);
    client.sync(&mut server);
    assert_eq!(buffer.releases(), 1);
}

#[test]
fn retiring_the_grabbed_output_releases_input_before_another_output_can_receive_it() {
    let mut server = WaylandServer::new().unwrap();
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 8).into(),
        location: (0, 0).into(),
        scale: 1.,
        refresh_millihertz: 60_000,
    };
    server.publish_output(OutputDescription::nested(), configuration);
    let first = server.output_identity().unwrap();
    let mut a = TestClient::connect(&mut server);
    let (_wa, _ba, aid) = placed(&mut a, &mut server, 0);
    let (_pa, ea) = bind(&mut a, &mut server);
    let second = super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            location: (20, 0).into(),
            ..configuration
        },
    );
    server.state.outputs.focus(&second);
    let mut b = TestClient::connect(&mut server);
    let (_wb, _bb, bid) = placed(&mut b, &mut server, 20);
    let (_pb, eb) = bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&aid));
    motion(&mut server, 0.5, 0.5);
    server.pointer_button(0x110, ButtonState::Pressed, time());
    a.sync(&mut server);
    take(&ea);
    assert!(server.pointer_grabbed());
    assert!(server.remove_output(&first));
    a.sync(&mut server);
    assert!(!server.pointer_grabbed());
    assert!(server.pointer_focus().is_none());
    assert!(server.keyboard_focus().is_none());
    let released = take(&ea);
    assert_eq!(
        buttons(&released),
        [(0x110, wl_pointer::ButtonState::Released)]
    );
    assert!(
        released
            .iter()
            .any(|event| matches!(event, Event::Leave(_)))
    );
    assert!(
        !server.set_keyboard_focus(Some(&aid)),
        "an unassigned window cannot regain focus"
    );
    assert!(server.set_keyboard_focus(Some(&bid)));
    motion(&mut server, 20.5, 0.5);
    b.sync(&mut server);
    take(&eb);
    server.pointer_button(0x110, ButtonState::Released, time());
    b.sync(&mut server);
    assert!(buttons(&take(&eb)).is_empty());
    server.pointer_button(0x110, ButtonState::Pressed, time());
    b.sync(&mut server);
    assert_eq!(
        buttons(&take(&eb)),
        [(0x110, wl_pointer::ButtonState::Pressed)]
    );
}

#[test]
fn hardware_cursor_surface_candidate_extracts_shm_detects_off_output_and_falls_back_for_subsurfaces()
{
    use crate::wayland::HardwareCursorCandidate;

    let mut server = WaylandServer::new().unwrap();
    let cfg = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (100, 100).into(),
        location: (10, 20).into(),
        scale: 2.0,
        refresh_millihertz: 60_000,
    };
    server.publish_output(OutputDescription::nested(), cfg);
    let mut client = TestClient::connect(&mut server);
    let win = Native::new(&client);
    let win_buf = scene::solid(&client, (40, 40), 0xff112233);
    win.map(&mut client, &mut server, &win_buf);
    let wid = win.id(&server, &client);
    assert!(server.place_window(&wid, (10, 20).into()));
    let (wl_pointer, events) = bind(&mut client, &mut server);

    motion(&mut server, 25.0, 35.0);
    client.sync(&mut server);
    let enter_serial = take(&events)
        .into_iter()
        .find_map(|ev| match ev {
            Event::Enter(_, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();

    let cursor_surface = client.create_surface();
    let cursor_buf = client.buffer(4, 4, wl_shm::Format::Argb8888);
    write_pixels(&cursor_buf.file, 0, &[0x80ff0080; 16]);
    cursor_buf.attach(&cursor_surface);
    cursor_surface.commit();
    wl_pointer.set_cursor(enter_serial, Some(&cursor_surface), 2, 1);
    client.sync(&mut server);

    // On-output SHM cursor extracts premultiplied ARGB8888 bytes and physical location with hotspot.
    let first_key = match server.hardware_cursor_surface_candidate(cfg) {
        HardwareCursorCandidate::Hardware(bm) => {
            assert_eq!((bm.width, bm.height), (4, 4));
            assert_eq!(bm.scale, 2.0);
            // (25 - 2 - 10, 35 - 1 - 20) * 2.0 = (26, 28)
            assert_eq!(bm.location, (26, 28).into());
            assert_eq!(bm.argb.len(), 64);
            assert_eq!(&bm.argb[0..4], &0x80ff0080u32.to_ne_bytes());
            bm.key
        }
        _ => panic!("expected Hardware cursor candidate"),
    };

    // Moving the pointer keeps the exact same cache key while updating physical location.
    motion(&mut server, 30.0, 40.0);
    client.sync(&mut server);
    match server.hardware_cursor_surface_candidate(cfg) {
        HardwareCursorCandidate::Hardware(bm) => {
            assert_eq!(bm.key, first_key);
            assert_eq!(bm.location, (36, 38).into());
        }
        _ => panic!("expected Hardware cursor candidate after motion"),
    }

    // Querying an output far away classifies the cursor as Hidden (not SoftwareFallback).
    let remote_cfg = OutputConfiguration {
        location: (500, 500).into(),
        ..cfg
    };
    assert!(matches!(
        server.hardware_cursor_surface_candidate(remote_cfg),
        HardwareCursorCandidate::Hidden
    ));

    // Adding a subsurface to the cursor surface triggers clean SoftwareFallback.
    let sub = client.create_surface();
    let _sub_role = client.subsurface(&sub, &cursor_surface);
    cursor_surface.commit();
    client.sync(&mut server);
    assert!(matches!(
        server.hardware_cursor_surface_candidate(cfg),
        HardwareCursorCandidate::SoftwareFallback
    ));
}
