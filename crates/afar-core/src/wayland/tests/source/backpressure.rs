use rustix::net::sockopt::set_socket_send_buffer_size;

use super::*;

fn slow_client(server: &mut WaylandServer) -> TestClient {
    let (server_socket, socket) = UnixStream::pair().unwrap();
    set_socket_send_buffer_size(&server_socket, 4096).unwrap();
    let mut client =
        TestClient::from_sockets(server, server_socket, socket, ClientRole::Application);
    client.sync(server);
    client
}

fn fill_socket(server: &mut WaylandServer, client: &TestClient) -> Vec<Arc<AtomicBool>> {
    let mut replies = Vec::new();
    for _ in 0..128 {
        let done = Arc::new(AtomicBool::new(false));
        client
            .connection
            .display()
            .sync(&client.queue.handle(), done.clone());
        replies.push(done);
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        match server.display.backend().flush(Some(client.id.clone())) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return replies,
            Ok(()) => {}
            Err(error) => panic!("unexpected flush failure: {error}"),
        }
    }
    panic!("small server send buffer did not reach backpressure");
}

fn read_available(client: &mut TestClient) {
    if let Some(read) = client.queue.prepare_read() {
        match read.read() {
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(error))
                if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("client read failed: {error}"),
        }
    }
    client.queue.dispatch_pending(&mut client.probe).unwrap();
}

#[test]
fn a_slow_reader_wakes_the_source_and_receives_pending_events_without_new_requests() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = slow_client(&mut server);
    let replies = fill_socket(&mut server, &client);
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let dispatcher = Dispatcher::new(WaylandSource::new(server).unwrap(), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let source_fd = dispatcher
        .as_source_ref()
        .server()
        .as_fd()
        .try_clone_to_owned()
        .unwrap();
    let mut fds = [PollFd::new(&source_fd, PollFlags::IN)];
    assert_eq!(poll(&mut fds, Some(&Timespec::default())).unwrap(), 0);

    read_available(&mut client);
    assert!(!replies.last().unwrap().load(Ordering::Relaxed));
    // Poll exactly the descriptor Calloop waits on. No incoming request or
    // periodic flush may be needed to wake it after the peer frees capacity.
    assert_ne!(
        poll(
            &mut fds,
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        0,
        "pending output did not wake the Wayland poll descriptor"
    );
    let mut calls = 0;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    read_available(&mut client);
    assert!(replies.iter().all(|done| done.load(Ordering::Relaxed)));
    let before_idle = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, before_idle);
    assert_eq!(poll(&mut fds, Some(&Timespec::default())).unwrap(), 0);
}

#[test]
fn blocked_output_does_not_block_other_clients_and_disconnect_retires_its_watch() {
    let mut server = WaylandServer::new().unwrap();
    let slow = slow_client(&mut server);
    fill_socket(&mut server, &slow);
    let mut healthy = slow_client(&mut server);
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let dispatcher = Dispatcher::new(WaylandSource::new(server).unwrap(), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let mut calls = 0;
    healthy.create_surface().commit();
    healthy.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut calls)
            .unwrap()
    });
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 1);
    slow.socket.shutdown(Shutdown::Both).unwrap();
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert!(slow.data.upgrade().is_none());
    slow.assert_server_socket_closed();
    let before_idle = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, before_idle);
    healthy.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut calls)
            .unwrap()
    });

    fill_socket(dispatcher.as_source_mut().server_mut(), &healthy);
    dispatcher.as_source_mut().server_mut().shutdown().unwrap();
    assert!(healthy.data.upgrade().is_none());
    healthy.assert_server_socket_closed();
    let before_idle = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    // Shutdown removes the healthy client's surface and notifies the owner once.
    assert_eq!(calls, before_idle + 1);
    let after_shutdown = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, after_shutdown);
}
