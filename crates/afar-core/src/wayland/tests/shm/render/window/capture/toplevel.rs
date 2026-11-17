use super::*;
use crate::wayland::tests::foreign_toplevel::Watcher;

#[test]
fn window_capture_uses_its_assigned_output_instead_of_the_operation_target() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            size: (12, 8).into(),
            scale: 2.,
            location: (8, 0).into(),
            ..configuration((4, 4))
        },
    );
    server.state.outputs.focus(&second);
    let (_app, _window, _image, _) = window(&mut server, (4, 3));
    server.state.outputs.focus(&first);
    let mut peer = Capturer::new(&mut server);
    let (_source, session, log) = window_session(&mut peer, &mut server);
    assert_eq!(log.lock().unwrap().sizes, [(8, 6)]);
    let (_frame, buffer) = peer.frame(&mut server, &session, &log, (8, 6));
    assert!(server.take_output_captures(&first).is_empty());
    server
        .set_output_scale(
            "afar-nested-0",
            crate::wayland::OutputScale::new(1.5).unwrap(),
        )
        .unwrap();
    let request = server.take_output_captures(&second).pop().unwrap();
    assert_eq!(request.configuration().scale, 2.);
    server
        .complete_output_capture(
            request,
            &[0x77; 8 * 6 * 4],
            Transform::Normal,
            Duration::from_secs(1),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), [0x77; 8 * 6 * 4]);
    assert_eq!(log.lock().unwrap().sizes, [(8, 6)]);
    assert_eq!(log.lock().unwrap().ready, 1);
}

fn window(
    server: &mut WaylandServer,
    size: (i32, i32),
) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut app = TestClient::connect(server);
    let window = Native::new(&app);
    let image = app.buffer(size.0, size.1, wl_shm::Format::Argb8888);
    window.map(&mut app, server, &image);
    let id = window.id(server, &app);
    server.place_window(&id, (0, 0).into());
    (app, window, image, id)
}

fn window_session(
    peer: &mut Capturer,
    server: &mut WaylandServer,
) -> (
    source::ExtImageCaptureSourceV1,
    session::ExtImageCopyCaptureSessionV1,
    Log,
) {
    let handles = Watcher::bind(&peer.client);
    peer.client.sync(server);
    peer.client.sync(server);
    let handle = handles.lock().unwrap().handles[0].clone();
    let globals = peer.globals.lock().unwrap();
    let source =
        globals
            .toplevel
            .as_ref()
            .unwrap()
            .create_source(&handle, &peer.client.queue.handle(), ());
    let log = Log::default();
    let session = globals.manager.as_ref().unwrap().create_session(
        &source,
        manager::Options::empty(),
        &peer.client.queue.handle(),
        log.clone(),
    );
    drop(globals);
    peer.client.sync(server);
    (source, session, log)
}

#[test]
fn window_capture_follows_committed_geometry_and_fractional_scale_independently_of_placement_and_minimization()
 {
    let mut server = server();
    let (mut app, window, _image, id) = window(&mut server, (8, 6));
    window.xdg.set_window_geometry(1, 2, 4, 2);
    window.surface.commit();
    app.sync(&mut server);
    let mut config = configuration((12, 9));
    config.scale = 1.5;
    server.configure_output(&server.output_identity().unwrap(), config);
    let mut peer = Capturer::new(&mut server);
    let (_source, session, log) = window_session(&mut peer, &mut server);
    assert_eq!(log.lock().unwrap().sizes, [(6, 3)]);
    let (_frame, buffer) = peer.frame(&mut server, &session, &log, (6, 3));
    server.place_window(&id, (100, 200).into());
    assert!(server.set_window_minimized(&id, true));
    peer.client.sync(&mut server);
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    assert_eq!(request.window().unwrap().id(), &id);
    assert_eq!(request.configuration().location, (1, 2).into());
    server
        .complete_output_capture(
            request,
            &[0x24; 72],
            Transform::Normal,
            Duration::from_secs(10),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), [0x24; 72]);
    assert_eq!(log.lock().unwrap().ready, 1);
}

#[test]
fn window_resize_updates_only_its_constraints_and_rejects_old_pending_and_inflight_buffers() {
    for inflight in [false, true] {
        let mut server = server();
        let (mut app, window, _image, _) = window(&mut server, (6, 4));
        let mut peer = Capturer::new(&mut server);
        let (_source, session, log) = window_session(&mut peer, &mut server);
        let (old, buffer) = peer.frame(&mut server, &session, &log, (6, 4));
        let request = inflight.then(|| {
            server
                .output_identity()
                .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
                .pop()
                .unwrap()
        });
        let (_output_source, output_session, output_log) = peer.session(&mut server);
        let (_output_frame, _) = peer.frame(&mut server, &output_session, &output_log, (4, 4));
        let next = app.buffer(8, 5, wl_shm::Format::Argb8888);
        next.attach(&window.surface);
        window.surface.commit();
        app.sync(&mut server);
        if let Some(request) = request {
            server
                .complete_output_capture(
                    request,
                    &[0x24; 96],
                    Transform::Normal,
                    Duration::from_secs(10),
                )
                .unwrap();
        }
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0; 96]);
        assert_eq!(
            log.lock().unwrap().failed,
            [frame::FailureReason::BufferConstraints]
        );
        assert_eq!(log.lock().unwrap().sizes, [(6, 4), (8, 5)]);
        assert_eq!(output_log.lock().unwrap().sizes, [(4, 4)]);
        let output = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        assert!(output.window().is_none());
        server
            .complete_output_capture(
                output,
                &[0x42; 64],
                Transform::Normal,
                Duration::from_secs(10),
            )
            .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(output_log.lock().unwrap().ready, 1);
        old.destroy();
        peer.client.sync(&mut server);
        let (_frame, buffer) = peer.frame(&mut server, &session, &log, (8, 5));
        let request = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        server
            .complete_output_capture(
                request,
                &[0x24; 160],
                Transform::Normal,
                Duration::from_secs(11),
            )
            .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0x24; 160]);
        assert_eq!(log.lock().unwrap().ready, 1);
    }
}

#[test]
fn a_captured_mapped_lifetime_cannot_resume_after_unmap_remap_or_disconnect_even_when_parents_are_destroyed()
 {
    for disconnect in [false, true] {
        let mut server = server();
        let (mut app, window, image, _) = window(&mut server, (6, 4));
        let mut peer = Capturer::new(&mut server);
        let (source, session, log) = window_session(&mut peer, &mut server);
        let (_frame, buffer) = peer.frame(&mut server, &session, &log, (6, 4));
        let request = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        source.destroy();
        session.destroy();
        peer.client.sync(&mut server);
        if disconnect {
            app.disconnect(&mut server);
        } else {
            window.surface.attach(None, 0, 0);
            window.surface.commit();
            app.sync(&mut server);
            window.map(&mut app, &mut server, &image);
        }
        server
            .complete_output_capture(
                request,
                &[0x24; 96],
                Transform::Normal,
                Duration::from_secs(10),
            )
            .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0; 96]);
        assert_eq!(log.lock().unwrap().ready, 0);
        assert_eq!(log.lock().unwrap().failed, [frame::FailureReason::Stopped]);
    }
}

#[test]
fn lock_revokes_window_frames_even_after_unlock_and_parent_resource_destruction() {
    let mut server = server();
    server.enable_session_lock();
    let (_app, _window, _image, _) = window(&mut server, (6, 4));
    let mut peer = Capturer::new(&mut server);
    let (source, session, log) = window_session(&mut peer, &mut server);
    let (_frame, buffer) = peer.frame(&mut server, &session, &log, (6, 4));
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    source.destroy();
    session.destroy();
    peer.client.sync(&mut server);
    let mut locker = session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    locker.unlock(&mut server);
    server
        .complete_output_capture(
            request,
            &[0x24; 96],
            Transform::Normal,
            Duration::from_secs(10),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), [0; 96]);
    assert_eq!(log.lock().unwrap().ready, 0);
    assert_eq!(log.lock().unwrap().failed, [frame::FailureReason::Stopped]);
}
