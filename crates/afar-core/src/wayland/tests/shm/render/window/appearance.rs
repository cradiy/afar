use super::scene::{Canvas, solid};
use super::*;
use crate::wayland::{Appearance, WindowPlacement};
use smithay::utils::Rectangle;

#[test]
fn rounded_pixels_input_and_focus_damage_agree_and_idle_frames_remain_clean() {
    let mut server = WaylandServer::new().unwrap();
    server.set_appearance(Appearance {
        corner_radius: 8,
        focus_width: 3,
        focus_color: [196. / 255., 155. / 255., 1., 1.],
    });
    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let first = Native::new(&client);
    let second = Native::new(&client);
    let blue = solid(&client, (120, 80), 0xff0000ff);
    let red = solid(&client, (40, 32), 0xffff0000);
    let green = solid(&client, (40, 32), 0xff00ff00);
    for (window, image, position) in [
        (&below, &blue, (0, 0)),
        (&first, &red, (12, 12)),
        (&second, &green, (62, 12)),
    ] {
        window.map(&mut client, &mut server, image);
        server.place_window(&window.id(&server, &client), position.into());
    }
    let first_id = first.id(&server, &client);
    let second_id = second.id(&server, &client);
    let tile = |server: &mut WaylandServer, id: &WindowId, position| {
        server
            .arrange_windows(|view| {
                vec![WindowPlacement::Tiled {
                    target: view.window(id).unwrap().mapping().unwrap(),
                    geometry: Rectangle::new(position, (40, 32).into()),
                }]
            })
            .unwrap();
    };
    tile(&mut server, &first_id, (12, 12).into());
    tile(&mut server, &second_id, (62, 12).into());
    client.sync(&mut server);
    let ack = |window: &Native| {
        let serial = *window.events.lock().unwrap().serials.last().unwrap();
        window.xdg.ack_configure(serial);
        window.surface.commit();
    };
    ack(&first);
    ack(&second);
    client.sync(&mut server);
    server.set_keyboard_focus(Some(&first_id));
    let mut canvas = Canvas::new((120, 80), (0, 0), 1.);
    let (pixels, _) = canvas.draw(&server);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 120 + x];
    assert_eq!(
        at(&pixels, 62, 12),
        0xff0000ff,
        "an opaque client covered its transparent rounded corner"
    );
    assert_eq!(at(&pixels, 32, 28), 0xffff0000);
    assert_eq!(at(&pixels, 32, 10), 0xffc49bff);
    assert_eq!(at(&pixels, 82, 10), 0xff0000ff);
    assert_eq!(
        server.window_under((12.5, 12.5).into()).unwrap().window,
        below.id(&server, &client)
    );
    assert_eq!(
        server.window_under((20., 20.).into()).unwrap().window,
        first_id
    );
    assert!(
        !canvas.draw(&server).1,
        "an idle appearance scheduled damage"
    );
    server.set_keyboard_focus(Some(&second_id));
    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(
        at(&pixels, 32, 10),
        0xff0000ff,
        "the old focus ring was not erased"
    );
    assert_eq!(at(&pixels, 82, 10), 0xffc49bff);
    tile(&mut server, &second_id, (70, 40).into());
    let (pixels, _) = canvas.draw(&server);
    assert_eq!(
        at(&pixels, 82, 10),
        0xff0000ff,
        "moving a window left an old ring behind"
    );
    assert_eq!(at(&pixels, 90, 38), 0xffc49bff);
    server
        .arrange_windows(|view| {
            vec![WindowPlacement::FloatingOverride {
                target: view.window(&second_id).unwrap().mapping().unwrap(),
                geometry: Some(Rectangle::new((70, 40).into(), (40, 32).into())),
            }]
        })
        .unwrap();
    let (pixels, _) = canvas.draw(&server);
    assert_eq!(
        at(&pixels, 90, 38),
        0xffc49bff,
        "a floating override lost its focus ring outside the floating desktop"
    );
    server.set_client_window_decorations(true);
    let (pixels, _) = canvas.draw(&server);
    assert_eq!(
        at(&pixels, 90, 38),
        0xff0000ff,
        "the floating desktop retained a focus ring"
    );
    assert_eq!(at(&pixels, 90, 50), 0xff00ff00);
    server.set_client_window_decorations(false);
    assert_eq!(at(&canvas.draw(&server).0, 90, 38), 0xffc49bff);
    server.set_appearance(Appearance::default());
    let (pixels, _) = canvas.draw(&server);
    assert_eq!(
        at(&pixels, 12, 12),
        0xffff0000,
        "disabling rounding did not repaint the old hole"
    );
    assert_eq!(at(&pixels, 90, 38), 0xff0000ff);
    assert_eq!(
        server.window_under((12.5, 12.5).into()).unwrap().window,
        first_id
    );
    assert!(!canvas.draw(&server).1);
}
