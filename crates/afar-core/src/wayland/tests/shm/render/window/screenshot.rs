use super::*;

fn solid_buffer(client: &TestClient, w: i32, h: i32, argb: u32) -> TestBuffer {
    let buffer = client.buffer(w, h, wl_shm::Format::Xrgb8888);
    let count = usize::try_from(w * h).unwrap();
    write_pixels(&buffer.file, 0, &vec![argb; count]);
    buffer
}

fn decode_png_rgba(bytes: &[u8]) -> (u32, u32, Vec<[u8; 4]>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut raw = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut raw).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    let pixels = raw[..info.buffer_size()]
        .as_chunks::<4>()
        .0
        .to_vec();
    (info.width, info.height, pixels)
}

#[test]
fn fullscreen_screenshot_captures_upright_scaled_output_without_cursor() {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (64, 48).into(),
            scale: 2.0,
            location: (100, 50).into(),
        },
    ));
    let out = server.output_identity().unwrap();

    let mut client = TestClient::connect(&mut server);
    let a = Native::new(&client);
    let b = Native::new(&client);
    let red = solid_buffer(&client, 10, 8, 0xffff0000);
    let green = solid_buffer(&client, 8, 6, 0xff00ff00);
    a.map(&mut client, &mut server, &red);
    b.map(&mut client, &mut server, &green);
    let a_id = a.id(&server, &client);
    let b_id = b.id(&server, &client);
    assert!(server.place_window(&a_id, (104, 54).into()));
    assert!(server.place_window(&b_id, (118, 60).into()));

    // Attach a distinct surface cursor right over window A; screenshots must omit it.
    let (wl_pointer, pointer_events) = pointer::bind(&mut client, &mut server);
    let cursor_surface = client.create_surface();
    let blue_cursor = solid_buffer(&client, 4, 4, 0xff0000ff);
    blue_cursor.attach(&cursor_surface);
    cursor_surface.commit();
    server.pointer_motion((106.0, 56.0).into(), smithay::backend::input::InputTime::now());
    client.sync(&mut server);
    if let Some(serial) = pointer::take(&pointer_events)
        .into_iter()
        .find_map(|ev| match ev {
            pointer::Event::Enter(serial, ..) => Some(serial),
            _ => None,
        })
    {
        wl_pointer.set_cursor(serial, Some(&cursor_surface), 0, 0);
        client.sync(&mut server);
    }

    assert!(server.request_screen_screenshot(Some(out.clone())));
    let target = server.take_screenshot_request().unwrap();
    assert_eq!(target, ScreenshotTarget::Output(out.clone()));
    assert!(server.take_screenshot_request().is_none());

    let captured = server.capture_screenshot_png(&target).unwrap();
    assert_eq!((captured.width, captured.height), (64, 48));
    let (w, h, pixels) = decode_png_rgba(&captured.png);
    assert_eq!((w, h), (64, 48));

    // Window A at logical (104, 54) relative to output (100, 50) -> physical (8, 8).
    assert_eq!(pixels[(10 * 64 + 10) as usize], [255, 0, 0, 255]);
    // Cursor surface was centered over logical (106, 56) -> physical (12, 12); must still show red.
    assert_eq!(pixels[(12 * 64 + 12) as usize], [255, 0, 0, 255]);
    // Window B at logical (118, 60) -> physical (36, 20).
    assert_eq!(pixels[(24 * 64 + 40) as usize], [0, 255, 0, 255]);
}

#[test]
fn interactive_region_selection_isolates_pointer_draws_cutout_overlay_and_captures_clean_crop() {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (240, 180).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    ));
    let out = server.output_identity().unwrap();

    let mut client = TestClient::connect(&mut server);
    let (_pointer, pointer_events) = pointer::bind(&mut client, &mut server);
    let win = Native::new(&client);
    let yellow = solid_buffer(&client, 120, 80, 0xffffff00);
    win.map(&mut client, &mut server, &yellow);
    let win_id = win.id(&server, &client);
    assert!(server.place_window(&win_id, (40, 50).into()));

    server.pointer_motion((45.0, 55.0).into(), smithay::backend::input::InputTime::now());
    client.sync(&mut server);
    pointer::take(&pointer_events);

    let mut canvas = scene::Canvas::new((240, 180), (0, 0), 1.0);
    let (baseline, _, _) = canvas.render_on(&server, Some(&out));
    assert_eq!(baseline[85 * 240 + 100], 0xffffff00);

    assert!(server.begin_screenshot_selection());
    assert!(server.screenshot_active());
    assert!(server.pointer_grabbed());
    assert_eq!(
        *server.cursor_image(),
        CursorImage::Named(smithay::input::pointer::CursorIcon::Crosshair)
    );
    client.sync(&mut server);
    pointer::take(&pointer_events);

    // Idle screenshot mode dims the output compared to baseline and renders crosshair guides
    // that follow cursor movement outside the central cursor gap.
    let (dimmed, changed, _) = canvas.render_on(&server, Some(&out));
    assert!(changed);
    assert_ne!(dimmed[85 * 240 + 100], 0xffffff00);
    server.pointer_motion((90.0, 75.0).into(), smithay::backend::input::InputTime::now());
    let (moved, moved_changed, _) = canvas.render_on(&server, Some(&out));
    assert!(moved_changed);
    assert_ne!(moved[75 * 240 + 120], moved[74 * 240 + 120]);
    assert_ne!(moved[105 * 240 + 90], moved[105 * 240 + 89]);

    // Drag an 80x50 box from (60, 60) to (140, 110); client must receive zero pointer events.
    server.pointer_motion((60.0, 60.0).into(), smithay::backend::input::InputTime::now());
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    server.pointer_motion((140.0, 110.0).into(), smithay::backend::input::InputTime::now());
    client.sync(&mut server);
    assert!(
        pointer::take(&pointer_events).is_empty(),
        "screenshot grab must suppress client motion and press events"
    );

    // Every pixel inside the cutout [60..140, 60..110] stays crisp yellow while outside draws
    // the dual-contrast outline and corner brackets without overlapping the selection interior.
    let (during_drag, _, _) = canvas.render_on(&server, Some(&out));
    for y in 60..110 {
        for x in 60..140 {
            assert_eq!(during_drag[y * 240 + x], 0xffffff00);
        }
    }
    assert_ne!(during_drag[59 * 240 + 100], during_drag[56 * 240 + 100]);
    assert_ne!(during_drag[55 * 240 + 45], 0xffffff00);

    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Released,
        smithay::backend::input::InputTime::now(),
    );
    client.sync(&mut server);
    assert!(
        pointer::take(&pointer_events)
            .into_iter()
            .all(|ev| !matches!(ev, pointer::Event::Button(_, _, _))),
        "screenshot release must not leak button release to clients"
    );
    assert!(!server.screenshot_active());

    let expected = Rectangle::new((60, 60).into(), (80, 50).into());
    let target = server.take_screenshot_request().unwrap();
    assert_eq!(target, ScreenshotTarget::Region(expected));

    let captured = server.capture_screenshot_png(&target).unwrap();
    assert_eq!((captured.width, captured.height), (80, 50));
    let (w, h, pixels) = decode_png_rgba(&captured.png);
    assert_eq!((w, h), (80, 50));
    // Every pixel inside [60..140, 60..110] overlaps window [40..160, 50..130] and must be pure yellow.
    assert!(pixels.iter().all(|px| *px == [255, 255, 0, 255]));

    // Right-click cancels without queueing or leaking to clients.
    assert!(server.begin_screenshot_selection());
    server.pointer_button(
        0x111,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    server.pointer_button(
        0x111,
        smithay::backend::input::ButtonState::Released,
        smithay::backend::input::InputTime::now(),
    );
    client.sync(&mut server);
    assert!(!server.screenshot_active());
    assert!(server.take_screenshot_request().is_none());
    assert!(
        pointer::take(&pointer_events)
            .into_iter()
            .all(|ev| !matches!(ev, pointer::Event::Button(_, _, _)))
    );

    // Confirm without dragging falls back to the active output fullscreen.
    assert!(server.begin_screenshot_selection());
    assert!(server.confirm_screenshot_selection());
    assert!(!server.screenshot_active());
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Output(out.clone()))
    );

    // Suspending seat input cancels active selection cleanly.
    assert!(server.begin_screenshot_selection());
    server.set_input_active(false);
    assert!(!server.screenshot_active());
    assert!(server.take_screenshot_request().is_none());
}

#[test]
fn idle_screenshot_hud_renders_bottom_pill_and_hides_during_drag() {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (640, 360).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    ));
    let out = server.output_identity().unwrap();
    let mut canvas = scene::Canvas::new((640, 360), (0, 0), 1.0);
    let _ = canvas.render_on(&server, Some(&out));

    server.pointer_motion((120.0, 120.0).into(), smithay::backend::input::InputTime::now());
    assert!(server.begin_screenshot_selection());
    let (idle, _, _) = canvas.render_on(&server, Some(&out));
    // Bottom-center HUD pill sits around y = 360 - 34 - 38 = 288..326; compare against
    // plain scrim pixel at (40, 305) away from cursor (120, 120) and HUD pill.
    assert_ne!(idle[305 * 640 + 320], idle[305 * 640 + 40]);

    server.pointer_motion((180.0, 140.0).into(), smithay::backend::input::InputTime::now());
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    server.pointer_motion((280.0, 220.0).into(), smithay::backend::input::InputTime::now());
    let (dragging, _, _) = canvas.render_on(&server, Some(&out));
    // Once a selection region exists, the bottom HUD pill clears so the whole desktop
    // near the bottom remains unobstructed for capturing.
    assert_eq!(dragging[305 * 640 + 320], dragging[305 * 640 + 40]);
}

#[test]
fn window_screenshot_captures_isolated_occluded_and_background_space_windows() {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (240, 180).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    ));

    let mut client = TestClient::connect(&mut server);
    let bottom = Native::new(&client);
    let top = Native::new(&client);
    let hidden = Native::new(&client);
    let red = solid_buffer(&client, 40, 30, 0xffff0000);
    let green = solid_buffer(&client, 60, 50, 0xff00ff00);
    let blue = solid_buffer(&client, 24, 16, 0xff0000ff);
    bottom.map(&mut client, &mut server, &red);
    top.map(&mut client, &mut server, &green);
    hidden.map(&mut client, &mut server, &blue);

    let bottom_id = bottom.id(&server, &client);
    let top_id = top.id(&server, &client);
    let hidden_id = hidden.id(&server, &client);
    assert!(server.place_window(&bottom_id, (20, 20).into()));
    assert!(server.place_window(&top_id, (10, 10).into()));
    assert!(server.place_window(&hidden_id, (50, 50).into()));
    server.activate_window(&top_id);

    let space2 = server.ensure_interactive_space(2).unwrap();
    assert!(server.move_window_to_space(&hidden_id, space2));

    // Requesting a focused window capture queues ScreenshotTarget::Window(top_id).
    assert!(server.request_window_screenshot(None));
    assert_eq!(
        server.take_screenshot_request(),
        Some(ScreenshotTarget::Window(top_id))
    );

    // Capturing the occluded bottom window produces only red pixels (no green cover).
    let captured_bottom = server
        .capture_screenshot_png(&ScreenshotTarget::Window(bottom_id.clone()))
        .unwrap();
    assert_eq!((captured_bottom.width, captured_bottom.height), (40, 30));
    let (w, h, bottom_pixels) = decode_png_rgba(&captured_bottom.png);
    assert_eq!((w, h), (40, 30));
    assert!(bottom_pixels.iter().all(|px| *px == [255, 0, 0, 255]));

    // Capturing a window on an inactive workspace still renders its clean pixels.
    let captured_hidden = server
        .capture_screenshot_png(&ScreenshotTarget::Window(hidden_id))
        .unwrap();
    assert_eq!((captured_hidden.width, captured_hidden.height), (24, 16));
    let (_, _, hidden_pixels) = decode_png_rgba(&captured_hidden.png);
    assert!(hidden_pixels.iter().all(|px| *px == [0, 0, 255, 255]));

    // Minimized windows are rejected cleanly.
    assert!(server.set_window_minimized(&bottom_id, true));
    assert!(!server.request_window_screenshot(Some(&bottom_id)));
    assert!(
        server
            .capture_screenshot_png(&ScreenshotTarget::Window(bottom_id))
            .is_err()
    );
}

#[test]
fn region_screenshot_freezes_display_and_captures_original_frame_despite_live_changes() {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (240, 180).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    ));
    let out = server.output_identity().unwrap();

    let mut client = TestClient::connect(&mut server);
    let win = Native::new(&client);
    let yellow = solid_buffer(&client, 120, 80, 0xffffff00);
    let red = solid_buffer(&client, 120, 80, 0xffff0000);
    let green = solid_buffer(&client, 120, 80, 0xff00ff00);
    let blue = solid_buffer(&client, 120, 80, 0xff0000ff);
    win.map(&mut client, &mut server, &yellow);
    let win_id = win.id(&server, &client);
    assert!(server.place_window(&win_id, (40, 50).into()));

    let mut canvas = scene::Canvas::new((240, 180), (0, 0), 1.0);
    let (baseline, _, _) = canvas.render_on(&server, Some(&out));
    assert_eq!(baseline[85 * 240 + 100], 0xffffff00);

    // Trigger selection and eagerly freeze the desktop snapshot.
    assert!(server.begin_screenshot_selection());
    assert!(server.screenshot_needs_freeze());
    server.freeze_screenshot().unwrap();
    assert!(!server.screenshot_needs_freeze());

    // Live client buffer updates must release the old wl_buffer immediately and must
    // not leak into the frozen selection overlay.
    red.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        yellow.releases(),
        1,
        "frozen screenshot snapshot must not retain client wl_buffers"
    );

    server.pointer_motion((60.0, 60.0).into(), smithay::backend::input::InputTime::now());
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    server.pointer_motion((140.0, 110.0).into(), smithay::backend::input::InputTime::now());

    let (during_drag, _, _) = canvas.render_on(&server, Some(&out));
    for y in 60..110 {
        for x in 60..140 {
            assert_eq!(
                during_drag[y * 240 + x],
                0xffffff00,
                "frozen selection cutout must keep original yellow pixel at ({x}, {y})"
            );
        }
    }

    // Even if the window closes before drag release, the exported crop stays yellow.
    win.surface.attach(None, 0, 0);
    win.surface.commit();
    client.sync(&mut server);
    assert!(server.window(&win_id).is_some_and(|w| !w.is_mapped()));

    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Released,
        smithay::backend::input::InputTime::now(),
    );
    let target = server.take_screenshot_request().unwrap();
    assert_eq!(
        target,
        ScreenshotTarget::Region(Rectangle::new((60, 60).into(), (80, 50).into()))
    );
    let captured = server.capture_screenshot_png(&target).unwrap();
    let (w, h, pixels) = decode_png_rgba(&captured.png);
    assert_eq!((w, h), (80, 50));
    assert!(pixels.iter().all(|px| *px == [255, 255, 0, 255]));

    // Once selection ends, live rendering resumes (the unmapped window is gone).
    let (after_confirm, _, _) = canvas.render_on(&server, Some(&out));
    assert_ne!(after_confirm[85 * 240 + 100], 0xffffff00);

    // Enter confirmation also exports from the frozen snapshot.
    win.map(&mut client, &mut server, &green);
    let win_id = win.id(&server, &client);
    assert!(server.place_window(&win_id, (40, 50).into()));
    assert!(server.begin_screenshot_selection());
    server.freeze_screenshot().unwrap();
    blue.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert!(server.confirm_screenshot_selection());
    let target = server.take_screenshot_request().unwrap();
    assert_eq!(target, ScreenshotTarget::Output(out.clone()));
    let captured = server.capture_screenshot_png(&target).unwrap();
    let (_, _, full_pixels) = decode_png_rgba(&captured.png);
    assert_eq!(full_pixels[85 * 240 + 100], [0, 255, 0, 255]);

    // Cancelling discards the frozen snapshot so later captures see live blue pixels.
    assert!(server.begin_screenshot_selection());
    server.freeze_screenshot().unwrap();
    assert!(server.cancel_screenshot_selection());
    assert!(server.request_screen_screenshot(Some(out)));
    let target = server.take_screenshot_request().unwrap();
    let captured = server.capture_screenshot_png(&target).unwrap();
    let (_, _, live_pixels) = decode_png_rgba(&captured.png);
    assert_eq!(live_pixels[85 * 240 + 100], [0, 0, 255, 255]);
}

#[test]
fn block_out_from_redacts_screencast_screenshot_popups_dialogs_and_previews() {
    use crate::wayland::{BlockOutFrom, BlockOutRule, RenderTarget};

    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (240, 180).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    ));
    let out = server.output_identity().unwrap();

    let mut client = TestClient::connect(&mut server);
    let secret = Native::new(&client);
    secret.top.set_app_id("org.keepassxc.KeePassXC".into());
    secret.top.set_title("Vault".into());
    let public_win = Native::new(&client);
    public_win.top.set_app_id("org.example.Public".into());

    let red = solid_buffer(&client, 60, 50, 0xffff0000);
    let green = solid_buffer(&client, 60, 50, 0xff00ff00);
    let cyan = solid_buffer(&client, 30, 24, 0xff00ffff);
    secret.map(&mut client, &mut server, &red);
    public_win.map(&mut client, &mut server, &green);

    let dialog = Native::new(&client);
    dialog.top.set_parent(Some(&secret.top));
    dialog.top.set_app_id("org.example.Dialog".into());
    dialog.map(&mut client, &mut server, &cyan);

    let secret_id = secret.id(&server, &client);
    let public_id = public_win.id(&server, &client);
    let dialog_id = dialog.id(&server, &client);
    assert!(server.place_window(&secret_id, (10, 10).into()));
    assert!(server.place_window(&public_id, (120, 10).into()));
    assert!(server.place_window(&dialog_id, (10, 80).into()));

    // Attach an xdg popup owned by `secret` extending into (69..89, 15..35) over empty desktop.
    let positioner = client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&client.queue.handle(), ());
    positioner.set_size(20, 20);
    positioner.set_anchor_rect(59, 5, 1, 1);
    positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    let popup_log: popup::Log = Default::default();
    let popup_surface = client.create_surface();
    let popup_xdg = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
        &popup_surface,
        &client.queue.handle(),
        popup_log.clone(),
    );
    let _popup_role = popup_xdg.get_popup(
        Some(&secret.xdg),
        &positioner,
        &client.queue.handle(),
        popup_log.clone(),
    );
    popup_surface.commit();
    client.sync(&mut server);
    let popup_serial = popup_log
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            popup::Event::Surface(id, serial) if *id == popup_xdg.id().protocol_id() => {
                Some(*serial)
            }
            _ => None,
        })
        .unwrap();
    popup_xdg.ack_configure(popup_serial);
    let yellow = solid_buffer(&client, 20, 20, 0xffffff00);
    yellow.attach(&popup_surface);
    popup_surface.commit();
    client.sync(&mut server);

    server.set_block_out_rules(vec![BlockOutRule {
        app_id: Some("org.keepassxc.*".into()),
        title: None,
        target: BlockOutFrom::Screencast,
    }]);

    // Display output still renders secret window, inherited child dialog, popup, and public window.
    let mut display_canvas = scene::Canvas::new((240, 180), (0, 0), 1.0);
    let (display_px, _, _) =
        display_canvas.render_on_target(&server, Some(&out), RenderTarget::Display);
    assert_eq!(display_px[30 * 240 + 30], 0xffff0000);
    assert_eq!(display_px[90 * 240 + 20], 0xff00ffff);
    assert_eq!(display_px[22 * 240 + 78], 0xffffff00);
    assert_eq!(display_px[30 * 240 + 140], 0xff00ff00);

    // Screencast redacts secret window + inherited child dialog to black, hides popup, keeps public green.
    let mut cast_canvas = scene::Canvas::new((240, 180), (0, 0), 1.0);
    let (cast_px, _, _) =
        cast_canvas.render_on_target(&server, Some(&out), RenderTarget::Screencast);
    assert_eq!(cast_px[30 * 240 + 30], 0xff000000);
    assert_eq!(cast_px[90 * 240 + 20], 0xff000000);
    assert_eq!(cast_px[22 * 240 + 78], 0xff000000);
    assert_eq!(cast_px[30 * 240 + 140], 0xff00ff00);

    // Screencast-only block still permits user's own built-in output and window screenshots.
    let out_shot = server
        .capture_screenshot_png(&ScreenshotTarget::Output(out.clone()))
        .unwrap();
    let (_, _, out_rgba) = decode_png_rgba(&out_shot.png);
    assert_eq!(out_rgba[30 * 240 + 30], [255, 0, 0, 255]);
    assert_eq!(out_rgba[30 * 240 + 140], [0, 255, 0, 255]);
    let win_shot = server
        .capture_screenshot_png(&ScreenshotTarget::Window(secret_id.clone()))
        .unwrap();
    let (_, _, win_rgba) = decode_png_rgba(&win_shot.png);
    assert!(win_rgba.iter().all(|px| *px == [255, 0, 0, 255]));

    // Interactive freeze while screencasting must NOT leak a screencast-blocked window via frozen frame.
    assert!(server.begin_screenshot_selection());
    server.freeze_screenshot().unwrap();
    let (cast_during_freeze, _, _) =
        cast_canvas.render_on_target(&server, Some(&out), RenderTarget::Screencast);
    assert_eq!(cast_during_freeze[30 * 240 + 30], 0xff000000);
    assert_eq!(cast_during_freeze[30 * 240 + 140], 0xff00ff00);
    assert!(server.cancel_screenshot_selection());

    // Overview thumbnails must also redact blocked windows in screencast renders.
    let secret_mapping = server.window(&secret_id).unwrap().mapping().unwrap();
    let public_mapping = server.window(&public_id).unwrap().mapping().unwrap();
    server.show_window_overview(&out, &[secret_mapping, public_mapping], 0, "");
    let (overview_display, _, _) =
        display_canvas.render_on_target(&server, Some(&out), RenderTarget::Display);
    let (overview_cast, _, _) =
        cast_canvas.render_on_target(&server, Some(&out), RenderTarget::Screencast);
    assert!(
        overview_display.contains(&0xffff0000),
        "overview display should contain red thumbnail of secret window"
    );
    assert!(
        !overview_cast.contains(&0xffff0000),
        "overview screencast must not leak red pixels of blocked secret window"
    );
    assert!(
        overview_cast.contains(&0xff00ff00),
        "overview screencast should still show unblocked public window thumbnail"
    );
    server.clear_window_overview();

    // Escalating to ScreenCapture blocks built-in output, frozen, and window screenshots too.
    server.set_block_out_rules(vec![
        BlockOutRule {
            app_id: Some("org.keepassxc.*".into()),
            title: None,
            target: BlockOutFrom::ScreenCapture,
        },
        BlockOutRule {
            app_id: Some("org.example.*".into()),
            title: None,
            target: BlockOutFrom::Screencast,
        },
        BlockOutRule {
            app_id: Some("org.example.Public".into()),
            title: None,
            target: BlockOutFrom::None,
        },
    ]);

    let out_shot2 = server
        .capture_screenshot_png(&ScreenshotTarget::Output(out.clone()))
        .unwrap();
    let (_, _, out_rgba2) = decode_png_rgba(&out_shot2.png);
    assert_eq!(out_rgba2[30 * 240 + 30], [0, 0, 0, 255]);
    assert_eq!(out_rgba2[90 * 240 + 20], [0, 0, 0, 255]);
    assert_eq!(out_rgba2[30 * 240 + 140], [0, 255, 0, 255]);

    let win_shot2 = server
        .capture_screenshot_png(&ScreenshotTarget::Window(secret_id))
        .unwrap();
    let (_, _, win_rgba2) = decode_png_rgba(&win_shot2.png);
    assert!(win_rgba2.iter().all(|px| *px == [0, 0, 0, 255]));

    // Display remains completely visible even under ScreenCapture block.
    let (display_after, _, _) =
        display_canvas.render_on_target(&server, Some(&out), RenderTarget::Display);
    assert_eq!(display_after[30 * 240 + 30], 0xffff0000);
    assert_eq!(display_after[30 * 240 + 140], 0xff00ff00);
}
