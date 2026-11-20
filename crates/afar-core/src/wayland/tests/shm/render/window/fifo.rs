use super::*;

fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 4).into(),
        refresh_millihertz: 60_000,
        scale: 1.,
        location: (0, 0).into(),
    }
}

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_presentation(rustix::time::ClockId::Monotonic);
    server.publish_output(OutputDescription::nested(), configuration());
    server
}

fn fifo(client: &TestClient, surface: &wl_surface::WlSurface) -> wp_fifo_v1::WpFifoV1 {
    client
        .probe
        .fifo
        .as_ref()
        .unwrap()
        .get_fifo(surface, &client.queue.handle(), ())
}

fn app(client: &mut TestClient, server: &mut WaylandServer) -> (Native, WindowId, TestBuffer) {
    let native = Native::new(client);
    let image = scene::solid(client, (4, 2), 0xffff0000);
    native.map(client, server, &image);
    let id = native.id(server, client);
    server.place_window(&id, (0, 0).into());
    (native, id, image)
}

fn capture(server: &WaylandServer, canvas: &mut scene::Canvas) -> crate::wayland::SceneFifo {
    canvas.render(server);
    server
        .output_identity()
        .and_then(|identity| server.capture_scene_fifo(&identity))
        .expect("the scene has a pending FIFO condition")
}

#[test]
fn fifo_frames_release_only_their_own_conditions_and_destroying_objects_does_not_bypass_waits() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (native, id, red) = app(&mut client, &mut server);
    let fifo = fifo(&client, &native.surface);
    let green = scene::solid(&client, (4, 2), 0xff00ff00);
    let blue = scene::solid(&client, (4, 2), 0xff0000ff);
    fifo.set_barrier();
    native.surface.commit();
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    let first = capture(&server, &mut canvas);
    let overlapping = capture(&server, &mut canvas);
    fifo.wait_barrier();
    fifo.set_barrier();
    green.attach(&native.surface);
    native.surface.commit();
    fifo.wait_barrier();
    blue.attach(&native.surface);
    native.surface.commit();
    fifo.destroy();
    client.probe.fifo.take().unwrap().destroy();
    client.sync(&mut server);
    assert_eq!(
        server
            .surface_content(&id.surface)
            .unwrap()
            .buffer
            .id()
            .protocol_id(),
        red.proxy.id().protocol_id()
    );

    server.present_scene_fifo(first);
    client.sync(&mut server);
    let (pixels, _) = canvas.draw(&server);
    assert_eq!(pixels[0], 0xff00ff00);
    let second = capture(&server, &mut canvas);
    server.present_scene_fifo(overlapping);
    client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server).0[0],
        0xff00ff00,
        "an old completion released the next FIFO condition"
    );
    server.present_scene_fifo(second);
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    assert!(
        server
            .output_identity()
            .and_then(|identity| server.capture_scene_fifo(&identity))
            .is_none()
    );
}

#[test]
fn a_discarded_or_reconfigured_frame_does_not_release_the_pending_condition() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (native, _id, _red) = app(&mut client, &mut server);
    let fifo = fifo(&client, &native.surface);
    let green = scene::solid(&client, (4, 2), 0xff00ff00);
    fifo.set_barrier();
    native.surface.commit();
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    let abandoned = capture(&server, &mut canvas);
    let stale = capture(&server, &mut canvas);
    fifo.wait_barrier();
    green.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    drop(abandoned);
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xffff0000);
    server.configure_output(
        &server.output_identity().unwrap(),
        OutputConfiguration {
            size: (10, 4).into(),
            ..configuration()
        },
    );
    let mut canvas = scene::Canvas::new((10, 4), (0, 0), 1.);
    server.present_scene_fifo(stale);
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xffff0000);
    let fresh = capture(&server, &mut canvas);
    server.present_scene_fifo(fresh);
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
}

#[test]
fn unavailable_and_hidden_surfaces_do_not_stall_their_fifo_queues() {
    for reason in 0..6 {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let (native, id, _red) = app(&mut client, &mut server);
        let fifo = fifo(&client, &native.surface);
        let green = scene::solid(&client, (4, 2), 0xff00ff00);
        fifo.set_barrier();
        native.surface.commit();
        fifo.wait_barrier();
        fifo.set_barrier();
        green.attach(&native.surface);
        native.surface.commit();
        fifo.wait_barrier();
        native.surface.commit();
        client.sync(&mut server);
        match reason {
            0 => server.set_rendering_active(false),
            1 => server.fail_output_power(&server.output_identity().unwrap(), false),
            2 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            3 => {
                server.set_window_minimized(&id, true);
            }
            4 => {
                server.enable_session_lock();
                let mut locker = session_lock::Locker::new(&mut server);
                locker.map(&mut server);
                locker.confirm(&mut server);
            }
            5 => {
                native.destroy();
            }
            _ => unreachable!(),
        }
        client.sync(&mut server);
        if reason == 5 {
            assert!(server.window(&id).is_none());
        } else {
            let mut renderer = PixmanRenderer::new().unwrap();
            let element = import(&server, &id.surface, &mut renderer);
            assert_eq!(
                render_pixels(&mut renderer, &element),
                [0xff00ff00; 8],
                "reason {reason}"
            );
        }
        assert!(
            server
                .output_identity()
                .and_then(|identity| server.capture_scene_fifo(&identity))
                .is_none()
        );
    }
}

#[test]
fn sync_subsurfaces_ignore_fifo_waits_and_switching_from_desync_unblocks_cached_parent_commits() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, _id, _red) = app(&mut client, &mut server);
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent.surface);
    let fifo = fifo(&client, &child);
    let green = scene::solid(&client, (2, 1), 0xff00ff00);
    let blue = scene::solid(&client, (3, 1), 0xff0000ff);
    fifo.set_barrier();
    green.attach(&child);
    child.commit();
    fifo.wait_barrier();
    blue.attach(&child);
    child.commit();
    parent.surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &child).id();
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (3, 1).into());
    let last = scene::solid(&client, (4, 1), 0xffffffff);
    role.set_desync();
    fifo.set_barrier();
    child.commit();
    client.sync(&mut server);
    fifo.wait_barrier();
    fifo.set_barrier();
    green.attach(&child);
    child.commit();
    fifo.wait_barrier();
    last.attach(&child);
    child.commit();
    role.set_sync();
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (4, 1).into());
    assert!(
        server
            .output_identity()
            .and_then(|identity| server.capture_scene_fifo(&identity))
            .is_none()
    );
}

#[test]
fn destroying_a_blocked_child_releases_queued_buffers_while_its_parent_stays_usable() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, parent_id, _red) = app(&mut client, &mut server);
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent.surface);
    role.set_desync();
    let fifo = fifo(&client, &child);
    let green = scene::solid(&client, (2, 1), 0xff00ff00);
    let blue = scene::solid(&client, (3, 1), 0xff0000ff);
    green.attach(&child);
    fifo.set_barrier();
    child.commit();
    client.sync(&mut server);
    fifo.wait_barrier();
    fifo.set_barrier();
    blue.attach(&child);
    child.commit();
    fifo.wait_barrier();
    child.commit();
    role.set_sync();
    blue.attach(&parent.surface);
    parent.surface.commit();
    client.sync(&mut server);
    let child_id = client.server_surface(&server, &child).id();
    child.destroy();
    green.proxy.destroy();
    blue.proxy.destroy();
    client.sync(&mut server);
    assert!(server.surface(&child_id).is_none());
    assert_eq!(
        server.surface_content(&parent_id.surface).unwrap().view.dst,
        (3, 1).into()
    );
    wait_for_pool_cleanup(&green.file);
    // The parent still uses blue; detach it before checking its pool lifetime.
    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    client.sync(&mut server);
    wait_for_pool_cleanup(&blue.file);
}

#[test]
fn fifo_state_retires_on_disconnect_and_explicit_server_shutdown() {
    for shutdown in [false, true] {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let (native, _id, image) = app(&mut client, &mut server);
        let fifo = fifo(&client, &native.surface);
        fifo.set_barrier();
        native.surface.commit();
        fifo.wait_barrier();
        image.attach(&native.surface);
        native.surface.commit();
        client.sync(&mut server);
        if shutdown {
            server.shutdown().unwrap();
        } else {
            client.disconnect(&mut server);
        }
        assert!(client.data.upgrade().is_none());
        assert!(
            server
                .output_identity()
                .and_then(|identity| server.capture_scene_fifo(&identity))
                .is_none()
        );
    }
}

#[test]
fn a_delayed_desync_commit_still_wakes_output_after_the_parent_was_rendered_in_sync_mode() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, _parent_id, _red) = app(&mut client, &mut server);
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent.surface);
    role.set_desync();
    let green = scene::solid(&client, (2, 1), 0xff00ff00);
    let blue = scene::solid(&client, (4, 1), 0xff0000ff);
    green.attach(&child);
    child.commit();
    client.sync(&mut server);
    let fifo = fifo(&client, &child);
    let timer =
        client
            .probe
            .commit_timing
            .as_ref()
            .unwrap()
            .get_timer(&child, &client.queue.handle(), ());
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let deadline =
        Duration::new(now.tv_sec as u64, now.tv_nsec as u32) + Duration::from_millis(200);
    timer.set_timestamp(
        (deadline.as_secs() >> 32) as u32,
        deadline.as_secs() as u32,
        deadline.subsec_nanos(),
    );
    fifo.set_barrier();
    blue.attach(&child);
    child.commit();
    role.set_sync();
    parent.surface.commit();
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[0], 0xff00ff00);
    assert!(server.take_output_update());
    assert_eq!(
        poll(
            &mut [PollFd::new(
                &server.state.commit_timing.timer,
                PollFlags::IN
            )],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    server.dispatch().unwrap();
    assert!(
        server.take_output_update(),
        "an applied synchronized update did not wake the output"
    );
    assert_eq!(canvas.draw(&server).0[0], 0xff0000ff);
    assert!(
        server
            .output_identity()
            .and_then(|identity| server.capture_scene_fifo(&identity))
            .is_none()
    );
}

#[test]
fn fifo_protocol_errors_name_the_correct_object_and_isolate_the_sender() {
    for case in 0..3 {
        let mut server = server();
        let mut healthy = TestClient::connect(&mut server);
        let mut client = TestClient::connect(&mut server);
        let surface = client.create_surface();
        let fifo = fifo(&client, &surface);
        client.sync(&mut server);
        let interface = match case {
            0 => {
                let _duplicate = self::fifo(&client, &surface);
                "wp_fifo_manager_v1"
            }
            1 => {
                surface.destroy();
                fifo.set_barrier();
                "wp_fifo_v1"
            }
            2 => {
                surface.destroy();
                fifo.wait_barrier();
                "wp_fifo_v1"
            }
            _ => unreachable!(),
        };
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        let read = client.queue.prepare_read().unwrap();
        let fd = read.connection_fd();
        assert_eq!(
            poll(
                &mut [PollFd::new(&fd, PollFlags::IN)],
                Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
            )
            .unwrap(),
            1
        );
        assert!(read.read().is_err());
        let error = client.connection.protocol_error().unwrap();
        assert_eq!(
            (error.object_interface.as_str(), error.code),
            (interface, 0)
        );
        assert!(client.data.upgrade().is_none());
        let survivor = healthy.create_surface();
        survivor.commit();
        healthy.sync(&mut server);
        assert!(healthy.server_surface(&server, &survivor).is_alive());
    }
    let mut nested = WaylandServer::new().unwrap();
    let client = TestClient::connect(&mut nested);
    assert!(client.probe.fifo.is_none());
}

#[test]
fn two_outputs_release_only_their_own_fifo_and_reconfiguration_retires_old_cycles() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            location: (8, 0).into(),
            ..configuration()
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (left, _, _red) = app(&mut client, &mut server);
    server.state.outputs.focus(&second);
    let (right, right_id, _right_red) = app(&mut client, &mut server);
    server.place_window(&right_id, (8, 0).into());
    let left_fifo = fifo(&client, &left.surface);
    let right_fifo = fifo(&client, &right.surface);
    for (surface, fifo) in [(&left.surface, &left_fifo), (&right.surface, &right_fifo)] {
        fifo.set_barrier();
        surface.commit();
    }
    client.sync(&mut server);
    let first_frame = server.capture_scene_fifo(&first).unwrap();
    server.state.outputs.focus(&first);
    let second_frame = server.capture_scene_fifo(&second).unwrap();
    let green = scene::solid(&client, (4, 2), 0xff00ff00);
    for (surface, fifo) in [(&left.surface, &left_fifo), (&right.surface, &right_fifo)] {
        fifo.wait_barrier();
        green.attach(surface);
        surface.commit();
    }
    client.sync(&mut server);
    let mut left_canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    let mut right_canvas = scene::Canvas::new((8, 4), (8, 0), 1.);
    server.present_scene_fifo(second_frame);
    client.sync(&mut server);
    assert_eq!(right_canvas.draw(&server).0[0], 0xff00ff00);
    assert_eq!(left_canvas.draw(&server).0[0], 0xffff0000);

    server.state.configure_output_effective(
        &first,
        OutputConfiguration {
            size: (10, 4).into(),
            ..configuration()
        },
    );
    server
        .state
        .configure_output_effective(&first, configuration());
    server.present_scene_fifo(first_frame);
    client.sync(&mut server);
    assert_eq!(left_canvas.draw(&server).0[0], 0xffff0000);
    let fresh = server.capture_scene_fifo(&first).unwrap();
    server.present_scene_fifo(fresh);
    client.sync(&mut server);
    assert_eq!(left_canvas.draw(&server).0[0], 0xff00ff00);
}
