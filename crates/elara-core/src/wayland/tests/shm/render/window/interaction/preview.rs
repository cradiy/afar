use super::super::scene::{Canvas, solid};
use super::*;
use crate::wayland::Appearance;

#[test]
fn move_preview_blends_at_output_scale_ignores_input_and_clears_damage_when_cancelled() {
    let mut server = WaylandServer::new().unwrap();
    server.set_appearance(Appearance {
        focus_color: [1., 0., 0., 1.],
        ..Appearance::default()
    });
    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let blue = solid(&client, (120, 80), 0xff0000ff);
    below.map(&mut client, &mut server, &blue);
    let below_id = below.id(&server, &client);
    server.place_window(&below_id, (0, 0).into());
    let (native, _buffer, id) = placed(&mut client, &mut server);
    let (_pointer, _events) = pointer::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    let owner = server.window(&id).unwrap().mapping().unwrap();
    let area = Rectangle::new((60, 10).into(), (20, 20).into());
    assert!(
        !server.set_window_move_preview(Some((&owner, area))),
        "an unauthenticated preview was accepted"
    );
    motion(&mut server, 11., 11.);
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    let mut canvas = Canvas::new((180, 120), (0, 0), 1.5);
    let (before, _) = canvas.draw(&server);
    let old_pixel = 20 * 180 + 100;
    assert_eq!(before[old_pixel], 0xff0000ff);
    assert!(server.set_window_move_preview(Some((&owner, area))));
    let (visible, changed) = canvas.draw(&server);
    assert!(changed);
    assert_ne!(visible[old_pixel], before[old_pixel]);
    assert_eq!(
        visible[old_pixel] >> 24,
        0xff,
        "translucent feedback must blend over the client"
    );
    assert_eq!(
        server.window_under((65., 15.).into()).unwrap().window,
        below_id,
        "a visual insertion hint swallowed input for the underlying surface"
    );
    assert!(!server.set_window_move_preview(Some((&owner, area))));
    assert!(
        !canvas.draw(&server).1,
        "an unchanged preview damaged an idle frame"
    );
    let moved = Rectangle::new((90, 10).into(), (20, 20).into());
    server.set_window_move_preview(Some((&owner, moved)));
    let (pixels, _) = canvas.draw(&server);
    assert_eq!(
        pixels[old_pixel], before[old_pixel],
        "moving feedback left stale pixels behind"
    );
    let new_pixel = 20 * 180 + 145;
    assert_ne!(pixels[new_pixel], before[new_pixel]);
    server.keyboard_key(
        smithay::input::keyboard::Keycode::new(9),
        smithay::backend::input::KeyState::Pressed,
        InputTime::now(),
    );
    server.keyboard_key(
        smithay::input::keyboard::Keycode::new(9),
        smithay::backend::input::KeyState::Released,
        InputTime::now(),
    );
    let (cancelled, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(
        cancelled, before,
        "cancellation did not restore the original frame"
    );
    assert!(server.window_pointer_move().is_none());
    assert!(server.take_window_move_drop().is_none());
    assert!(!canvas.draw(&server).1);
    button(&mut server, 0x110, ButtonState::Released);
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    server.set_window_move_preview(Some((&owner, area)));
    canvas.draw(&server);
    native.top.destroy();
    native.xdg.destroy();
    native.surface.destroy();
    client.sync(&mut server);
    let (removed, _) = canvas.draw(&server);
    assert_eq!(
        removed[old_pixel], before[old_pixel],
        "source teardown left its preview visible"
    );
    assert!(server.window_pointer_move().is_none());
}
