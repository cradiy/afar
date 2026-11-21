use super::*;

fn scroll(server: &mut WaylandServer, id: &WindowId, x: i32) {
    let target = server.window(id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target,
                geometry: Rectangle::new((x, 0).into(), (4, 2).into()),
                mode_origin: (x, 0).into(),
            }]
        })
        .unwrap();
}

#[test]
fn offscreen_scrolling_resumes_before_commit_and_old_ack_cannot_restore_suspension() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (native, id, _image) = app(&mut client, &mut server);
    scroll(&mut server, &id, 8);
    client.sync(&mut server);
    assert_suspended(&native, true);
    let old = mode::latest(&native).0;
    let count = native.events.lock().unwrap().serials.len();
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        native.events.lock().unwrap().serials.len(),
        count,
        "unchanged hidden content triggered another configure"
    );
    scroll(&mut server, &id, 7);
    client.sync(&mut server);
    assert_suspended(&native, false);
    native.xdg.ack_configure(old);
    native.surface.commit();
    client.sync(&mut server);
    assert_suspended(&native, false);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[7], 0xffff0000);

    scroll(&mut server, &id, -4);
    client.sync(&mut server);
    assert_suspended(&native, true);
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    assert_suspended(&native, false);
    server.set_keyboard_focus(None);
    client.sync(&mut server);
    assert_suspended(&native, true);
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }])
        .unwrap();
    client.sync(&mut server);
    assert_suspended(&native, false);
    assert_eq!(server.window(&id).unwrap().location(), Some((0, 0).into()));
}

#[test]
fn outgoing_animation_stays_awake_and_incoming_placement_resumes_without_waiting_for_new_pixels() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let output = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, id, _image) = app(&mut client, &mut server);
    server.enable_motion();
    scroll(&mut server, &id, 20);
    client.sync(&mut server);
    assert_suspended(&native, false);
    let start = Instant::now();
    server.advance_motion(start + Duration::from_secs(2));
    client.sync(&mut server);
    assert_suspended(&native, true);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);

    scroll(&mut server, &id, 0);
    client.sync(&mut server);
    assert_suspended(&native, false);
    assert!(server.window(&id).unwrap().displayed_location().unwrap().x >= 8.);
    let frames = Arc::new(Mutex::new(Vec::new()));
    client.request_frame(&native.surface, 1, &frames);
    native.surface.commit();
    client.sync(&mut server);
    let (_, _, states) = canvas.render_on(&server, Some(&output));
    assert!(
        server
            .capture_scene_frame_callbacks(Some(&output), &states)
            .is_empty()
    );
    client.sync(&mut server);
    assert!(frames.lock().unwrap().is_empty());
    server.advance_motion(start + Duration::from_secs(4));
    // The client is waiting on its outstanding callback and makes no commit
    // as the compositor moves its last buffer back onto the display.
    let (pixels, _, states) = canvas.render_on(&server, Some(&output));
    assert_eq!(pixels[0], 0xffff0000);
    for callbacks in server.capture_scene_frame_callbacks(Some(&output), &states) {
        server.send_frame_callbacks(callbacks, Duration::from_millis(50));
    }
    client.sync(&mut server);
    assert_eq!(*frames.lock().unwrap(), [(1, 50)]);
    assert_suspended(&native, false);
    assert!(!canvas.draw(&server).1);
    scroll(&mut server, &id, 20);
    client.sync(&mut server);
    assert_suspended(&native, false);
    server.set_input_active(false);
    client.sync(&mut server);
    assert_suspended(&native, true);
}

#[test]
fn a_visible_subsurface_prevents_suspension_until_its_committed_tree_leaves_the_output() {
    let mut server = WaylandServer::new().unwrap();
    let mut config = configuration();
    config.scale = 1.5;
    config.size = (12, 6).into();
    config.location = (-30, 20).into();
    server.publish_output(OutputDescription::nested(), config);
    let mut client = TestClient::connect(&mut server);
    let (native, id, _image) = app(&mut client, &mut server);
    native.xdg.set_window_geometry(0, 0, 4, 2);
    let child = client.create_surface();
    let role = client.subsurface(&child, &native.surface);
    role.set_position(10, 0);
    let image = scene::solid(&client, (2, 2), 0xff00ff00);
    image.attach(&child);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target,
                geometry: Rectangle::new((-38, 20).into(), (4, 2).into()),
                mode_origin: (-38, 20).into(),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    assert_suspended(&native, false);
    let mut canvas = scene::Canvas::new((12, 6), (-30, 20), 1.5);
    assert_eq!(canvas.draw(&server).0[3], 0xff00ff00);

    child.attach(None, 0, 0);
    child.commit();
    client.sync(&mut server);
    assert_suspended(&native, false);
    native.surface.commit();
    client.sync(&mut server);
    assert_suspended(&native, true);
    role.set_desync();
    image.attach(&child);
    child.commit();
    client.sync(&mut server);
    assert_suspended(&native, false);
    assert_eq!(canvas.draw(&server).0[3], 0xff00ff00);
    role.destroy();
    client.sync(&mut server);
    assert_suspended(&native, true);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 72]);
}
