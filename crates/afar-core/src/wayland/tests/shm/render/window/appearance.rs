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
        ..Appearance::default()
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

#[test]
fn drop_shadow_renders_behind_floating_windows_clears_on_move_and_skips_tiled_windows() {
    use crate::wayland::{ShadowStyle, WindowModeAction, WindowOperation};

    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (160, 120), 1., (0, 0));
    server.set_appearance(Appearance {
        corner_radius: 6,
        focus_width: 0,
        focus_color: [0.; 4],
        ..Appearance::default()
    });
    server.set_shadow(ShadowStyle {
        enabled: true,
        radius: 12,
        unfocused_radius: 6,
        spread: 0,
        offset_x: 0,
        offset_y: 4,
        color: [0., 0., 0., 0.6],
        unfocused_color: [0., 0., 0., 0.25],
        floating_only: true,
    });
    let mut client = TestClient::connect(&mut server);
    let backdrop = Native::new(&client);
    let floating = Native::new(&client);
    let tiled = Native::new(&client);
    let white = solid(&client, (160, 120), 0xffffffff);
    let red = solid(&client, (40, 24), 0xffff0000);
    let green = solid(&client, (30, 20), 0xff00ff00);
    backdrop.map(&mut client, &mut server, &white);
    floating.map(&mut client, &mut server, &red);
    tiled.map(&mut client, &mut server, &green);
    let backdrop_id = backdrop.id(&server, &client);
    let floating_id = floating.id(&server, &client);
    let tiled_id = tiled.id(&server, &client);
    server.place_window(&backdrop_id, (0, 0).into());
    server.place_window(&floating_id, (20, 20).into());
    server.place_window(&tiled_id, (100, 20).into());
    server
        .arrange_windows(|view| {
            vec![WindowPlacement::Tiled {
                target: view.window(&tiled_id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((100, 20).into(), (30, 20).into()),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    let serial = *tiled.events.lock().unwrap().serials.last().unwrap();
    tiled.xdg.ack_configure(serial);
    tiled.surface.commit();
    client.sync(&mut server);

    // Put floating window on top of backdrop and give it focus.
    server.raise_window(&floating_id);
    server.set_keyboard_focus(Some(&floating_id));

    let mut canvas = Canvas::new((160, 120), (0, 0), 1.);
    let (pixels, _) = canvas.draw(&server);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 160 + x];

    // Below the focused floating window (y = 20..44, offset_y = 4 -> caster y = 24..48, blur 12):
    // pixels just below bottom edge should be darkened from white, decaying smoothly downward.
    let near_shadow = at(&pixels, 40, 46);
    let mid_shadow = at(&pixels, 40, 52);
    let far_clear = at(&pixels, 40, 70);
    assert_ne!(near_shadow, 0xffffffff, "expected focused drop shadow below window");
    assert!((near_shadow & 0xff) < (mid_shadow & 0xff), "shadow should fade with distance");
    assert_eq!(far_clear, 0xffffffff, "backdrop far from shadow should remain white");

    // Tiled window is skipped when floating_only = true.
    assert_eq!(
        at(&pixels, 115, 42),
        0xffffffff,
        "tiled window should not draw shadow when floating_only is true"
    );

    // Idle frame produces zero damage.
    assert!(!canvas.draw(&server).1, "idle shadow frame scheduled damage");

    // Switching focus to backdrop renders a lighter unfocused shadow on floating window.
    server.set_keyboard_focus(Some(&backdrop_id));
    let (unfocused_pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let unfocused_near = at(&unfocused_pixels, 40, 46);
    assert!(
        (unfocused_near & 0xff) > (near_shadow & 0xff),
        "unfocused shadow should be lighter than focused shadow"
    );

    // Moving floating window clears the old shadow region cleanly.
    server.place_window(&floating_id, (20, 60).into());
    let (moved_pixels, _) = canvas.draw(&server);
    assert_eq!(
        at(&moved_pixels, 40, 46),
        0xffffffff,
        "old shadow was left behind after window move"
    );

    // CSD windows that already declare outer shadow margins via window_geometry skip compositor shadows.
    let csd = Native::new(&client);
    let yellow = solid(&client, (40, 32), 0xffffff00);
    csd.xdg.set_window_geometry(8, 8, 24, 16);
    csd.map(&mut client, &mut server, &yellow);
    let csd_id = csd.id(&server, &client);
    server.place_window(&csd_id, (90, 60).into());
    server.raise_window(&csd_id);
    server.set_keyboard_focus(Some(&csd_id));
    let (csd_pixels, _) = canvas.draw(&server);
    assert_eq!(
        at(&csd_pixels, 102, 78),
        0xffffffff,
        "CSD window with outer shadow margin should not get a compositor shadow"
    );

    // Fullscreen mode suppresses drop shadow.
    server.set_keyboard_focus(Some(&floating_id));
    server
        .execute_window_operation(
            &floating_id,
            WindowOperation::SetMode(WindowModeAction::SetFullscreen(true)),
        )
        .unwrap();
    client.sync(&mut server);
    let serial = *floating.events.lock().unwrap().serials.last().unwrap();
    floating.xdg.ack_configure(serial);
    floating.surface.commit();
    client.sync(&mut server);
    assert!(server.window(&floating_id).unwrap().mode() == crate::wayland::WindowMode::Fullscreen);
    let (fs_pixels, _) = canvas.draw(&server);
    assert_eq!(at(&fs_pixels, 40, 86), 0xff000000);

    // Disabling shadow clears all shadow pixels cleanly.
    server
        .execute_window_operation(
            &floating_id,
            WindowOperation::SetMode(WindowModeAction::SetFullscreen(false)),
        )
        .unwrap();
    client.sync(&mut server);
    let serial = *floating.events.lock().unwrap().serials.last().unwrap();
    floating.xdg.ack_configure(serial);
    floating.surface.commit();
    client.sync(&mut server);
    server.set_shadow(ShadowStyle::default());
    let (cleared_pixels, _) = canvas.draw(&server);
    assert_eq!(at(&cleared_pixels, 40, 86), 0xffffffff);
}

#[test]
fn inactive_focus_ring_inactive_dim_and_window_rule_opacity_render_and_invalidate_damage() {
    const WHITE: u32 = 0xffffffff;
    const RED: u32 = 0xffff0000;
    const BLUE: u32 = 0xff0000ff;
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: Transform::Normal,
            size: (160, 100).into(),
            location: (0, 0).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
        },
    );
    server.set_appearance(Appearance {
        corner_radius: 0,
        focus_width: 2,
        focus_color: [1.0, 0.0, 0.0, 1.0],
        inactive_focus_color: [0.0, 0.0, 1.0, 1.0],
        inactive_dim: 0.5,
    });
    let mut client = TestClient::connect(&mut server);

    let backdrop = Native::new(&client);
    let white = solid(&client, (160, 100), WHITE);
    backdrop.map(&mut client, &mut server, &white);
    let backdrop_id = backdrop.id(&server, &client);
    server.place_window(&backdrop_id, (0, 0).into());

    let a = Native::new(&client);
    let a_buf = solid(&client, (40, 40), WHITE);
    a.top.set_app_id("org.example.Alpha".into());
    a.map(&mut client, &mut server, &a_buf);
    let a_id = a.id(&server, &client);
    server.place_window(&a_id, (20, 20).into());

    let b = Native::new(&client);
    let b_buf = solid(&client, (40, 40), BLUE);
    b.top.set_app_id("org.example.Beta".into());
    b.map(&mut client, &mut server, &b_buf);
    let b_id = b.id(&server, &client);
    server.place_window(&b_id, (90, 20).into());

    server.raise_window(&a_id);
    server.raise_window(&b_id);
    server.set_keyboard_focus(Some(&a_id));

    let mut canvas = Canvas::new((160, 100), (0, 0), 1.);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 160 + x];

    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    // Focused window `a` gets red focus ring and undimmed interior.
    assert_eq!(at(&pixels, 40, 19), RED);
    assert_eq!(at(&pixels, 40, 40), WHITE);
    // Unfocused window `b` gets blue inactive ring and ~50% darkened interior.
    assert_eq!(at(&pixels, 110, 19), BLUE);
    let b_dimmed = at(&pixels, 110, 40);
    assert_eq!((b_dimmed >> 16) & 0xff, 0);
    assert_eq!((b_dimmed >> 8) & 0xff, 0);
    assert!(
        (110..=145).contains(&(b_dimmed & 0xff)),
        "expected ~50% dimmed blue interior, got 0x{b_dimmed:08x}"
    );
    // Idle frame schedules zero damage.
    assert!(!canvas.draw(&server).1, "idle frame scheduled damage");

    // Switching focus to `b` swaps ring colors and moves the dim scrim onto `a`.
    server.set_keyboard_focus(Some(&b_id));
    let (swapped, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(at(&swapped, 40, 19), BLUE);
    let a_dimmed = at(&swapped, 40, 40);
    assert!(
        (110..=145).contains(&(a_dimmed & 0xff)),
        "expected ~50% dimmed white interior on unfocused window, got 0x{a_dimmed:08x}"
    );
    assert_eq!(at(&swapped, 110, 19), RED);
    assert_eq!(at(&swapped, 110, 40), BLUE);

    // Clearing inactive_dim removes the dim scrim cleanly, and per-window opacity rule
    // blends focused blue window `b` 50% over the now-undimmed white backdrop.
    server.set_appearance(Appearance {
        corner_radius: 0,
        focus_width: 2,
        focus_color: [1.0, 0.0, 0.0, 1.0],
        inactive_focus_color: [0.0, 0.0, 1.0, 1.0],
        inactive_dim: 0.0,
    });
    server.set_opacity_rules(vec![crate::wayland::OpacityRule {
        app_id: Some("org.example.Beta".into()),
        title: None,
        opacity: 0.5,
    }]);
    let (translucent, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(at(&translucent, 40, 40), WHITE);
    let b_blended = at(&translucent, 110, 40);
    assert!(
        (110..=145).contains(&((b_blended >> 16) & 0xff)),
        "expected white backdrop to bleed through 50% opacity rule, got 0x{b_blended:08x}"
    );
    assert_eq!(b_blended & 0xff, 0xff);

    // Clearing opacity rules restores full opaque blue with damage.
    server.set_opacity_rules(Vec::new());
    let (restored, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(at(&restored, 110, 40), BLUE);

    // Per-window focus-color rule overrides the focused ring color even when
    // the global focus ring color is transparent, and tracks live title updates.
    const GREEN: u32 = 0xff00ff00;
    server.set_appearance(Appearance {
        corner_radius: 0,
        focus_width: 2,
        focus_color: [0.0; 4],
        inactive_focus_color: [0.0; 4],
        inactive_dim: 0.0,
    });
    server.set_focus_color_rules(vec![crate::wayland::FocusColorRule {
        app_id: Some("org.example.Beta".into()),
        title: Some("*alert*".into()),
        color: [0.0, 1.0, 0.0, 1.0],
    }]);
    let (before_title, _) = canvas.draw(&server);
    assert_eq!(at(&before_title, 110, 19), WHITE);

    b.top.set_title("ssh alert".into());
    b.surface.commit();
    client.sync(&mut server);
    let (matched_title, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(at(&matched_title, 110, 19), GREEN);

    server.set_focus_color_rules(Vec::new());
    let (cleared_rule, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(at(&cleared_rule, 110, 19), WHITE);
}
