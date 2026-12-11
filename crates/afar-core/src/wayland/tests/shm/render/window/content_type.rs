use super::*;

fn hint(
    client: &TestClient,
    surface: &wl_surface::WlSurface,
) -> wp_content_type_v1::WpContentTypeV1 {
    client
        .probe
        .content_type
        .as_ref()
        .unwrap()
        .get_surface_content_type(surface, &client.queue.handle(), ())
}

fn snapshot(
    server: &WaylandServer,
    client: &TestClient,
    surface: &wl_surface::WlSurface,
) -> SurfaceContent {
    server
        .surface_content(&client.server_surface(server, surface).id())
        .unwrap()
}

#[test]
fn content_type_is_committed_with_pixels_and_retained_snapshots_keep_their_hint() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = scene::solid(&client, (2, 1), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    let original = snapshot(&server, &client, &native.surface);
    let hint = hint(&client, &native.surface);
    let mut canvas = scene::Canvas::new((2, 1), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 2]);
    server.take_output_update();
    let mut previous = ContentType::None;
    for (requested, expected) in [
        (wp_content_type_v1::Type::Photo, ContentType::Photo),
        (wp_content_type_v1::Type::Video, ContentType::Video),
        (wp_content_type_v1::Type::Game, ContentType::Game),
    ] {
        hint.set_content_type(requested);
        client.sync(&mut server);
        assert_eq!(
            snapshot(&server, &client, &native.surface).content_type,
            previous
        );
        assert!(
            !server.take_output_update(),
            "pending hints must not wake the output"
        );
        native.surface.commit();
        client.sync(&mut server);
        assert_eq!(
            snapshot(&server, &client, &native.surface).content_type,
            expected
        );
        assert!(
            server.take_output_update(),
            "hint-only commits must reach the backend"
        );
        assert_eq!(canvas.draw(&server).0, [0xffff0000; 2]);
        previous = expected;
    }
    assert_eq!(original.content_type, ContentType::None);
    let game = snapshot(&server, &client, &native.surface);
    let blue = scene::solid(&client, (2, 1), 0xff0000ff);
    hint.set_content_type(wp_content_type_v1::Type::Video);
    blue.attach(&native.surface);
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &native.surface).content_type,
        ContentType::Game
    );
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 2]);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &native.surface).content_type,
        ContentType::Video
    );
    assert_eq!(canvas.draw(&server).0, [0xff0000ff; 2]);
    assert_eq!(game.content_type, ContentType::Game);
}

#[test]
fn synchronized_content_types_wait_for_the_parent_and_desynchronized_children_commit_independently()
{
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = Native::new(&client);
    let red = scene::solid(&client, (2, 1), 0xffff0000);
    parent.map(&mut client, &mut server, &red);
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent.surface);
    let green = scene::solid(&client, (1, 1), 0xff00ff00);
    let parent_hint = hint(&client, &parent.surface);
    let child_hint = hint(&client, &child);
    parent_hint.set_content_type(wp_content_type_v1::Type::Photo);
    child_hint.set_content_type(wp_content_type_v1::Type::Game);
    green.attach(&child);
    child.commit();
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &parent.surface).content_type,
        ContentType::Photo
    );
    let retained = snapshot(&server, &client, &child);
    assert_eq!(retained.content_type, ContentType::Game);
    child_hint.set_content_type(wp_content_type_v1::Type::Video);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &child).content_type,
        ContentType::Game
    );
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &child).content_type,
        ContentType::Video
    );
    assert_eq!(
        snapshot(&server, &client, &parent.surface).content_type,
        ContentType::Photo
    );
    child_hint.destroy();
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &child).content_type,
        ContentType::Video
    );
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &child).content_type,
        ContentType::None
    );
    role.set_desync();
    let replacement = hint(&client, &child);
    replacement.set_content_type(wp_content_type_v1::Type::Photo);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &child).content_type,
        ContentType::Photo
    );
    assert_eq!(retained.content_type, ContentType::Game);
}

#[test]
fn destroying_and_recreating_content_types_obeys_surface_lifetime_and_commit_order() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = scene::solid(&client, (2, 1), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    let hint = hint(&client, &native.surface);
    hint.set_content_type(wp_content_type_v1::Type::Game);
    native.surface.commit();
    client.sync(&mut server);
    hint.destroy();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &native.surface).content_type,
        ContentType::Game
    );
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        snapshot(&server, &client, &native.surface).content_type,
        ContentType::None
    );
    let replacement = self::hint(&client, &native.surface);
    replacement.set_content_type(wp_content_type_v1::Type::Video);
    native.surface.commit();
    client.sync(&mut server);
    replacement.destroy();
    let last = self::hint(&client, &native.surface);
    last.set_content_type(wp_content_type_v1::Type::Photo);
    client.probe.content_type.take().unwrap().destroy();
    native.surface.commit();
    client.sync(&mut server);
    let retained = snapshot(&server, &client, &native.surface);
    assert_eq!(retained.content_type, ContentType::Photo);
    let id = native.id(&server, &client);
    native.destroy();
    client.sync(&mut server);
    assert!(server.surface_content(&id.surface).is_none());
    last.set_content_type(wp_content_type_v1::Type::Game);
    let fresh = Native::new(&client);
    fresh.map(&mut client, &mut server, &red);
    assert_eq!(
        snapshot(&server, &client, &fresh.surface).content_type,
        ContentType::None
    );
    last.destroy();
    client.sync(&mut server);
    assert_eq!(retained.content_type, ContentType::Photo);
    client.disconnect(&mut server);
    assert!(server.surfaces().next().is_none());
    assert!(client.data.upgrade().is_none());
}

#[test]
fn duplicate_content_type_objects_disconnect_only_the_offending_client() {
    let mut server = WaylandServer::new().unwrap();
    let mut good = TestClient::connect(&mut server);
    let native = Native::new(&good);
    let red = scene::solid(&good, (2, 1), 0xffff0000);
    native.map(&mut good, &mut server, &red);
    let good_hint = hint(&good, &native.surface);
    good_hint.set_content_type(wp_content_type_v1::Type::Video);
    native.surface.commit();
    good.sync(&mut server);
    let bad = TestClient::connect(&mut server);
    let surface = bad.create_surface();
    let _hint = hint(&bad, &surface);
    let _duplicate = hint(&bad, &surface);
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
    assert_eq!(error.object_interface, "wp_content_type_manager_v1");
    assert_eq!(
        error.code,
        wp_content_type_manager_v1::Error::AlreadyConstructed as u32
    );
    assert!(bad.data.upgrade().is_none());
    good_hint.set_content_type(wp_content_type_v1::Type::Game);
    native.surface.commit();
    good.sync(&mut server);
    assert_eq!(
        snapshot(&server, &good, &native.surface).content_type,
        ContentType::Game
    );
}

#[test]
fn output_content_type_tracks_foreground_fullscreen_root_and_subsurface_hints() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: Transform::Normal,
            size: (80, 60).into(),
            location: (0, 0).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = scene::solid(&client, (80, 60), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());

    let root_hint = hint(&client, &native.surface);
    root_hint.set_content_type(wp_content_type_v1::Type::Game);
    native.surface.commit();
    client.sync(&mut server);

    // Non-fullscreen window must not flip connector content type.
    assert_eq!(server.output_content_type(&output), ContentType::None);

    // Entering fullscreen exposes the root surface's Game hint.
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.output_content_type(&output), ContentType::Game);

    // When root surface has None, a child subsurface's Video hint is exposed.
    root_hint.set_content_type(wp_content_type_v1::Type::None);
    let child = client.create_surface();
    let _sub = client
        .probe
        .subcompositor
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &native.surface, &client.queue.handle(), ());
    let child_hint = hint(&client, &child);
    child_hint.set_content_type(wp_content_type_v1::Type::Video);
    child.attach(Some(&red.proxy), 0, 0);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.output_content_type(&output), ContentType::Video);

    // Exiting fullscreen reverts connector content type to None.
    native.top.unset_fullscreen();
    client.sync(&mut server);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.output_content_type(&output), ContentType::None);
}
