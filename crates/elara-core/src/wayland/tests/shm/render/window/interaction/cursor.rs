use smithay::input::pointer::CursorIcon;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;

use super::*;
use crate::wayland::KeyboardWindowOperation;

fn enter(events: &pointer::Events) -> u32 {
    events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Enter(_, _, _, serial) => Some(*serial),
            _ => None,
        })
        .unwrap()
}

#[test]
fn keyboard_mode_hides_client_cursor_pixels_and_callbacks_then_restores_its_latest_committed_hotspot()
 {
    let (mut server, mut client, _native, _image, id, _) = super::client_keyboard::setup();
    let (pointer, events) = pointer::bind(&mut client, &mut server);
    motion(&mut server, 11., 11.);
    client.sync(&mut server);
    let serial = enter(&events);
    let cursor = client.create_surface();
    let image = client.buffer(2, 1, wl_shm::Format::Argb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 2]);
    image.attach(&cursor);
    let done = Arc::new(AtomicBool::new(false));
    cursor.frame(&client.queue.handle(), done.clone());
    cursor.commit();
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    let cid = client.server_surface(&server, &cursor).id();
    let mut canvas = scene::Canvas::new((64, 48), (0, 0), 1.);
    let (pixels, _, visibility) = canvas.render(&server);
    assert_eq!(pixels[11 * 64 + 11], 0xff00ff00);
    let captured = server.capture_frame_callbacks(&cid, &visibility);
    server.take_output_update();
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Move));
    assert!(server.take_output_update());
    assert_eq!(canvas.draw(&server).0[11 * 64 + 11], 0xff123456);
    assert_eq!(
        server.send_frame_callbacks(captured, Duration::from_millis(1)),
        0
    );
    assert!(!done.load(Ordering::Relaxed));
    cursor.offset(1, 0);
    cursor.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[11 * 64 + 12], 0xff123456);
    assert!(server.finish_keyboard_window_interaction(&id));
    assert!(
        matches!(server.cursor_image(), CursorImage::Surface { hotspot, .. } if *hotspot == (-1., 0.).into())
    );
    let pixels = canvas.draw_frame(&mut server);
    assert_eq!(pixels[11 * 64 + 11], 0xff123456);
    assert_eq!(pixels[11 * 64 + 12], 0xff00ff00);
    client.sync(&mut server);
    assert!(done.load(Ordering::Relaxed));
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    cursor.destroy();
    client.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Move));
    assert!(server.finish_keyboard_window_interaction(&id));
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::Default)
    );
}

#[test]
fn keyboard_feedback_survives_client_hiding_shape_updates_and_pointer_focus_changes() {
    let (mut server, mut client, _native, _image, id, _) = super::client_keyboard::setup();
    let (_other, _other_image, other_id) = placed(&mut client, &mut server);
    server.place_window(&other_id, (30, 10).into());
    let (pointer, events) = pointer::bind(&mut client, &mut server);
    let shape = client.probe.cursor_shapes.as_ref().unwrap().get_pointer(
        &pointer,
        &client.queue.handle(),
        (),
    );
    motion(&mut server, 11., 11.);
    client.sync(&mut server);
    let serial = enter(&events);
    pointer.set_cursor(serial, None, 0, 0);
    client.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Hidden);
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    server.take_output_update();
    shape.set_shape(serial, Shape::Text);
    client.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Move));
    assert!(
        !server.take_output_update(),
        "an obscured cursor request woke the output"
    );
    motion(&mut server, 31., 11.);
    client.sync(&mut server);
    assert_eq!(server.pointer_focus(), Some(other_id.surface.clone()));
    shape.set_shape(enter(&events), Shape::Wait);
    client.sync(&mut server);
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Move));
    assert!(server.finish_keyboard_window_interaction(&id));
    assert_eq!(server.cursor_image(), &CursorImage::Named(CursorIcon::Wait));
    assert_eq!(server.cursor_position(), Some((31., 11.).into()));
    assert!(server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Resize));
    pointer.set_cursor(enter(&events), None, 0, 0);
    client.sync(&mut server);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::NwseResize)
    );
    assert!(server.finish_keyboard_window_interaction(&id));
    assert_eq!(server.cursor_image(), &CursorImage::Hidden);
}
