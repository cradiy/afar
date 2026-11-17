use super::*;
use smithay::output::WeakOutput;

fn sample_on(server: &mut WaylandServer, renderer: &mut PixmanRenderer, identity: &WeakOutput) {
    let scale = server
        .outputs()
        .find_map(|(output, configuration)| (output == identity).then_some(configuration.scale))
        .unwrap();
    let elements = server.cursor_capture_elements(renderer, identity).unwrap();
    let crate::wayland::CursorImage::Surface { hotspot, .. } = server.cursor_image() else {
        panic!("expected client cursor");
    };
    let hotspot = hotspot.to_physical(scale).to_i32_round();
    server.update_capture_cursor(identity, elements.iter(), hotspot);
}

#[test]
fn cursor_images_keep_output_scale_constraints_and_generation_separate_across_focus_changes() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let (mut app, _window, pointer, cursor, image) = owner(&mut server);
    let mut peer = Capturer::new(&mut server);
    let first_source = output_source(&peer);
    let first_session = session(&mut peer, &mut server, &first_source);
    let second = super::super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            size: (8, 8).into(),
            scale: 2.,
            location: (8, 0).into(),
            ..configuration((4, 4))
        },
    );
    peer.client.sync(&mut server);
    let second_source = output_source(&peer);
    let second_session = session(&mut peer, &mut server, &second_source);
    let mut renderer = PixmanRenderer::new().unwrap();
    server.state.outputs.focus(&second);
    sample_on(&mut server, &mut renderer, &first);
    server.state.outputs.focus(&first);
    sample_on(&mut server, &mut renderer, &second);
    peer.client.sync(&mut server);
    assert_eq!(first_session.log.frames.lock().unwrap().sizes, [(4, 2)]);
    assert_eq!(second_session.log.frames.lock().unwrap().sizes, [(8, 4)]);
    let (first_frame, first_buffer) = frame(&mut peer, &mut server, &first_session, (4, 2));
    let request = server.take_output_captures(&first).pop().unwrap();
    server
        .complete_output_capture(
            request,
            &[0x11; 32],
            Transform::Normal,
            Duration::from_secs(1),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&first_buffer), [0x11; 32]);
    first_frame.destroy();
    peer.client.sync(&mut server);
    let (_waiting, _) = frame(&mut peer, &mut server, &first_session, (4, 2));
    assert!(!server.output_capture_pending(&first));
    let (_second_frame, second_buffer) = frame(&mut peer, &mut server, &second_session, (8, 4));
    assert!(!server.output_capture_pending(&second));
    server.state.outputs.focus(&second);
    let window = Native::new(&app);
    let content = scene::solid(&app, (4, 4), 0xff0000ff);
    window.map(&mut app, &mut server, &content);
    server.place_window(&window.id(&server, &app), (8, 0).into());
    server.pointer_motion((9., 1.).into(), InputTime::now());
    app.sync(&mut server);
    pointer.set_cursor(
        server.state.pointer.last_enter().unwrap().into(),
        Some(&cursor),
        2,
        1,
    );
    image.attach(&cursor);
    cursor.commit();
    app.sync(&mut server);
    sample_on(&mut server, &mut renderer, &second);
    server.state.outputs.focus(&first);
    assert!(!server.output_capture_pending(&first));
    let request = server.take_output_captures(&second).pop().unwrap();
    assert_eq!(request.configuration().scale, 2.);
    server
        .complete_output_capture(
            request,
            &[0x22; 128],
            Transform::Normal,
            Duration::from_secs(2),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&second_buffer), [0x22; 128]);
    assert_eq!(first_session.log.frames.lock().unwrap().ready, 1);
    assert_eq!(second_session.log.frames.lock().unwrap().ready, 1);
    assert_eq!(first_session.log.frames.lock().unwrap().stopped, 0);
    assert!(
        first_session
            .log
            .events
            .lock()
            .unwrap()
            .contains(&Event::Leave)
    );
    assert!(
        second_session
            .log
            .events
            .lock()
            .unwrap()
            .contains(&Event::Position(2, 2))
    );
}
