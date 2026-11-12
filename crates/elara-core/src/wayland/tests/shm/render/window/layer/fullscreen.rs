use super::*;

fn commit_mode(client: &mut TestClient, server: &mut WaylandServer, native: &Native) {
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    native.surface.commit();
    client.sync(server);
}

#[test]
fn fullscreen_commit_hides_passive_top_input_and_callbacks_but_preserves_overlay() {
    let mut server = server();
    server.state.set_touch_available(true);
    let (mut app, native, _image, id) = app(&mut server);
    let (_touch, touches) = touch::bind(&mut app, &mut server);
    let mut shell = Shell::new(&mut server, ClientRole::Shell);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    let overlay = shell.layer(
        shell::Layer::Overlay,
        (2, 2),
        layer::Anchor::Top | layer::Anchor::Right,
        -1,
        layer::KeyboardInteractivity::None,
    );
    let _overlay = overlay.map(&mut shell, &mut server, (2, 2), 0xffffffff);
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    let panel_id = shell.client.server_surface(&server, &panel.surface).id();
    assert_eq!(server.pointer_focus(), Some(panel_id.clone()));
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);

    native.top.set_fullscreen(None);
    app.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    assert_eq!(server.pointer_focus(), Some(panel_id.clone()));
    let frames = Arc::new(Mutex::new(Vec::new()));
    shell.client.request_frame(&panel.surface, 1, &frames);
    panel.surface.commit();
    shell.client.request_frame(&overlay.surface, 2, &frames);
    overlay.surface.commit();
    shell.client.sync(&mut server);
    commit_mode(&mut app, &mut server, &native);
    let pixels = canvas.draw_frame(&mut server);
    shell.client.sync(&mut server);
    assert_eq!(pixels[0], 0xff0000ff);
    assert_eq!(pixels[11], 0xffffffff);
    assert_eq!(frames.lock().unwrap().len(), 1);
    assert_eq!(frames.lock().unwrap()[0].0, 2);
    assert_eq!(server.pointer_focus(), Some(id.surface.clone()));
    touch::down(&mut server, 0, 10.5, 20.5);
    server.state.touch_frame();
    app.sync(&mut server);
    assert!(
        touch::take(&touches)
            .iter()
            .any(|event| matches!(event, touch::Event::Down(_, 0, 0.5, 0.5, _)))
    );
    touch::up(&mut server, 0);
    server.pointer_motion((21.5, 20.5).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus(),
        Some(shell.client.server_surface(&server, &overlay.surface).id())
    );
    assert_eq!(
        server.output_work_area().unwrap(),
        Rectangle::new((10, 22).into(), (12, 6).into())
    );

    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    native.top.unset_fullscreen();
    app.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    commit_mode(&mut app, &mut server, &native);
    assert_eq!(canvas.draw_frame(&mut server)[0], 0xff00ff00);
    shell.client.sync(&mut server);
    assert_eq!(server.pointer_focus(), Some(panel_id));
    assert_eq!(frames.lock().unwrap().len(), 2);
    assert_eq!(frames.lock().unwrap()[1].0, 1);
    assert!(!canvas.draw(&server).1);
}

#[test]
fn fullscreen_keeps_exclusive_and_focused_on_demand_layers_visible_until_focus_returns() {
    let mut server = server();
    let (mut app, native, _image, id) = app(&mut server);
    let mut shell = Shell::new(&mut server, ClientRole::Shell);
    let (_keys, keys) = keyboard::bind(&mut shell.client, &mut server);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::Exclusive,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    native.top.set_fullscreen(None);
    app.sync(&mut server);
    commit_mode(&mut app, &mut server, &native);
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    assert!(!server.set_keyboard_focus(Some(&id)));
    keyboard::take(&keys);
    keyboard::key(&mut server, 30, KeyState::Pressed, 1);
    keyboard::key(&mut server, 30, KeyState::Released, 2);
    shell.client.sync(&mut server);
    assert_eq!(
        keyboard::take(&keys)
            .iter()
            .filter(|event| matches!(event, KeyEvent::Key(30, _, _, _)))
            .count(),
        2
    );

    panel
        .role
        .set_keyboard_interactivity(layer::KeyboardInteractivity::OnDemand);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus(),
        Some(shell.client.server_surface(&server, &panel.surface).id())
    );
    assert!(server.set_keyboard_focus(Some(&id)));
    assert_eq!(
        server.pointer_focus(),
        Some(id.surface.clone()),
        "a hidden OnDemand layer retained a stationary pointer"
    );
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    assert!(!canvas.draw(&server).1);
}

#[test]
fn offscreen_and_minimized_fullscreen_columns_do_not_hide_top_layers() {
    let mut server = server();
    let (mut app, native, _image, id) = app(&mut server);
    let mut shell = Shell::new(&mut server, ClientRole::Shell);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::None,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    native.top.set_fullscreen(None);
    app.sync(&mut server);
    commit_mode(&mut app, &mut server, &native);
    let mapping = server.window(&id).unwrap().mapping().unwrap();
    let geometry = server.window(&id).unwrap().floating_geometry().unwrap();
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: mapping.clone(),
                geometry,
                mode_origin: (4, 20).into(),
            }]
        })
        .unwrap();
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[0], 0xff0000ff);
    assert_eq!(pixels[11], 0xff00ff00);
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: mapping.clone(),
                geometry,
                mode_origin: (-2, 20).into(),
            }]
        })
        .unwrap();
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus(),
        Some(shell.client.server_surface(&server, &panel.surface).id())
    );
    server
        .arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target: mapping }])
        .unwrap();
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    native.top.set_minimized();
    app.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    assert!(!canvas.draw(&server).1);
}

#[test]
fn fullscreen_closing_picture_fades_above_panel_without_retaining_input() {
    let mut server = server();
    let (mut app, native, _image, _id) = app(&mut server);
    let mut shell = Shell::new(&mut server, ClientRole::Shell);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::None,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    native.top.set_fullscreen(None);
    app.sync(&mut server);
    commit_mode(&mut app, &mut server, &native);
    server.enable_motion();
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    app.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus(),
        Some(shell.client.server_surface(&server, &panel.surface).id())
    );
    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert!(server.advance_motion(start + Duration::from_millis(80)));
    let pixel = canvas.draw(&server).0[0];
    assert!(
        pixel & 0xff00 > 0 && pixel & 0xff > 0,
        "the panel appeared abruptly above the fullscreen closing picture"
    );
    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    assert!(!canvas.draw(&server).1);
}
