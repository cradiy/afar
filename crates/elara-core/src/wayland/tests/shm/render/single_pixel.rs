use super::*;

#[test]
fn single_pixel_content_scales_blends_and_outlives_its_factory_and_protocol_buffer() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let surface = client.create_surface();
    let q = client.queue.handle();
    let viewport = client
        .probe
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&surface, &q, ());
    let manager = client.probe.single_pixel.take().unwrap();
    let red =
        manager.create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &q, Arc::new(AtomicUsize::new(0)));
    let translucent = manager.create_u32_rgba_buffer(
        0,
        0x80808080,
        0,
        0x80808080,
        &q,
        Arc::new(AtomicUsize::new(0)),
    );
    manager.destroy();
    viewport.set_destination(3, 2);
    surface.attach(Some(&red), 0, 0);
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let original = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &original), [0xffff0000; 6]);

    viewport.set_destination(2, 4);
    surface.attach(Some(&translucent), 0, 0);
    surface.damage_buffer(0, 0, 1, 1);
    client.sync(&mut server);
    let pending = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &pending), [0xffff0000; 6]);
    surface.commit();
    client.sync(&mut server);
    let changed = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &changed), [0xff7fff7f; 8]);
    assert_eq!(render_pixels(&mut renderer, &original), [0xffff0000; 6]);

    red.destroy();
    translucent.destroy();
    surface.destroy();
    viewport.destroy();
    client.sync(&mut server);
    assert!(server.surface(&id).is_none());
    assert_eq!(render_pixels(&mut renderer, &changed), [0xff7fff7f; 8]);
    assert_eq!(render_pixels(&mut renderer, &original), [0xffff0000; 6]);
}

#[test]
fn one_single_pixel_buffer_can_be_reused_without_changing_other_surface_content() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let a = client.create_surface();
    let b = client.create_surface();
    let q = client.queue.handle();
    let releases = Arc::new(AtomicUsize::new(0));
    let buffer = client
        .probe
        .single_pixel
        .as_ref()
        .unwrap()
        .create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &q, releases.clone());
    a.attach(Some(&buffer), 0, 0);
    a.commit();
    b.attach(Some(&buffer), 0, 0);
    b.commit();
    client.sync(&mut server);
    let a_id = client.server_surface(&server, &a).id();
    let b_id = client.server_surface(&server, &b).id();
    let first = import(&server, &a_id, &mut renderer);
    let second = import(&server, &b_id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &first), [0xff0000ff]);
    assert_eq!(render_pixels(&mut renderer, &second), [0xff0000ff]);
    a.attach(None, 0, 0);
    a.commit();
    client.sync(&mut server);
    drop(first);
    let retained = import(&server, &b_id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &retained), [0xff0000ff]);
    b.attach(None, 0, 0);
    b.commit();
    client.sync(&mut server);
    drop(second);
    drop(retained);
    client.sync(&mut server);
    assert!(releases.load(Ordering::Relaxed) > 0);
    a.attach(Some(&buffer), 0, 0);
    a.commit();
    client.sync(&mut server);
    let reused = import(&server, &a_id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &reused), [0xff0000ff]);
}
