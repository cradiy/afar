use super::{
    scene::{Canvas, solid},
    *,
};
use smithay::backend::input::InputTime;

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (300, 180).into(),
            scale: 1.5,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server
}

#[test]
fn floating_desktop_opening_blends_client_and_subsurface_pixels_without_a_focus_ring() {
    let mut server = server();
    server.set_client_window_decorations(true);
    server.state.set_touch_available(true);
    let mut client = TestClient::connect(&mut server);
    let (_pointer, pointer_log) = pointer::bind(&mut client, &mut server);
    let (_touch, touch_log) = touch::bind(&mut client, &mut server);
    server.enable_motion();
    server.set_appearance(Appearance {
        corner_radius: 4,
        focus_width: 2,
        focus_color: [0., 0., 1., 1.],
        ..Appearance::default()
    });
    let native = Native::new(&client);
    let red = solid(&client, (40, 40), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    let child = client.create_surface();
    let sub = client.subsurface(&child, &native.surface);
    sub.set_position(10, 10);
    let green = solid(&client, (8, 8), 0xff00ff00);
    green.attach(&child);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    server.place_window(&id, (30, 20).into());
    server.set_keyboard_focus(Some(&id));
    let mut canvas = Canvas::new((300, 180), (0, 0), 1.5);
    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert_eq!(canvas.draw(&server).0[60 * 300 + 90], 0xff000000);
    assert!(server.advance_motion(start + Duration::from_millis(60)));
    let window = server.window(&id).unwrap();
    let origin = window.displayed_location().unwrap();
    let scale = window.displayed_size().unwrap().w / 40.;
    assert!(scale > 0.96 && scale < 1.);
    let body = origin + smithay::utils::Point::from((30. * scale, 20. * scale));
    let marker = origin + smithay::utils::Point::from((14. * scale, 14. * scale));
    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let pixel = |point: smithay::utils::Point<f64, smithay::utils::Logical>| {
        pixels[(point.y * 1.5) as usize * 300 + (point.x * 1.5) as usize]
    };
    let r = (pixel(body) >> 16) & 255;
    assert!(
        r > 0 && r < 255,
        "opening failed to blend the client into the background"
    );
    assert_eq!(pixel(marker) & 0xff0000, 0);
    assert!((pixel(marker) & 0x00ff00) > 0);
    let hit = server.window_under(marker).unwrap();
    assert_eq!(hit.surface, client.server_surface(&server, &child).id());
    assert!((hit.position.x - 4.).abs() < 0.001);
    server.pointer_motion(body, InputTime::now());
    touch::down(&mut server, 0, body.x, body.y);
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(pointer::take(&pointer_log).iter().any(|event| matches!(event, pointer::Event::Enter(_, x, y, _) if (*x-30.).abs()<0.01 && (*y-20.).abs()<0.01)));
    assert!(touch::take(&touch_log).iter().any(|event| matches!(event, touch::Event::Down(_, 0, x, y, _) if (*x-30.).abs()<0.01 && (*y-20.).abs()<0.01)));
    let ring = (origin.x - 1., origin.y + 20.);
    assert_eq!(pixel(ring.into()), 0xff000000);
    touch::up(&mut server, 0);
    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    assert_eq!(
        server.window(&id).unwrap().displayed_location(),
        Some((30., 20.).into())
    );
    assert_eq!(canvas.draw(&server).0[60 * 300 + 90], 0xffff0000);
    assert!(!canvas.draw(&server).1);
}

#[test]
fn closed_picture_outlives_role_destruction_but_never_keeps_focus_input_or_buffer_after_completion()
{
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let back = Native::new(&client);
    let blue = solid(&client, (40, 40), 0xff0000ff);
    back.map(&mut client, &mut server, &blue);
    let back_id = back.id(&server, &client);
    server.place_window(&back_id, (10, 10).into());
    let native = Native::new(&client);
    let red = solid(&client, (40, 40), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    server.set_keyboard_focus(Some(&id));
    server.enable_motion();
    let mut canvas = Canvas::new((300, 180), (0, 0), 1.5);
    let before = canvas.draw(&server).0;
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_mapped());
    assert_ne!(server.keyboard_focus(), Some(&id));
    assert_eq!(
        server.window_under((20., 20.).into()).unwrap().window,
        back_id
    );
    assert_eq!(server.state.closing.len(), 1);
    native.top.destroy();
    native.xdg.destroy();
    native.surface.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).is_none());
    assert_eq!(
        canvas.draw(&server).0,
        before,
        "destroying the role erased its closing picture"
    );
    assert_eq!(
        red.releases(),
        0,
        "released a buffer still used by the closing picture"
    );
    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert!(server.advance_motion(start + Duration::from_millis(80)));
    let pixels = canvas.draw(&server).0;
    assert_eq!(
        pixels[15 * 300 + 15], 0xff0000ff,
        "closing shrink must expose the background at the outer corner before fade completes"
    );
    let color = pixels[30 * 300 + 30];
    assert!(
        (color & 0xff0000) > 0 && (color & 255) > 0,
        "closing picture did not reveal the live window below it"
    );
    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    client.sync(&mut server);
    assert_eq!(red.releases(), 1);
    assert!(server.state.closing.is_empty());
    assert_eq!(canvas.draw(&server).0[30 * 300 + 30], 0xff0000ff);
    assert!(!canvas.draw(&server).1);
}

#[test]
fn disconnect_churn_is_bounded_and_disable_or_output_change_releases_all_pictures() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let mut canvas = Canvas::new((300, 180), (0, 0), 1.5);
    let image = solid(&client, (2, 2), 0xffff0000);
    for _ in 0..20 {
        let native = Native::new(&client);
        native.map(&mut client, &mut server, &image);
        let id = native.id(&server, &client);
        server.place_window(&id, (10, 10).into());
    }
    server.enable_motion();
    canvas.draw(&server);
    client.disconnect(&mut server);
    assert_eq!(server.mapped_windows().count(), 0);
    assert_eq!(server.state.closing.len(), 16);
    assert_eq!(canvas.draw(&server).0[16 * 300 + 16], 0xffff0000);
    server.set_animations(Animations::new(false, 1.).unwrap());
    assert!(server.state.closing.is_empty());
    assert!(!server.advance_motion(Instant::now()));
    assert_eq!(canvas.draw(&server).0[16 * 300 + 16], 0xff000000);
    server.set_animations(Animations::default());
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = solid(&client, (20, 20), 0xff00ff00);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    let start = Instant::now();
    server.advance_motion(start);
    server.advance_motion(start + Duration::from_secs(2));
    canvas.draw(&server);
    client.disconnect(&mut server);
    assert_eq!(server.state.closing.len(), 1);
    server.remove_output(&server.output_identity().unwrap());
    assert!(server.state.closing.is_empty());
    assert!(!server.advance_motion(Instant::now()));
}

#[test]
fn grabbing_a_window_during_reveal_finishes_the_effect_without_a_second_origin_offset() {
    let mut server = server();
    server.enable_motion();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = solid(&client, (100, 40), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (20, 20).into());
    let start = Instant::now();
    server.advance_motion(start);
    server.advance_motion(start + Duration::from_millis(60));
    let before = server.window(&id).unwrap().displayed_location().unwrap();
    let pointer = before + smithay::utils::Point::from((20., 10.));
    server.pointer_motion(pointer, InputTime::now());
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    let grabbed = server.window(&id).unwrap().displayed_location().unwrap();
    assert!((grabbed.x - before.x).abs() <= 0.5 && (grabbed.y - before.y).abs() <= 0.5);
    let delta = smithay::utils::Point::from((5., 4.));
    server.pointer_motion(pointer + delta, InputTime::now());
    assert_eq!(
        server.window(&id).unwrap().displayed_location(),
        Some(grabbed + delta)
    );
    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Released,
        InputTime::now(),
    );
}

#[test]
fn replacing_a_rendered_windows_buffer_releases_the_old_buffer_before_next_draw() {
    let mut server = server();
    server.enable_motion();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = solid(&client, (40, 40), 0xffff0000);
    let blue = solid(&client, (40, 40), 0xff0000ff);
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    let start = Instant::now();
    server.advance_motion(start);
    server.advance_motion(start + Duration::from_secs(2));

    let mut canvas = Canvas::new((300, 180), (0, 0), 1.5);
    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(pixels[30 * 300 + 30], 0xffff0000);
    assert_eq!(red.releases(), 0);

    // Committing a new buffer must drop Visual's cached snapshot immediately so
    // the previous buffer releases before the compositor draws again.
    blue.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        red.releases(),
        1,
        "Visual.frame retained the old buffer across a replacement commit"
    );

    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(pixels[30 * 300 + 30], 0xff0000ff);
    assert!(!canvas.draw(&server).1);

    // Unmapping after a redraw still snapshots the window for close animation.
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.state.closing.len(), 1);
}

#[test]
fn focus_ring_and_drop_shadow_crossfade_smoothly_when_motion_is_enabled() {
    use crate::wayland::ShadowStyle;

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (200, 120).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
            location: (0, 0).into(),
        },
    );
    server.enable_motion();
    server.set_appearance(Appearance {
        corner_radius: 0,
        focus_width: 2,
        focus_color: [0., 1., 0., 1.],
        ..Appearance::default()
    });
    server.set_shadow(ShadowStyle {
        enabled: true,
        radius: 12,
        unfocused_radius: 4,
        spread: 0,
        offset_x: 0,
        offset_y: 4,
        color: [0., 0., 0., 0.8],
        unfocused_color: [0., 0., 0., 0.2],
        floating_only: true,
    });
    let mut client = TestClient::connect(&mut server);
    let backdrop = Native::new(&client);
    let a = Native::new(&client);
    let b = Native::new(&client);
    let white = solid(&client, (200, 120), 0xffffffff);
    let red = solid(&client, (40, 24), 0xffff0000);
    let blue = solid(&client, (40, 24), 0xff0000ff);
    backdrop.map(&mut client, &mut server, &white);
    a.map(&mut client, &mut server, &red);
    b.map(&mut client, &mut server, &blue);
    let backdrop_id = backdrop.id(&server, &client);
    let aid = a.id(&server, &client);
    let bid = b.id(&server, &client);
    server.place_window(&backdrop_id, (0, 0).into());
    server.place_window(&aid, (20, 20).into());
    server.place_window(&bid, (120, 20).into());
    server.raise_window(&aid);
    server.raise_window(&bid);
    server.set_keyboard_focus(Some(&aid));

    let settle = Instant::now();
    server.advance_motion(settle);
    assert!(!server.advance_motion(settle + Duration::from_secs(2)));

    let mut canvas = Canvas::new((200, 120), (0, 0), 1.);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 200 + x];
    let (focused_a_pixels, _) = canvas.draw(&server);
    let a_ring_full = at(&focused_a_pixels, 19, 32);
    assert_eq!(a_ring_full, 0xff00ff00);
    let b_shadow_unfocused = at(&focused_a_pixels, 140, 46);
    assert!(b_shadow_unfocused < 0xffffffff);

    // Switching focus from A to B crossfades both focus rings and B's drop shadow.
    server.set_keyboard_focus(Some(&bid));
    let t0 = Instant::now();
    assert!(server.advance_motion(t0));
    assert!(server.advance_motion(t0 + Duration::from_millis(25)));
    let (mid_pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let a_ring_mid = at(&mid_pixels, 19, 32);
    let b_ring_mid = at(&mid_pixels, 119, 32);
    let b_shadow_mid = at(&mid_pixels, 140, 46);
    assert!(
        ((a_ring_mid >> 16) & 0xff) > 0 && ((a_ring_mid >> 16) & 0xff) < 255,
        "outgoing focus ring must fade smoothly rather than disappearing immediately"
    );
    assert!(
        ((b_ring_mid >> 16) & 0xff) > 0 && ((b_ring_mid >> 16) & 0xff) < 255,
        "incoming focus ring must fade in smoothly rather than snapping on"
    );
    assert!(
        (b_shadow_mid & 0xff) < (b_shadow_unfocused & 0xff),
        "gaining focus must darken drop shadow smoothly"
    );

    assert!(!server.advance_motion(t0 + Duration::from_secs(2)));
    let (settled_pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let a_ring_settled = at(&settled_pixels, 19, 32);
    assert_eq!(
        (a_ring_settled >> 16) & 0xff,
        (a_ring_settled >> 8) & 0xff,
        "settled unfocused window must have zero green focus ring left (only neutral shadow)"
    );
    assert_eq!(at(&settled_pixels, 119, 32), 0xff00ff00);
    assert!(
        (at(&settled_pixels, 140, 46) & 0xff) < (b_shadow_mid & 0xff),
        "settled focused shadow must finish darkening beyond mid-transition"
    );
    assert!(!canvas.draw(&server).1, "settled focus transition must stop scheduling damage");
}
