use super::*;

fn modifier(
    client: &TestClient,
    surface: &wl_surface::WlSurface,
) -> wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1 {
    client
        .probe
        .alpha_modifier
        .as_ref()
        .unwrap()
        .get_surface(surface, &client.queue.handle(), ())
}

#[test]
fn alpha_only_commits_redraw_and_preserve_input_regions_and_old_snapshots() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = scene::solid(&client, (2, 1), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    let hint = modifier(&client, &native.surface);
    let mut renderer = PixmanRenderer::new().unwrap();
    let original = import(&server, &id.surface, &mut renderer);
    let mut canvas = scene::Canvas::new((2, 1), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server), (vec![0xffff0000; 2], true));
    assert!(!canvas.draw(&server).1);
    server.take_output_update();

    hint.set_multiplier(0x80808080);
    client.sync(&mut server);
    assert!(!server.take_output_update());
    assert!(!canvas.draw(&server).1, "pending alpha changed the scene");
    native.surface.commit();
    client.sync(&mut server);
    assert!(
        server.take_output_update(),
        "alpha-only commit did not wake output work"
    );
    assert_eq!(canvas.draw(&server), (vec![0xff800000; 2], true));
    assert!(!canvas.draw(&server).1);
    hint.set_multiplier(0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server), (vec![0xff000000; 2], true));
    assert_eq!(server.window_under((0.5, 0.5).into()).unwrap().window, id);
    server.activate_window(&id);
    assert_eq!(server.keyboard_focus(), Some(&id));
    assert_eq!(render_pixels(&mut renderer, &original), [0xffff0000; 2]);

    // Destroy queues the default multiplier; it must not change current pixels.
    hint.destroy();
    client.sync(&mut server);
    assert!(!canvas.draw(&server).1);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server), (vec![0xffff0000; 2], true));
    let replacement = modifier(&client, &native.surface);
    replacement.set_multiplier(0);
    client.probe.alpha_modifier.take().unwrap().destroy();
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server), (vec![0xff000000; 2], true));
}

#[test]
fn alpha_multiplies_pixel_alpha_and_synchronized_children_keep_independent_state() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = scene::solid(&client, (2, 1), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    let child = client.create_surface();
    let _role = client.subsurface(&child, &native.surface);
    let green = client.buffer(1, 1, wl_shm::Format::Argb8888);
    write_pixels(&green.file, 0, &[0x80008000]);
    let parent_alpha = modifier(&client, &native.surface);
    let child_alpha = modifier(&client, &child);
    parent_alpha.set_multiplier(0);
    green.attach(&child);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((2, 1), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0, [0xff008000, 0xff000000]);

    child_alpha.set_multiplier(0x80808080);
    child.commit();
    client.sync(&mut server);
    assert!(
        !canvas.draw(&server).1,
        "synchronized alpha escaped its parent transaction"
    );
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server), (vec![0xff004000, 0xff000000], true));
    child_alpha.destroy();
    child.commit();
    client.sync(&mut server);
    assert!(!canvas.draw(&server).1);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server), (vec![0xff008000, 0xff000000], true));
}

#[test]
fn invalid_alpha_objects_disconnect_only_the_offending_client() {
    for missing_surface in [false, true] {
        let mut server = WaylandServer::new().unwrap();
        let mut good = TestClient::connect(&mut server);
        let bad = TestClient::connect(&mut server);
        let surface = bad.create_surface();
        let alpha = modifier(&bad, &surface);
        if missing_surface {
            surface.destroy();
            alpha.set_multiplier(0);
        } else {
            let _duplicate = modifier(&bad, &surface);
        }
        bad.connection.flush().unwrap();
        server.dispatch().unwrap();
        let read = bad.queue.prepare_read().unwrap();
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
        let error = bad.connection.protocol_error().unwrap();
        assert_eq!(
            (error.object_interface.as_str(), error.code),
            (
                if missing_surface {
                    "wp_alpha_modifier_surface_v1"
                } else {
                    "wp_alpha_modifier_v1"
                },
                0
            )
        );
        assert!(bad.data.upgrade().is_none());
        let survivor = good.create_surface();
        survivor.commit();
        good.sync(&mut server);
        assert_eq!(server.surfaces().count(), 1);
    }
}
