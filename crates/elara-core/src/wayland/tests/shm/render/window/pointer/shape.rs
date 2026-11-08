use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1 as device, wp_cursor_shape_manager_v1 as manager,
};

use super::*;

delegate_noop!(Probe: manager::WpCursorShapeManagerV1);
delegate_noop!(Probe: device::WpCursorShapeDeviceV1);

fn bind_shape(
    client: &TestClient,
    pointer: &wl_pointer::WlPointer,
) -> device::WpCursorShapeDeviceV1 {
    client
        .probe
        .cursor_shapes
        .as_ref()
        .unwrap()
        .get_pointer(pointer, &client.queue.handle(), ())
}

#[test]
fn named_cursor_checks_focus_and_enter_serial_through_grabs_and_seat_suspension() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (_wa, _ba, _aid) = placed(&mut a, &mut server, 0);
    let (_wb, _bb, _bid) = placed(&mut b, &mut server, 4);
    let (pa, ea) = bind(&mut a, &mut server);
    let (pb, eb) = bind(&mut b, &mut server);
    let ca = bind_shape(&a, &pa);
    let cb = bind_shape(&b, &pb);
    motion(&mut server, 1.0, 0.5);
    a.sync(&mut server);
    let first = enter(&ea);
    server.take_output_update();
    ca.set_shape(first, device::Shape::Text);
    a.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Text));
    assert!(
        server.take_output_update(),
        "shape changes must redraw without a surface commit"
    );
    ca.set_shape(first, device::Shape::Text);
    a.sync(&mut server);
    assert!(
        !server.take_output_update(),
        "unchanged shapes must leave an idle output asleep"
    );
    cb.set_shape(first, device::Shape::Wait);
    b.sync(&mut server);
    ca.set_shape(first.wrapping_add(1), device::Shape::Wait);
    a.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Text));
    server.pointer_button(0x110, ButtonState::Pressed, time());
    motion(&mut server, 4.5, 0.5);
    ca.set_shape(first, device::Shape::Grabbing);
    a.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Grabbing)
    );
    server.pointer_button(0x110, ButtonState::Released, time());
    b.sync(&mut server);
    let second = enter(&eb);
    ca.set_shape(first, device::Shape::Wait);
    a.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Default)
    );
    cb.set_shape(second, device::Shape::AllResize);
    b.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::AllResize)
    );
    server.set_input_active(false);
    cb.set_shape(second, device::Shape::Wait);
    b.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Default)
    );
    server.set_input_active(true);
    motion(&mut server, 1.0, 0.5);
    a.sync(&mut server);
    let current = enter(&ea);
    ca.set_shape(first, device::Shape::Wait);
    a.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Default)
    );
    a.probe.cursor_shapes.as_ref().unwrap().destroy();
    ca.set_shape(current, device::Shape::DndAsk);
    a.sync(&mut server);
    ca.destroy();
    a.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::DndAsk)
    );
    pa.set_cursor(current, None, 0, 0);
    a.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Hidden);
}

#[test]
fn named_and_surface_cursor_requests_replace_each_other_without_changing_surface_roles() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, _id) = placed(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    let registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), ());
    let manager: manager::WpCursorShapeManagerV1 = registry.bind(
        client.probe.cursor_shape_global.unwrap(),
        1,
        &client.queue.handle(),
        (),
    );
    let shape = manager.get_pointer(&pointer, &client.queue.handle(), ());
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
    shape.set_shape(serial, device::Shape::Crosshair);
    client.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Crosshair)
    );
    assert_eq!(
        canvas.draw(&server).0,
        [0xff123456, 0xff123456, 0xff123456, 0xff000000, 0xff000000]
    );
    pointer.set_cursor(serial, Some(&cursor), 1, 0);
    client.sync(&mut server);
    assert!(matches!(server.cursor_image(), CursorImage::Surface { .. }));
    assert_eq!(
        canvas.draw(&server).0,
        [0xff123456, 0xff0000ff, 0xff00ff00, 0xff000000, 0xff000000]
    );
    shape.set_shape(serial, device::Shape::Text);
    cursor.destroy();
    client.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Text));
    shape.destroy();
    client.disconnect(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Default)
    );
}

#[test]
fn invalid_cursor_shapes_report_the_device_error_and_disconnect_only_the_offender() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let (_window, _buffer, _id) = placed(&mut healthy, &mut server, 0);
    let (_pointer, _events) = bind(&mut healthy, &mut server);
    motion(&mut server, 1.0, 0.5);
    healthy.sync(&mut server);
    for (version, value) in [
        (2, u32::MAX),
        (1, device::Shape::DndAsk as u32),
        (1, device::Shape::AllResize as u32),
    ] {
        let mut bad = TestClient::connect(&mut server);
        let (pointer, _) = bind(&mut bad, &mut server);
        let registry = bad
            .connection
            .display()
            .get_registry(&bad.queue.handle(), ());
        let manager: manager::WpCursorShapeManagerV1 = registry.bind(
            bad.probe.cursor_shape_global.unwrap(),
            version,
            &bad.queue.handle(),
            (),
        );
        let shape = manager.get_pointer(&pointer, &bad.queue.handle(), ());
        let object = shape.id().protocol_id();
        shape
            .send_request(device::Request::SetShape {
                serial: 0,
                shape: wayland_client::WEnum::from(value),
            })
            .unwrap();
        bad.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            bad.data.upgrade().is_none(),
            "version {version} accepted shape {value}"
        );
        assert!(bad.queue.blocking_dispatch(&mut bad.probe).is_err());
        let error = bad.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, "wp_cursor_shape_device_v1");
        assert_eq!(error.object_id, object);
        assert_eq!(error.code, device::Error::InvalidShape as u32);
        healthy.sync(&mut server);
        assert!(healthy.connection.protocol_error().is_none());
    }
}
