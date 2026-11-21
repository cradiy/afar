use super::*;

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; real GLES capture pixels on two translated outputs"]
fn capture_outputs_render_the_requested_scene_at_its_own_scale_and_origin() {
    use crate::backend::{CursorScene, OutputCapture};
    use smithay::backend::renderer::{Color32F, sync::SyncPoint};
    let (mut graphics, _allocator) = super::super::screencopy::dmabuf::allocator();
    let renderer = graphics.renderer();
    let mut server = server();
    let first = server.output_identity().unwrap();
    let mut left = Capturer::new(&mut server);
    let (_left_source, left_session, left_log) = left.session(&mut server);
    let mut app = TestClient::connect(&mut server);
    let left_window = Native::new(&app);
    let red = scene::solid(&app, (4, 4), 0xffff0000);
    left_window.map(&mut app, &mut server, &red);
    server.place_window(&left_window.id(&server, &app), (0, 0).into());
    let second = super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            size: (6, 6).into(),
            scale: 1.5,
            location: (-10, 7).into(),
            ..configuration((4, 4))
        },
    );
    server.state.outputs.focus(&second);
    let right_window = Native::new(&app);
    let green = scene::solid(&app, (4, 4), 0xff00ff00);
    right_window.map(&mut app, &mut server, &green);
    server.place_window(&right_window.id(&server, &app), (-10, 7).into());
    let mut right = Capturer::new(&mut server);
    let (_right_source, right_session, right_log) = right.session(&mut server);
    let (_left_frame, left_buffer) = left.frame(&mut server, &left_session, &left_log, (4, 4));
    let (_right_frame, right_buffer) = right.frame(&mut server, &right_session, &right_log, (6, 6));
    for (identity, opposite) in [(&first, &second), (&second, &first)] {
        server.state.outputs.focus(opposite);
        let mut sync = SyncPoint::signaled();
        let windows = server.sample_window_captures(identity, renderer, None);
        let mut capture = OutputCapture::prepare(
            &mut server,
            identity,
            renderer,
            Color32F::BLACK,
            windows,
            CursorScene {
                named: None,
                tablets: &[],
                image: None,
            },
            &mut sync,
        )
        .unwrap();
        sync.wait().unwrap();
        capture.gpu_ready();
        assert!(
            capture
                .completed(&mut server, renderer, Duration::from_secs(1))
                .is_none()
        );
    }
    left.client.sync(&mut server);
    right.client.sync(&mut server);
    assert_eq!(
        bytes(&left_buffer),
        [0xffff0000u32; 16]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        bytes(&right_buffer),
        [0xff00ff00u32; 36]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>()
    );
    assert_eq!(left_log.lock().unwrap().ready, 1);
    assert_eq!(right_log.lock().unwrap().ready, 1);
}

#[test]
fn capture_outputs_keep_their_queues_constraints_and_retirement_independent_of_focus() {
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;

    let mut server = server();
    let first = server.output_identity().unwrap();
    let mut left = Capturer::new(&mut server);
    let (_left_source, left_session, left_log) = left.session(&mut server);
    let second_config = OutputConfiguration {
        size: (8, 6).into(),
        scale: 2.,
        location: (8, -2).into(),
        ..configuration((4, 4))
    };
    let second = super::super::output::additional(&mut server, "DP-1", second_config);
    let mut right = Capturer::new(&mut server);
    let (_right_source, right_session, right_log) = right.session(&mut server);
    assert_eq!(left_log.lock().unwrap().sizes, [(4, 4)]);
    assert_eq!(right_log.lock().unwrap().sizes, [(8, 6)]);
    let (left_frame, left_buffer) = left.frame(&mut server, &left_session, &left_log, (4, 4));
    let (right_frame, right_buffer) = right.frame(&mut server, &right_session, &right_log, (8, 6));
    let sample = |server: &mut WaylandServer, output: &_, level| {
        server.update_capture_damage::<SolidColorRenderElement>(
            output,
            &[],
            Color32F::new(level, level, level, 1.),
        );
    };
    sample(&mut server, &first, 0.1);
    sample(&mut server, &second, 0.2);
    let right_request = server.take_output_captures(&second).pop().unwrap();
    assert!(server.take_output_captures(&second).is_empty());
    assert!(server.output_capture_pending(&first));
    let left_request = server.take_output_captures(&first).pop().unwrap();
    assert_eq!(right_request.configuration(), second_config);
    server.state.outputs.focus(&second);
    server
        .complete_output_capture(
            left_request,
            &[0x11; 64],
            Transform::Normal,
            Duration::from_secs(1),
        )
        .unwrap();
    left.client.sync(&mut server);
    assert_eq!(bytes(&left_buffer), [0x11; 64]);
    assert_eq!(bytes(&right_buffer), [0; 192]);
    server.state.outputs.focus(&first);
    server
        .complete_output_capture(
            right_request,
            &[0x22; 192],
            Transform::Normal,
            Duration::from_secs(2),
        )
        .unwrap();
    right.client.sync(&mut server);
    assert_eq!(bytes(&right_buffer), [0x22; 192]);
    left_frame.destroy();
    right_frame.destroy();
    left.client.sync(&mut server);
    right.client.sync(&mut server);

    let (left_frame, left_buffer) = left.frame(&mut server, &left_session, &left_log, (4, 4));
    let (right_frame, _) = right.frame(&mut server, &right_session, &right_log, (8, 6));
    sample(&mut server, &second, 0.3);
    assert!(!server.output_capture_pending(&first));
    let stale = server.take_output_captures(&second).pop().unwrap();
    server.state.configure_output_effective(
        &second,
        OutputConfiguration {
            scale: 1.5,
            ..second_config
        },
    );
    server
        .state
        .configure_output_effective(&second, second_config);
    server
        .complete_output_capture(
            stale,
            &[0x33; 192],
            Transform::Normal,
            Duration::from_secs(3),
        )
        .unwrap();
    right.client.sync(&mut server);
    assert_eq!(
        right_log.lock().unwrap().failed,
        [frame::FailureReason::BufferConstraints]
    );
    assert_eq!(left_log.lock().unwrap().stopped, 0);
    sample(&mut server, &first, 0.4);
    let request = server.take_output_captures(&first).pop().unwrap();
    server
        .complete_output_capture(
            request,
            &[0x44; 64],
            Transform::Normal,
            Duration::from_secs(4),
        )
        .unwrap();
    left.client.sync(&mut server);
    assert_eq!(bytes(&left_buffer), [0x44; 64]);
    left_frame.destroy();
    right_frame.destroy();
    left.client.sync(&mut server);
    right.client.sync(&mut server);

    let (_left_frame, left_buffer) = left.frame(&mut server, &left_session, &left_log, (4, 4));
    let (_right_frame, _) = right.frame(&mut server, &right_session, &right_log, (8, 6));
    server.state.outputs.focus(&second);
    server.remove_output(&server.output_identity().unwrap());
    right.client.sync(&mut server);
    assert_eq!(right_log.lock().unwrap().stopped, 1);
    assert_eq!(left_log.lock().unwrap().stopped, 0);
    sample(&mut server, &first, 0.5);
    let request = server.take_output_captures(&first).pop().unwrap();
    server
        .complete_output_capture(
            request,
            &[0x55; 64],
            Transform::Normal,
            Duration::from_secs(5),
        )
        .unwrap();
    left.client.sync(&mut server);
    assert_eq!(bytes(&left_buffer), [0x55; 64]);
    assert_eq!(left_log.lock().unwrap().ready, 3);
    assert_eq!(right_log.lock().unwrap().ready, 1);
}
