use std::time::Instant;

use smithay::backend::input::{ButtonState, InputTime};

use super::{
    scene::{Canvas, solid},
    *,
};

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (300, 120).into(),
            scale: 1.5,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server
}

#[test]
fn placement_motion_keeps_pixels_rounding_focus_ring_and_input_on_the_same_snapshot() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let a = Native::new(&client);
    let b = Native::new(&client);
    let red = solid(&client, (20, 20), 0xffff0000);
    let blue = solid(&client, (20, 20), 0xff0000ff);
    a.map(&mut client, &mut server, &red);
    b.map(&mut client, &mut server, &blue);
    let aid = a.id(&server, &client);
    let bid = b.id(&server, &client);
    server.place_window(&aid, (10, 10).into());
    server.place_window(&bid, (40, 10).into());
    server.set_keyboard_focus(Some(&aid));
    server.set_appearance(Appearance {
        corner_radius: 4,
        focus_width: 2,
        focus_color: [0., 1., 0., 1.],
    });
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    let mut canvas = Canvas::new((300, 120), (0, 0), 1.5);
    let before = canvas.draw(&server).0;
    server.enable_motion();
    let placements = [&aid, &bid]
        .into_iter()
        .map(|id| WindowPlacement::Floating {
            target: server.window(id).unwrap().mapping().unwrap(),
            location: (server.window(id).unwrap().location().unwrap().x + 100, 10).into(),
            size: None,
        })
        .collect();
    server.arrange_windows(|_| placements).unwrap();
    assert_eq!(
        server.window(&aid).unwrap().location(),
        Some((110, 10).into())
    );
    assert_eq!(
        canvas.draw(&server).0,
        before,
        "an accepted target teleported the scene before its first sample"
    );
    client.sync(&mut server);
    let configurations = a.events.lock().unwrap().serials.len();
    let start = Instant::now();
    assert!(server.advance_motion(start + Duration::from_millis(60)));
    let a_origin = server.window(&aid).unwrap().surface_origin();
    let b_origin = server.window(&bid).unwrap().surface_origin();
    assert!(a_origin.x > 10. && a_origin.x < 100.);
    assert!((b_origin.x - a_origin.x - 30.).abs() < 0.001);
    let center = a_origin + smithay::utils::Point::from((10., 10.));
    let hit = server.window_under(center).unwrap();
    assert_eq!(hit.window, aid);
    assert!((hit.position.x - 10.).abs() < 0.001 && (hit.position.y - 10.).abs() < 0.001);
    assert!(
        server
            .window_under((a_origin.x + 0.1, 10.1).into())
            .is_none(),
        "rounded input clipping stayed at the destination"
    );
    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let pixel = ((center.y * 1.5) as usize) * 300 + (center.x * 1.5) as usize;
    assert_eq!(pixels[pixel], 0xffff0000);
    let ring = (20. * 1.5) as usize * 300 + ((a_origin.x - 1.) * 1.5).round() as usize;
    assert_eq!(
        pixels[ring], 0xff00ff00,
        "focus ring did not follow the window"
    );
    server.pointer_motion(center, InputTime::now());
    client.sync(&mut server);
    assert!(pointer::take(&events).iter().any(|event| matches!(event, pointer::Event::Enter(_, x, y, _) if (*x - 10.).abs() < 0.01 && (*y - 10.).abs() < 0.01)));
    assert!(!server.advance_motion(start + Duration::from_secs(1)));
    assert_eq!(
        server.window(&aid).unwrap().surface_origin(),
        (110., 10.).into()
    );
    canvas.draw(&server);
    assert!(
        !canvas.draw(&server).1,
        "settled motion damaged an idle frame"
    );
    client.sync(&mut server);
    assert_eq!(
        a.events.lock().unwrap().serials.len(),
        configurations,
        "visual motion sent protocol configures"
    );
}

#[test]
fn grabbing_a_moving_window_starts_at_its_visual_position_and_lifecycle_retires_motion() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = solid(&client, (20, 20), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    server.enable_motion();
    server.place_window(&id, (110, 10).into());
    server.advance_motion(Instant::now() + Duration::from_millis(60));
    let visual = server.window(&id).unwrap().surface_origin();
    let start = visual + smithay::utils::Point::from((5., 5.));
    server.pointer_motion(start, InputTime::now());
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    let origin = server.window(&id).unwrap().surface_origin();
    assert!((origin.x - visual.x).abs() <= 0.5);
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
    server.pointer_motion(
        start + smithay::utils::Point::from((4., 3.)),
        InputTime::now(),
    );
    assert_eq!(
        server.window(&id).unwrap().surface_origin(),
        origin + smithay::utils::Point::from((4., 3.))
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    server.place_window(&id, (10, 10).into());
    server.set_input_active(false);
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
    assert_eq!(
        server.window(&id).unwrap().surface_origin(),
        (10., 10.).into()
    );
    server.set_input_active(true);
    server.place_window(&id, (90, 10).into());
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
    native.map(&mut client, &mut server, &image);
    server.place_window(&id, (20, 20).into());
    assert_eq!(
        server.window(&id).unwrap().surface_origin(),
        (20., 20.).into()
    );
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
}
