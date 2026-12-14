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
            transform: smithay::utils::Transform::Normal,
            size: (300, 120).into(),
            scale: 1.5,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server
}

#[test]
fn resize_motion_keeps_pixels_and_pointer_touch_coordinates_continuous_across_new_buffers() {
    let mut server = server();
    server.state.set_touch_available(true);
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = client.buffer(41, 40, wl_shm::Format::Xrgb8888);
    let pixels: Vec<_> = (0..1640)
        .map(|pixel| {
            if pixel % 41 < 20 {
                0xffff0000
            } else {
                0xff0000ff
            }
        })
        .collect();
    write_pixels(&image.file, 0, &pixels);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    let child = client.create_surface();
    let sub = client.subsurface(&child, &native.surface);
    sub.set_position(10, 25);
    let child_image = solid(&client, (2, 4), 0xffffff00);
    child_image.attach(&child);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    server.place_window(&id, (10, 10).into());
    server.set_keyboard_focus(Some(&id));
    let (_pointer, pointer_log) = pointer::bind(&mut client, &mut server);
    let (_touch, touch_log) = touch::bind(&mut client, &mut server);
    let mut canvas = Canvas::new((300, 120), (0, 0), 1.5);
    canvas.draw(&server);
    server.enable_motion();
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (10, 10).into(),
                size: Some((82, 40).into()),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    let start = Instant::now();
    assert!(server.advance_motion(start + Duration::from_millis(70)));
    let width = server.window(&id).unwrap().displayed_size().unwrap().w;
    assert!(width > 41. && width < 82.);
    assert_eq!(server.window(&id).unwrap().content_scale(), 1.0.into());
    let (before, _) = canvas.draw(&server);
    // Old 41x40 buffer renders at 1:1 without stretching across the animated box.
    for (local_x, color) in [(10., 0xffff0000), (30., 0xff0000ff)] {
        let x = ((10. + local_x) * 1.5) as usize;
        assert_eq!(before[30 * 300 + x], color);
        let hit = server.window_under((10. + local_x, 20.).into()).unwrap();
        assert!((hit.position.x - local_x).abs() < 0.001);
    }
    // Exposed area past the old 41px buffer is not stretched old pixels.
    let exposed_x = ((10. + 41. + (width - 41.) * 0.5) * 1.5) as usize;
    assert_eq!(before[30 * 300 + exposed_x], 0xff000000);
    assert!(server
        .window_under((10. + 41. + (width - 41.) * 0.5, 20.).into())
        .is_none());
    let sample = (10. + 30., 20.);
    server.pointer_motion(sample.into(), InputTime::now());
    touch::down(&mut server, 0, sample.0, sample.1);
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(pointer::take(&pointer_log).iter().any(|event| matches!(event, pointer::Event::Enter(_, x, y, _) if (*x-30.).abs()<0.01 && (*y-10.).abs()<0.01)));
    assert!(touch::take(&touch_log).iter().any(|event| matches!(event, touch::Event::Down(_, 0, x, y, _) if (*x-30.).abs()<0.01 && (*y-10.).abs()<0.01)));
    let resized = client.buffer(82, 40, wl_shm::Format::Xrgb8888);
    let pixels: Vec<_> = (0..3280)
        .map(|pixel| {
            if pixel % 82 < 40 {
                0xffff0000
            } else {
                0xff0000ff
            }
        })
        .collect();
    write_pixels(&resized.file, 0, &pixels);
    let serial = *native.events.lock().unwrap().serials.last().unwrap();
    native.xdg.ack_configure(serial);
    sub.set_position(20, 25);
    let child_resized = solid(&client, (4, 4), 0xffffff00);
    child_resized.attach(&child);
    child.commit();
    resized.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().displayed_size().unwrap().w,
        width
    );
    let (after, _) = canvas.draw(&server);
    // New 82x40 buffer renders at 1:1 clipped to `width` even with corner_radius == 0.
    let inside_red = ((10. + 30.) * 1.5) as usize;
    assert_eq!(after[30 * 300 + inside_red], 0xffff0000);
    let inside_blue = ((10. + 45.) * 1.5) as usize;
    if 45. < width - 1. {
        assert_eq!(after[30 * 300 + inside_blue], 0xff0000ff);
    }
    let clipped_x = ((10. + width + 4.) * 1.5) as usize;
    assert_eq!(
        after[30 * 300 + clipped_x], 0xff000000,
        "oversized buffer spilled past the animated clip rect"
    );
    assert!(
        server.window_under((10. + width + 4., 20.).into()).is_none(),
        "input hit clipped pixels past the animated rect"
    );
    server.pointer_motion((10. + 35., 20.).into(), InputTime::now());
    server.state.touch_motion(
        Some(0).into(),
        (10. + 25., 20.).into(),
        InputTime::now(),
    );
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(pointer::take(&pointer_log).iter().any(|event| matches!(event, pointer::Event::Motion(x, y) if (*x-35.).abs()<0.01 && (*y-10.).abs()<0.01)));
    assert!(touch::take(&touch_log).iter().any(|event| matches!(event, touch::Event::Motion(0, x, y) if (*x-25.).abs()<0.01 && (*y-10.).abs()<0.01)));
    let marker = server.window_under((10. + 21., 36.).into()).unwrap();
    assert_eq!(marker.surface, client.server_surface(&server, &child).id());
    assert!((marker.position.x - 1.).abs() < 0.001 && (marker.position.y - 1.).abs() < 0.001);
    touch::up(&mut server, 0);
    assert!(!server.advance_motion(start + Duration::from_secs(1)));
    let (settled, _) = canvas.draw(&server);
    let far_right = ((10. + 75.) * 1.5) as usize;
    assert_eq!(settled[30 * 300 + far_right], 0xff0000ff);
    assert!(!canvas.draw(&server).1);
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
    let slots = |server: &WaylandServer, offset| {
        [&aid, &bid]
            .into_iter()
            .zip([10, 40])
            .map(|(id, x)| WindowPlacement::Tiled {
                target: server.window(id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((x + offset, 10).into(), (20, 20).into()),
            })
            .collect()
    };
    let placements = slots(&server, 0);
    server.arrange_windows(|_| placements).unwrap();
    client.sync(&mut server);
    for window in [&a, &b] {
        let serial = *window.events.lock().unwrap().serials.last().unwrap();
        window.xdg.ack_configure(serial);
        window.surface.commit();
    }
    client.sync(&mut server);
    server.set_keyboard_focus(Some(&aid));
    server.set_appearance(Appearance {
        corner_radius: 4,
        focus_width: 2,
        focus_color: [0., 1., 0., 1.],
        ..Appearance::default()
    });
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    let mut canvas = Canvas::new((300, 120), (0, 0), 1.5);
    let before = canvas.draw(&server).0;
    server.enable_motion();
    let placements = slots(&server, 100);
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
    let remap = Instant::now();
    assert!(server.advance_motion(remap));
    assert!(!server.advance_motion(remap + Duration::from_secs(1)));
    assert_eq!(
        server.window(&id).unwrap().surface_origin(),
        (20., 20.).into()
    );
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
}

#[test]
fn disabling_motion_finishes_pending_resize_without_losing_input_transform_or_replaying_on_enable()
{
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = solid(&client, (40, 40), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    server.set_animations(Animations::new(true, 0.25).unwrap());
    server.enable_motion();
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (60, 10).into(),
                size: Some((80, 40).into()),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    assert!(server.advance_motion(Instant::now() + Duration::from_millis(60)));
    let window = server.window(&id).unwrap();
    let shown = window.displayed_size().unwrap().w;
    assert!(
        shown > 40. && shown < 60.,
        "startup ignored slow animation settings"
    );
    let position = window.displayed_location();
    server.set_animations(Animations::new(true, 2.).unwrap());
    assert_eq!(
        server.window(&id).unwrap().displayed_size().unwrap().w,
        shown
    );
    assert_eq!(server.window(&id).unwrap().displayed_location(), position);
    server.set_animations(Animations::new(false, 2.).unwrap());
    assert_eq!(server.window(&id).unwrap().displayed_size().unwrap().w, 80.);
    assert_eq!(
        server.window(&id).unwrap().displayed_location(),
        Some((60., 10.).into())
    );
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(10)));
    // Old 40x40 buffer remains unstretched at [60..100) while waiting for 80x40 commit.
    let hit = server.window_under((90., 30.).into()).unwrap();
    assert!((hit.position.x - 30.).abs() < 0.001);
    assert!(server.window_under((120., 30.).into()).is_none());
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (60, 10).into(),
                size: Some((80, 40).into()),
            }]
        })
        .unwrap();
    assert_eq!(
        server.window(&id).unwrap().displayed_size().unwrap().w,
        80.,
        "an unchanged layout discarded the pending extent"
    );
    server.place_window(&id, (70, 10).into());
    assert_eq!(server.window(&id).unwrap().displayed_size().unwrap().w, 80.);
    let hit = server.window_under((100., 30.).into()).unwrap();
    assert!((hit.position.x - 30.).abs() < 0.001);
    let mut canvas = Canvas::new((300, 120), (0, 0), 1.5);
    canvas.draw(&server);
    let serial = *native.events.lock().unwrap().serials.last().unwrap();
    native.xdg.ack_configure(serial);
    let resized = solid(&client, (80, 40), 0xffff0000);
    resized.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    let hit = server.window_under((130., 30.).into()).unwrap();
    assert!((hit.position.x - 60.).abs() < 0.001);
    canvas.draw(&server);
    server.set_animations(Animations::default());
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
    assert_eq!(server.window(&id).unwrap().displayed_size().unwrap().w, 80.);
    assert!(
        !canvas.draw(&server).1,
        "completed transition kept damaging idle frames"
    );
    server.place_window(&id, (20, 10).into());
    assert!(server.advance_motion(Instant::now() + Duration::from_millis(20)));
}

#[test]
fn animate_window_swap_raises_scales_and_arcs_on_screen_then_settles_and_respects_disabled_animations()
{
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let left = Native::new(&client);
    let right = Native::new(&client);
    let left_buf = solid(&client, (40, 40), 0xffff0000);
    let right_buf = solid(&client, (40, 40), 0xff0000ff);
    left.map(&mut client, &mut server, &left_buf);
    right.map(&mut client, &mut server, &right_buf);
    let left_id = left.id(&server, &client);
    let right_id = right.id(&server, &client);
    assert!(server.place_window(&left_id, (40, 40).into()));
    assert!(server.place_window(&right_id, (140, 40).into()));
    server.enable_motion();

    // Horizontal on-screen swap: moved window raises above displaced, swells, and arcs upward.
    assert!(server.place_window(&left_id, (140, 40).into()));
    assert!(server.place_window(&right_id, (40, 40).into()));
    server.animate_window_swap(
        std::slice::from_ref(&left_id),
        std::slice::from_ref(&right_id),
        (1, 0).into(),
    );

    let start = Instant::now();
    assert!(server.advance_motion(start + Duration::from_millis(55)));
    let moved_size = server.window(&left_id).unwrap().displayed_size().unwrap();
    let displaced_size = server.window(&right_id).unwrap().displayed_size().unwrap();
    let moved_loc = server.window(&left_id).unwrap().displayed_location().unwrap();
    let displaced_loc = server
        .window(&right_id)
        .unwrap()
        .displayed_location()
        .unwrap();
    assert!(
        moved_size.w > 40.5,
        "moved window should swell slightly above target size, got {}",
        moved_size.w
    );
    assert!(
        displaced_size.w < 39.0,
        "displaced window should step back in scale, got {}",
        displaced_size.w
    );
    let moved_center_y = moved_loc.y + moved_size.h * 0.5;
    let displaced_center_y = displaced_loc.y + displaced_size.h * 0.5;
    assert!(
        moved_center_y < 60.0 - 5.0,
        "moved window should arc upward from row center 60.0, got {moved_center_y}"
    );
    assert!(
        displaced_center_y > 60.0 + 5.0,
        "displaced window should arc downward from row center 60.0, got {displaced_center_y}"
    );
    // Moved window sits above displaced when rectangles cross near the midpoint (~93ms).
    assert!(server.advance_motion(start + Duration::from_millis(93)));
    let cross_loc = server.window(&left_id).unwrap().displayed_location().unwrap();
    let cross_size = server.window(&left_id).unwrap().displayed_size().unwrap();
    let overlap_point = smithay::utils::Point::from((
        cross_loc.x + cross_size.w * 0.5,
        60.0,
    ));
    assert_eq!(server.window_under(overlap_point).unwrap().window, left_id);

    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    assert_eq!(
        server.window(&left_id).unwrap().displayed_size().unwrap(),
        (40., 40.).into()
    );
    assert_eq!(
        server.window(&left_id).unwrap().displayed_location().unwrap(),
        (140., 40.).into()
    );
    assert_eq!(
        server
            .window(&right_id)
            .unwrap()
            .displayed_location()
            .unwrap(),
        (40., 40.).into()
    );

    // Disabled animations leave swaps as immediate snaps with no motion left pending.
    server.set_animations(Animations::new(false, 1.).unwrap());
    assert!(server.place_window(&left_id, (40, 40).into()));
    assert!(server.place_window(&right_id, (140, 40).into()));
    server.animate_window_swap(
        std::slice::from_ref(&left_id),
        std::slice::from_ref(&right_id),
        (-1, 0).into(),
    );
    assert_eq!(
        server.window(&left_id).unwrap().displayed_size().unwrap(),
        (40., 40.).into()
    );
    assert_eq!(
        server.window(&left_id).unwrap().displayed_location().unwrap(),
        (40., 40.).into()
    );
    assert!(!server.advance_motion(Instant::now() + Duration::from_millis(55)));
}
