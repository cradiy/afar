use smithay::reexports::calloop::{Dispatcher, EventLoop, PostAction};

use super::*;

fn read_events(client: &mut TestClient) {
    let read = client.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_ne!(
        poll(
            &mut fds,
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        0
    );
    read.read().unwrap();
    client.queue.dispatch_pending(&mut client.probe).unwrap();
}

#[test]
fn buffer_releases_generated_by_the_callback_are_flushed_in_the_same_dispatch() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let mut hold = Some(server.surface_content(&id).unwrap());
    server.take_output_update();
    let mut event_loop = EventLoop::<()>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(WaylandSource::new(server).unwrap(), move |_, server, _| {
            assert!(server.surface(&id).is_none());
            drop(hold.take());
            Ok(PostAction::Continue)
        })
        .unwrap();

    surface.destroy();
    client.connection.flush().unwrap();
    event_loop
        .dispatch(Duration::from_secs(2), &mut ())
        .unwrap();
    read_events(&mut client);
    assert_eq!(buffer.releases(), 1);
}

#[test]
fn outgoing_releases_flush_before_sleep_without_incoming_requests() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let hold = server.surface_content(&id).unwrap();
    surface.destroy();
    client.sync(&mut server);
    assert_eq!(buffer.releases(), 0);
    // Consume completed fixture updates before observing the outgoing release.
    server.take_output_update();
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let dispatcher = Dispatcher::new(WaylandSource::new(server).unwrap(), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    let registration = event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    drop(hold);
    let mut calls = 0;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, 0);
    read_events(&mut client);
    assert_eq!(buffer.releases(), 1);
    dispatcher.as_source_mut().server_mut().shutdown().unwrap();
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, 0);
    event_loop.handle().remove(registration);
    drop(dispatcher);
    assert!(client.data.upgrade().is_none());
    client.assert_server_socket_closed();
    wait_for_pool_cleanup(&buffer.file);
}
