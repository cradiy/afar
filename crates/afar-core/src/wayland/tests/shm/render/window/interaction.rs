use smithay::backend::{
    input::{ButtonState, InputTime},
    winit::WinitEvent,
};
use wayland_client::protocol::wl_pointer;

use super::{
    pointer::{self, Event},
    *,
};

mod client_keyboard;
mod cursor;
mod drop;
mod escape;
mod keyboard_operation;
mod owner;
mod pan;
mod preview;
mod restore;
mod suspension;
mod touch;

fn motion(server: &mut WaylandServer, x: f64, y: f64) {
    server.pointer_motion((x, y).into(), InputTime::now());
}
fn button(server: &mut WaylandServer, code: u32, state: ButtonState) {
    server.pointer_button(code, state, InputTime::now());
}
fn placed(client: &mut TestClient, server: &mut WaylandServer) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let buffer = client.buffer(4, 4, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &[0xff123456; 16]);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (10, 10).into());
    (native, buffer, id)
}
fn press(
    client: &mut TestClient,
    server: &mut WaylandServer,
    events: &pointer::Events,
    code: u32,
) -> u32 {
    button(server, code, ButtonState::Pressed);
    client.sync(server);
    events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| {
            if let Event::Button(_, wl_pointer::ButtonState::Pressed, serial) = event {
                Some(*serial)
            } else {
                None
            }
        })
        .unwrap()
}
fn resize(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    serial: u32,
    edge: xdg_toplevel::ResizeEdge,
) {
    native
        .top
        .resize(client.probe.seat.as_ref().unwrap(), serial, edge);
    client.sync(server);
    if latest(native).2 {
        native.xdg.ack_configure(latest(native).0);
        client.sync(server);
    }
}
fn latest(native: &Native) -> (u32, (i32, i32), bool) {
    let events = native.events.lock().unwrap();
    let resizing = events
        .states
        .last()
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|bytes| u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Resizing as u32);
    (
        *events.serials.last().unwrap(),
        *events.sizes.last().unwrap(),
        resizing,
    )
}
fn commit_size(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    serial: u32,
    width: i32,
    height: i32,
) -> TestBuffer {
    native.xdg.ack_configure(serial);
    commit_pixels(native, client, server, width, height)
}

fn commit_pixels(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    width: i32,
    height: i32,
) -> TestBuffer {
    let buffer = client.buffer(width, height, wl_shm::Format::Xrgb8888);
    write_pixels(
        &buffer.file,
        0,
        &vec![0xff123456; (width * height) as usize],
    );
    native.xdg.set_window_geometry(0, 0, width, height);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(server);
    buffer
}

#[test]
fn move_rejects_foreign_windows_stale_serials_and_released_initiating_buttons() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut a, &mut server);
    let (other, _other_buffer, other_id) = placed(&mut b, &mut server);
    let (sibling, _sibling_buffer, sibling_id) = placed(&mut a, &mut server);
    server.place_window(&other_id, (20, 10).into());
    server.place_window(&sibling_id, (30, 10).into());
    let (_pa, events) = pointer::bind(&mut a, &mut server);
    motion(&mut server, 11.0, 11.0);
    let serial = press(&mut a, &mut server, &events, 0x110);
    other.top._move(b.probe.seat.as_ref().unwrap(), serial);
    b.sync(&mut server);
    sibling.top._move(a.probe.seat.as_ref().unwrap(), serial);
    native
        .top
        ._move(a.probe.seat.as_ref().unwrap(), serial.wrapping_add(1));
    a.sync(&mut server);
    assert!(server.state.interaction.is_none());
    button(&mut server, 0x111, ButtonState::Pressed);
    button(&mut server, 0x110, ButtonState::Released);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(
        server.state.pointer.is_grabbed(),
        "the second button still has an implicit grab"
    );
    assert!(
        server.state.interaction.is_none(),
        "a released initiating button must not authorize move"
    );
    button(&mut server, 0x111, ButtonState::Released);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(server.state.interaction.is_none());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );

    let serial = press(&mut a, &mut server, &events, 0x110);
    // A different seat is test-only boundary input; production still exposes one seat.
    let _foreign = server
        .state
        .seats
        .new_wl_seat(&server.display.handle(), "test-other-seat");
    a.sync(&mut server);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(server.state.interaction.is_none());
}

#[test]
fn subsurface_move_uses_current_position_and_ends_on_its_initiating_button() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut a, &mut server);
    let (_other, _other_buffer, other_id) = placed(&mut b, &mut server);
    server.place_window(&other_id, (20, 10).into());
    server.set_keyboard_focus(Some(&other_id));
    let stack = server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect::<Vec<_>>();
    let child = a.create_surface();
    let sub = a.subsurface(&child, &native.surface);
    sub.set_position(1, 1);
    let child_buffer = pixels(&a, 2);
    child_buffer.attach(&child);
    child.commit();
    native.surface.commit();
    a.sync(&mut server);
    let (_pa, events) = pointer::bind(&mut a, &mut server);
    let (_pb, other_events) = pointer::bind(&mut b, &mut server);
    motion(&mut server, 11.0, 11.0);
    let serial = press(&mut a, &mut server, &events, 0x111);
    motion(&mut server, 12.0, 11.0);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(server.state.interaction.is_some());
    assert!(server.pointer_focus().is_none());
    pointer::take(&events);
    motion(&mut server, 12.0, 11.0);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into()),
        "delayed request must not jump"
    );
    button(&mut server, 0x110, ButtonState::Pressed);
    motion(&mut server, 22.0, 11.0);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 10).into())
    );
    button(&mut server, 0x111, ButtonState::Released);
    assert!(server.state.interaction.is_none());
    let drop = server.take_window_move_drop().unwrap();
    assert_eq!(drop.window, id);
    assert_eq!(drop.start, (11., 11.).into());
    assert_eq!(drop.location, (22., 11.).into());
    assert!(server.take_window_move_drop().is_none());
    assert_eq!(server.keyboard_focus(), Some(&other_id));
    assert_eq!(
        server
            .stacked_windows()
            .map(|window| window.id().clone())
            .collect::<Vec<_>>(),
        stack
    );
    b.sync(&mut server);
    pointer::take(&other_events);
    button(&mut server, 0x110, ButtonState::Released);
    b.sync(&mut server);
    assert!(pointer::buttons(&pointer::take(&other_events)).is_empty());
    a.sync(&mut server);
    assert!(pointer::buttons(&pointer::take(&events)).is_empty());
    let mut canvas = scene::Canvas::new((30, 16), (0, 0), 1.0);
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[10 * 30 + 10], 0xff000000);
    assert_eq!(pixels[10 * 30 + 20], 0xff123456);
}

#[test]
fn all_resize_edges_anchor_committed_geometry_and_ack_alone_does_not_resize() {
    use xdg_toplevel::ResizeEdge::*;
    for (edge, size, position) in [
        (Top, (4, 2), (10, 12)),
        (Bottom, (4, 6), (10, 10)),
        (Left, (2, 4), (12, 10)),
        (Right, (6, 4), (10, 10)),
        (TopLeft, (2, 2), (12, 12)),
        (TopRight, (6, 2), (10, 12)),
        (BottomLeft, (2, 6), (12, 10)),
        (BottomRight, (6, 6), (10, 10)),
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut client = TestClient::connect(&mut server);
        let (native, _buffer, id) = placed(&mut client, &mut server);
        let (_pointer, events) = pointer::bind(&mut client, &mut server);
        motion(&mut server, 11.0, 11.0);
        let serial = press(&mut client, &mut server, &events, 0x110);
        resize(&native, &mut client, &mut server, serial, edge);
        motion(&mut server, 13.0, 13.0);
        client.sync(&mut server);
        let (configure, suggested, resizing) = latest(&native);
        assert_eq!(suggested, size, "{edge:?}");
        assert!(resizing);
        native.xdg.ack_configure(configure);
        client.sync(&mut server);
        assert_eq!(
            server.window(&id).unwrap().geometry().unwrap().size,
            (4, 4).into()
        );
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((10, 10).into())
        );
        let _buffer = commit_pixels(&native, &mut client, &mut server, size.0, size.1);
        assert_eq!(
            server.window(&id).unwrap().geometry().unwrap().size,
            size.into()
        );
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some(position.into()),
            "{edge:?}"
        );
        button(&mut server, 0x110, ButtonState::Released);
        client.sync(&mut server);
        assert!(!latest(&native).2);
        for capabilities in &native.events.lock().unwrap().capabilities {
            super::mode::assert_capabilities(capabilities);
        }
    }
}

#[test]
fn resize_uses_committed_limits_and_rejects_empty_and_undefined_edges() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, _id) = placed(&mut client, &mut server);
    native.top.set_min_size(2, 3);
    native.top.set_max_size(6, 7);
    native.surface.commit();
    client.sync(&mut server);
    native.top.set_min_size(5, 5);
    native.top.set_max_size(5, 5);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    motion(&mut server, 11.0, 11.0);
    let serial = press(&mut client, &mut server, &events, 0x110);
    resize(
        &native,
        &mut client,
        &mut server,
        serial,
        xdg_toplevel::ResizeEdge::None,
    );
    assert!(server.state.interaction.is_none());
    resize(
        &native,
        &mut client,
        &mut server,
        serial,
        xdg_toplevel::ResizeEdge::BottomRight,
    );
    motion(&mut server, -100.0, -100.0);
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (2, 3));
    native.xdg.ack_configure(latest(&native).0);
    client.sync(&mut server);
    motion(&mut server, 100.0, 100.0);
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (6, 7));
    native.xdg.ack_configure(latest(&native).0);
    client.sync(&mut server);
    native.surface.commit();
    client.sync(&mut server);
    motion(&mut server, 101.0, 101.0);
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (5, 5));
    native.top.set_min_size(3, 3);
    native.top.set_max_size(3, 3);
    native.surface.commit();
    client.sync(&mut server);
    native.xdg.ack_configure(latest(&native).0);
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (3, 3));
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (3, 3));
    native
        .top
        .send_request(xdg_toplevel::Request::Resize {
            seat: client.probe.seat.as_ref().unwrap().clone(),
            serial,
            edges: wayland_client::WEnum::Unknown(3),
        })
        .unwrap();
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
    assert_eq!(
        client.connection.protocol_error().unwrap().code,
        xdg_toplevel::Error::InvalidResizeEdge as u32
    );
}

#[test]
fn resize_keeps_the_opposite_corner_until_the_final_commit_and_then_retires_anchoring() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut client, &mut server);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    motion(&mut server, 11.0, 11.0);
    let serial = press(&mut client, &mut server, &events, 0x110);
    resize(
        &native,
        &mut client,
        &mut server,
        serial,
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    motion(&mut server, 9.0, 9.0);
    client.sync(&mut server);
    let older = latest(&native).0;
    native.xdg.ack_configure(older);
    client.sync(&mut server);
    motion(&mut server, 8.0, 8.0);
    client.sync(&mut server);
    let newer = latest(&native).0;
    // A cell-sized client may commit a smaller size than the suggestion.
    let _a = commit_pixels(&native, &mut client, &mut server, 5, 5);
    assert_eq!(server.window(&id).unwrap().location(), Some((9, 9).into()));
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
    let final_serial = latest(&native).0;
    assert!(!latest(&native).2);
    let _b = commit_size(&native, &mut client, &mut server, newer, 6, 6);
    assert_eq!(server.window(&id).unwrap().location(), Some((8, 8).into()));
    let _c = commit_size(&native, &mut client, &mut server, final_serial, 7, 7);
    assert_eq!(server.window(&id).unwrap().location(), Some((7, 7).into()));
    let _d = commit_pixels(&native, &mut client, &mut server, 3, 3);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((7, 7).into()),
        "retired anchoring must not affect later content changes"
    );
}

#[test]
fn unacknowledged_resize_coalesces_motion_and_still_sends_the_final_configure() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut client, &mut server);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    motion(&mut server, 11.0, 11.0);
    let serial = press(&mut client, &mut server, &events, 0x110);
    resize(
        &native,
        &mut client,
        &mut server,
        serial,
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    motion(&mut server, 9.0, 9.0);
    client.sync(&mut server);
    let first = latest(&native).0;
    let count = native.events.lock().unwrap().serials.len();
    for step in 0..100 {
        motion(&mut server, 8.0 - f64::from(step), 8.0 - f64::from(step));
    }
    motion(&mut server, -9.0, -9.0);
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 4).into()
    );
    native.xdg.ack_configure(first);
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 1);
    assert_eq!(latest(&native).1, (24, 24));
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 2);
    let (last, size, resizing) = latest(&native);
    assert!(!resizing);
    assert_eq!(size, (24, 24));
    let _buffer = commit_size(&native, &mut client, &mut server, last, 24, 24);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((-10, -10).into())
    );
}

#[test]
fn a_new_move_or_core_placement_supersedes_late_resize_commits() {
    for core in [false, true] {
        let mut server = WaylandServer::new().unwrap();
        let mut client = TestClient::connect(&mut server);
        let (native, _buffer, id) = placed(&mut client, &mut server);
        let (_pointer, events) = pointer::bind(&mut client, &mut server);
        motion(&mut server, 11.0, 11.0);
        let serial = press(&mut client, &mut server, &events, 0x110);
        resize(
            &native,
            &mut client,
            &mut server,
            serial,
            xdg_toplevel::ResizeEdge::TopLeft,
        );
        motion(&mut server, 9.0, 9.0);
        button(&mut server, 0x110, ButtonState::Released);
        client.sync(&mut server);
        let final_serial = latest(&native).0;
        if core {
            server.place_window(&id, (20, 20).into());
        } else {
            motion(&mut server, 11.0, 11.0);
            let serial = press(&mut client, &mut server, &events, 0x110);
            native
                .top
                ._move(client.probe.seat.as_ref().unwrap(), serial);
            client.sync(&mut server);
            motion(&mut server, 21.0, 21.0);
        }
        let _buffer = commit_size(&native, &mut client, &mut server, final_serial, 6, 6);
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((20, 20).into())
        );
    }
}

#[test]
fn window_and_host_teardown_cancel_both_operations_without_orphan_releases() {
    for resize_operation in [false, true] {
        for case in 0..8 {
            let mut server = WaylandServer::new().unwrap();
            let mut client = TestClient::connect(&mut server);
            let mut healthy = TestClient::connect(&mut server);
            let (native, _buffer, id) = placed(&mut client, &mut server);
            let (_other, _other_buffer, other_id) = placed(&mut healthy, &mut server);
            server.place_window(&other_id, (20, 10).into());
            let (_pointer, events) = pointer::bind(&mut client, &mut server);
            let (_other_pointer, other_events) = pointer::bind(&mut healthy, &mut server);
            motion(&mut server, 11.0, 11.0);
            let serial = press(&mut client, &mut server, &events, 0x110);
            if resize_operation {
                resize(
                    &native,
                    &mut client,
                    &mut server,
                    serial,
                    xdg_toplevel::ResizeEdge::Right,
                );
            } else {
                native
                    .top
                    ._move(client.probe.seat.as_ref().unwrap(), serial);
                client.sync(&mut server);
            }
            assert!(server.state.interaction.is_some());
            match case {
                0 => {
                    native.surface.attach(None, 0, 0);
                    native.surface.commit();
                    client.sync(&mut server);
                }
                1 => {
                    native.top.destroy();
                    client.sync(&mut server);
                }
                2 => {
                    native.surface.destroy();
                    client.sync(&mut server);
                }
                3 => client.disconnect(&mut server),
                4 => server.set_input_active(false),
                5 => {
                    server.handle_pointer_event(&WinitEvent::PointerLeft, (0, 0).into(), 1.0.into())
                }
                6 => server.close_input(),
                _ => {
                    server.shutdown().unwrap();
                }
            }
            assert!(
                server.state.interaction.is_none(),
                "resize={resize_operation}, case={case}"
            );
            if (4..7).contains(&case) && resize_operation {
                client.sync(&mut server);
                assert!(!latest(&native).2);
                assert!(server.window(&id).unwrap().is_mapped());
            }
            if case < 6 {
                server.set_input_active(true);
                motion(&mut server, 21.0, 11.0);
                healthy.sync(&mut server);
                pointer::take(&other_events);
                button(&mut server, 0x110, ButtonState::Released);
                healthy.sync(&mut server);
                assert!(pointer::buttons(&pointer::take(&other_events)).is_empty());
            }
        }
    }
}

#[test]
fn floating_magnetic_snap_aligns_moves_and_resizes_to_work_area_and_neighbors_with_shift_bypass() {
    use smithay::backend::input::{KeyState, Keycode};
    use wayland_protocols::xdg::shell::client::xdg_toplevel;

    let mut server = WaylandServer::new().unwrap();
    server.set_magnetic_snap_distance(10);
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (400, 300).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );

    let mut client = TestClient::connect(&mut server);
    let neighbor = Native::new(&client);
    let subject = Native::new(&client);
    let n_buf = client.buffer(100, 80, wl_shm::Format::Xrgb8888);
    let s_buf = client.buffer(60, 40, wl_shm::Format::Xrgb8888);
    neighbor.map(&mut client, &mut server, &n_buf);
    subject.map(&mut client, &mut server, &s_buf);
    let n_id = neighbor.id(&server, &client);
    let s_id = subject.id(&server, &client);
    server.place_window(&n_id, (100, 50).into());
    server.place_window(&s_id, (260, 120).into());

    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    client.sync(&mut server);
    server.set_keyboard_focus(Some(&s_id));

    // Move within 10px of neighbor's right edge (200) and aligned top edge (50):
    // requested (206, 55) snaps flush to (200, 50).
    motion(&mut server, 270.0, 130.0);
    let serial = press(&mut client, &mut server, &events, 0x110);
    subject.top._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    motion(&mut server, 216.0, 65.0);
    assert_eq!(server.window(&s_id).unwrap().location(), Some((200, 50).into()));

    // Dragging past threshold breaks free to exact requested position.
    motion(&mut server, 224.0, 65.0);
    assert_eq!(server.window(&s_id).unwrap().location(), Some((214, 55).into()));

    // Work-area snapping near left/top (0, 0).
    motion(&mut server, 16.0, 17.0);
    assert_eq!(server.window(&s_id).unwrap().location(), Some((0, 0).into()));

    // Holding Shift bypasses magnetic snapping even right next to an edge.
    server.keyboard_key(Keycode::new(42 + 8), KeyState::Pressed, InputTime::now());
    motion(&mut server, 216.0, 65.0);
    assert_eq!(server.window(&s_id).unwrap().location(), Some((206, 55).into()));
    server.keyboard_key(Keycode::new(42 + 8), KeyState::Released, InputTime::now());

    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);

    // Resize left edge toward neighbor's right edge (200) while preserving min_size constraint.
    server.place_window(&s_id, (230, 60).into());
    client.sync(&mut server);
    motion(&mut server, 232.0, 70.0);
    let serial = press(&mut client, &mut server, &events, 0x110);
    resize(
        &subject,
        &mut client,
        &mut server,
        serial,
        xdg_toplevel::ResizeEdge::Left,
    );
    // Requested left edge 230 - 24 = 206 -> snaps to neighbor right edge 200 -> width = 290 - 200 = 90.
    motion(&mut server, 208.0, 70.0);
    client.sync(&mut server);
    assert_eq!(subject.events.lock().unwrap().sizes.last(), Some(&(90, 40)));
    button(&mut server, 0x110, ButtonState::Released);
    client.sync(&mut server);
}
