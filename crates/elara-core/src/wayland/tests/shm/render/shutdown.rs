use std::io::Read;

use super::*;

#[test]
fn dropping_server_retires_live_surfaces_and_all_buffer_states_with_external_surface_handles() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let _role = client.subsurface(&child, &parent);
    let current = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let pending = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let cached = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    current.attach(&parent);
    parent.commit();
    pending.attach(&parent);
    cached.attach(&child);
    child.commit();
    client.sync(&mut server);
    let parent_handle = client.server_surface(&server, &parent);
    let child_handle = client.server_surface(&server, &child);
    let backend = parent_handle.handle().upgrade().unwrap();

    drop(server);
    assert!(!parent_handle.is_alive());
    assert!(!child_handle.is_alive());
    assert!(get_parent(&child_handle).is_none());
    assert!(get_children(&parent_handle).is_empty());
    assert!(backend.get_client_data(client.id.clone()).is_err());
    assert!(client.data.upgrade().is_none());
    client.assert_server_socket_closed();
    for buffer in [&current, &pending, &cached] {
        wait_for_pool_cleanup(&buffer.file);
    }
}

#[test]
fn rendered_content_survives_server_drop_and_releases_its_pool_after_the_consumer_finishes() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &[0xff123456, 0xffabcdef]);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let element = import(&server, &id, &mut renderer);

    server.shutdown().unwrap();
    assert!(server.surface_content(&id).is_none());
    assert_eq!(
        render_pixels(&mut renderer, &element),
        [0xff123456, 0xffabcdef]
    );
    drop(server);
    assert_eq!(
        render_pixels(&mut renderer, &element),
        [0xff123456, 0xffabcdef]
    );
    drop(element);
    wait_for_pool_cleanup(&buffer.file);
}

#[test]
fn shutdown_closes_idle_clients_discards_unread_requests_and_rejects_new_connections() {
    let mut server = WaylandServer::new().unwrap();
    let active = TestClient::connect(&mut server);
    let queued_surface = active.create_surface();
    let frame_done = Arc::new(AtomicBool::new(false));
    queued_surface.frame(&active.queue.handle(), frame_done.clone());
    queued_surface.commit();
    active.connection.flush().unwrap();
    let (idle_stream, mut idle_peer) = UnixStream::pair().unwrap();
    let idle = server.insert_client(idle_stream).unwrap();
    let idle_data = Arc::downgrade(
        &server
            .display
            .handle()
            .backend_handle()
            .get_client_data(idle.id())
            .unwrap(),
    );
    drop(idle);

    server.shutdown().unwrap();
    assert!(active.data.upgrade().is_none());
    assert!(idle_data.upgrade().is_none());
    active.assert_server_socket_closed();
    idle_peer.set_nonblocking(true).unwrap();
    assert_eq!(idle_peer.read(&mut [0]).unwrap(), 0);
    assert_eq!(server.surfaces().len(), 0);
    assert_eq!(server.dispatch().unwrap(), 0);
    assert!(!frame_done.load(Ordering::Relaxed));
    server.shutdown().unwrap();

    let (incoming, mut peer) = UnixStream::pair().unwrap();
    let error = server.insert_client(incoming).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    peer.set_nonblocking(true).unwrap();
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    let fd = server.as_fd();
    let mut poll_fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_eq!(poll(&mut poll_fds, Some(&Timespec::default())).unwrap(), 0);
}
