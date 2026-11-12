use smithay::reexports::calloop::{Dispatcher, EventLoop, PostAction};

use super::*;

#[test]
fn commits_coalesce_output_work_without_treating_roundtrips_or_pending_callbacks_as_changes() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    client.sync(&mut server);
    assert!(!server.take_output_update());
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    client.sync(&mut server);
    assert!(server.take_output_update());
    assert!(!server.take_output_update());
    let done = Arc::new(AtomicBool::new(false));
    surface.frame(&client.queue.handle(), done.clone());
    client.sync(&mut server);
    assert!(!server.take_output_update());
    surface.commit();
    client.sync(&mut server);
    assert!(server.take_output_update());
    assert!(!done.load(Ordering::Relaxed));
    client.sync(&mut server);
    assert!(!server.take_output_update());
}

#[test]
fn synchronized_changes_wait_for_parent_commit_and_desync_requests_an_update_when_applied() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let parent_buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let child_buffer = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    parent_buffer.attach(&parent);
    child_buffer.attach(&child);
    child.commit();
    client.sync(&mut server);
    assert!(!server.take_output_update());
    parent.commit();
    client.sync(&mut server);
    assert!(server.take_output_update());
    child.damage_buffer(0, 0, 1, 1);
    child.commit();
    client.sync(&mut server);
    assert!(!server.take_output_update());
    role.set_desync();
    client.sync(&mut server);
    assert!(server.take_output_update());
    assert!(!server.take_output_update());
    role.set_sync();
    client.sync(&mut server);
    assert!(!server.take_output_update());
}

#[test]
fn destroying_a_subsurface_role_requests_repainting_without_another_parent_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let parent_buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let child_buffer = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    parent_buffer.attach(&parent);
    child_buffer.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    assert_eq!(tree::tree(&server, &id, &mut renderer).len(), 2);
    assert!(server.take_output_update());
    role.destroy();
    client.sync(&mut server);
    assert_eq!(tree::tree(&server, &id, &mut renderer).len(), 1);
    assert!(
        server.take_output_update(),
        "role removal did not schedule repainting"
    );
    assert!(!server.take_output_update());
}

#[test]
fn output_updates_are_delivered_once_even_when_shutdown_has_no_incoming_request() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let mut event_loop = EventLoop::<Vec<WaylandEvent>>::try_new().unwrap();
    let dispatcher = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        |event, _, events: &mut Vec<WaylandEvent>| {
            events.push(event);
            Ok(PostAction::Continue)
        },
    );
    let registration = event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let mut events = Vec::new();
    event_loop.dispatch(Duration::ZERO, &mut events).unwrap();
    assert_eq!(
        events,
        [WaylandEvent {
            requests: 0,
            output_update: true,
            placement_update: false,
            xwayland_update: false,
        }]
    );
    events.clear();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut events)
            .unwrap()
    });
    assert!(events.iter().all(|event| !event.output_update));
    events.clear();
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut events)
            .unwrap()
    });
    assert_eq!(events.iter().filter(|event| event.output_update).count(), 1);
    assert!(
        events
            .iter()
            .any(|event| event.output_update && event.requests > 0)
    );
    events.clear();
    event_loop.handle().update(&registration).unwrap();
    dispatcher.as_source_mut().server_mut().shutdown().unwrap();
    event_loop.dispatch(Duration::ZERO, &mut events).unwrap();
    assert_eq!(
        events,
        [WaylandEvent {
            requests: 0,
            output_update: true,
            placement_update: false,
            xwayland_update: false,
        }]
    );
    events.clear();
    event_loop.dispatch(Duration::ZERO, &mut events).unwrap();
    assert!(events.is_empty());
}
