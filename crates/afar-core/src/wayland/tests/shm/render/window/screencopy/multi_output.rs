use super::*;

#[test]
fn screencopy_damage_and_manager_history_are_independent_for_each_output() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let mut peer = Capturer::new(&mut server, 3);
    let first_resource = peer.globals.lock().unwrap().output.clone().unwrap();
    let mut app = TestClient::connect(&mut server);
    let left = Native::new(&app);
    let red = scene::solid(&app, (8, 6), 0xffff0000);
    left.map(&mut app, &mut server, &red);
    server.place_window(&left.id(&server, &app), configuration().location);
    let second_config = OutputConfiguration {
        size: (12, 9).into(),
        scale: 1.5,
        location: (-20, 0).into(),
        ..configuration()
    };
    let second = super::super::output::additional(&mut server, "DP-1", second_config);
    server.state.outputs.focus(&second);
    let right = Native::new(&app);
    let green = scene::solid(&app, (8, 6), 0xff00ff00);
    right.map(&mut app, &mut server, &green);
    server.place_window(&right.id(&server, &app), second_config.location);
    peer.client.sync(&mut server);
    let second_resource = peer.globals.lock().unwrap().output.clone().unwrap();
    peer.globals.lock().unwrap().output = Some(first_resource.clone());
    let (left_frame, left_log) = peer.frame(&mut server, None, false);
    let left_buffer = peer.copy(&mut server, &left_frame, &left_log, false);
    peer.globals.lock().unwrap().output = Some(second_resource.clone());
    let (right_frame, right_log) = peer.frame(&mut server, None, false);
    let right_buffer = peer.copy(&mut server, &right_frame, &right_log, false);

    let mut renderer = PixmanRenderer::new().unwrap();
    for (identity, config) in [(&first, configuration()), (&second, second_config)] {
        let elements = server
            .scene_render_elements(
                &mut renderer,
                Some(identity),
                config.location,
                config.scale.into(),
            )
            .unwrap();
        server.update_capture_damage(identity, &elements, Color32F::BLACK);
    }
    let request = server.take_output_captures(&second).pop().unwrap();
    server
        .complete_output_capture(
            request,
            &[0x22; 12 * 9 * 4],
            Transform::Normal,
            Duration::from_secs(1),
        )
        .unwrap();
    let request = server.take_output_captures(&first).pop().unwrap();
    server
        .complete_output_capture(
            request,
            &[0x11; 8 * 6 * 4],
            Transform::Normal,
            Duration::from_secs(1),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&left_buffer), [0x11; 8 * 6 * 4]);
    assert_eq!(bytes(&right_buffer), [0x22; 12 * 9 * 4]);
    peer.globals.lock().unwrap().output = Some(first_resource);
    let (left_frame, left_log) = peer.frame(&mut server, None, false);
    let _left_buffer = peer.copy(&mut server, &left_frame, &left_log, true);
    peer.globals.lock().unwrap().output = Some(second_resource);
    let (right_frame, right_log) = peer.frame(&mut server, None, false);
    let _right_buffer = peer.copy(&mut server, &right_frame, &right_log, true);
    assert!(!server.output_capture_pending(&first));
    assert!(!server.output_capture_pending(&second));
    let blue = scene::solid(&app, (8, 6), 0xff0000ff);
    blue.attach(&left.surface);
    left.surface.damage_buffer(0, 0, 8, 6);
    left.surface.commit();
    app.sync(&mut server);
    let elements = server
        .scene_render_elements(
            &mut renderer,
            Some(&first),
            configuration().location,
            1.0.into(),
        )
        .unwrap();
    server.update_capture_damage(&first, &elements, Color32F::BLACK);
    assert!(server.output_capture_pending(&first));
    assert!(!server.output_capture_pending(&second));
    assert!(server.take_output_captures(&second).is_empty());
    let request = server.take_output_captures(&first).pop().unwrap();
    server
        .complete_output_capture(
            request,
            &[0x33; 8 * 6 * 4],
            Transform::Normal,
            Duration::from_secs(2),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert!(left_log.lock().unwrap().order.contains(&"ready"));
    assert!(!right_log.lock().unwrap().order.contains(&"ready"));
}
