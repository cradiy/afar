use super::*;

#[test]
fn captured_frame_excludes_later_commits_even_when_the_next_frame_has_no_damage() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let surface = client.create_surface();
    buffer(&client, 1).attach(&surface);
    client.request_frame(&surface, 1, &events);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    let first = server.capture_frame_callbacks(&id, &visible);

    // Dispatch another committed callback while the earlier frame is retained.
    client.request_frame(&surface, 2, &events);
    surface.commit();
    client.request_frame(&surface, 3, &events);
    client.sync(&mut server);
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(
        server.send_frame_callbacks(first, Duration::from_millis(1)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 1)]);

    let (visible, repainted) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert!(!repainted);
    let second = server.capture_frame_callbacks(&id, &visible);
    surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.send_frame_callbacks(second, Duration::from_millis(2)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 1), (2, 2)]);

    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(3)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 1), (2, 2), (3, 3)]);
}

#[test]
fn cancelling_a_snapshot_preserves_requests_and_consumed_boundaries_never_match_new_requests() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let surface = client.create_surface();
    buffer(&client, 1).attach(&surface);
    let first = client.request_frame(&surface, 1, &events);
    let callback_protocol_id = first.id().protocol_id();
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    drop(server.capture_frame_callbacks(&id, &visible));
    let stale = server.capture_frame_callbacks(&id, &visible);
    let current = server.capture_frame_callbacks(&id, &visible);
    assert_eq!(
        server.send_frame_callbacks(current, Duration::from_millis(1)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 1)]);

    let next: Vec<_> = (2..10)
        .map(|sequence| client.request_frame(&surface, sequence, &events))
        .collect();
    surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.send_frame_callbacks(stale, Duration::from_millis(2)),
        0
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 1)]);
    let reused = next
        .iter()
        .find(|callback| callback.id().protocol_id() == callback_protocol_id)
        .expect("the workload must exercise callback object-ID reuse");
    let next_id = client.callback_id(&server, reused);
    assert!(
        server
            .display
            .handle()
            .backend_handle()
            .object_info(next_id)
            .is_ok()
    );
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(3)),
        8
    );
    client.sync(&mut server);
    let expected: Vec<_> = std::iter::once((1, 1))
        .chain((2..10).map(|sequence| (sequence, 3)))
        .collect();
    assert_eq!(*events.lock().unwrap(), expected);
}

#[test]
fn retained_snapshots_respect_unmap_and_surface_destruction_with_protocol_id_reuse() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let surface = client.create_surface();
    let pixels = buffer(&client, 1);
    pixels.attach(&surface);
    client.request_frame(&surface, 1, &events);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    let unmapped = server.capture_frame_callbacks(&id, &visible);
    surface.attach(None, 0, 0);
    surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.send_frame_callbacks(unmapped, Duration::from_millis(1)),
        0
    );
    pixels.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(2)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2)]);

    let doomed = client.request_frame(&surface, 2, &events);
    surface.commit();
    client.sync(&mut server);
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    let destroyed = server.capture_frame_callbacks(&id, &visible);
    let doomed_id = client.callback_id(&server, &doomed);
    let protocol_id = surface.id().protocol_id();
    surface.destroy();
    client.sync(&mut server);
    assert!(
        server
            .display
            .handle()
            .backend_handle()
            .object_info(doomed_id)
            .is_err()
    );

    let replacements: Vec<_> = (0..8).map(|_| client.create_surface()).collect();
    client.sync(&mut server);
    let reused = replacements
        .iter()
        .find(|surface| surface.id().protocol_id() == protocol_id)
        .expect("the workload must exercise numerical object-ID reuse");
    pixels.attach(reused);
    client.request_frame(reused, 3, &events);
    reused.commit();
    client.sync(&mut server);
    assert_eq!(
        server.send_frame_callbacks(destroyed, Duration::from_millis(3)),
        0
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2)]);
    let replacement_id = client.server_surface(&server, reused).id();
    let (visible, _) = visibility(
        &server,
        &replacement_id,
        &mut output,
        &mut renderer,
        &mut target,
    );
    assert_eq!(
        pace(
            &mut server,
            &replacement_id,
            &visible,
            Duration::from_millis(4)
        ),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2), (3, 4)]);
}
