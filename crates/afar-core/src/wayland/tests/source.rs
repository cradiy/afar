use std::sync::mpsc;

use smithay::reexports::calloop::{self, Dispatcher, EventLoop, PostAction, ping::make_ping};

use super::*;

mod backpressure;
mod listener;

#[test]
fn readiness_drives_registry_surface_requests_and_disconnect_cleanup_without_idle_callbacks() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::attach(&mut server);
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
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut calls)
            .unwrap()
    });
    let surface = client.create_surface();
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut calls)
            .unwrap()
    });
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 1);
    let before_idle = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, before_idle);

    client.socket.shutdown(Shutdown::Both).unwrap();
    event_loop
        .dispatch(Duration::from_secs(2), &mut calls)
        .unwrap();
    assert!(client.data.upgrade().is_none());
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 0);
    client.assert_server_socket_closed();
    let after_disconnect = calls;
    assert!(after_disconnect > before_idle);
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, after_disconnect);
}

#[test]
fn errors_from_the_compositor_callback_reach_the_event_loop_owner() {
    let mut server = WaylandServer::new().unwrap();
    let client = TestClient::connect(&mut server);
    let mut event_loop = EventLoop::<()>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(WaylandSource::new(server).unwrap(), |_, _, _| {
            Err(io::Error::from_raw_os_error(5))
        })
        .unwrap();
    let surface = client.create_surface();
    surface.commit();
    client.connection.flush().unwrap();
    let error = event_loop
        .dispatch(Duration::from_secs(2), &mut ())
        .unwrap_err();
    let calloop::Error::OtherError(error) = error else {
        panic!("unexpected loop error");
    };
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().raw_os_error(),
        Some(5)
    );
    drop(event_loop);
    assert!(client.data.upgrade().is_none());
    client.assert_server_socket_closed();
}

#[test]
fn an_idle_loop_can_be_woken_and_stopped_then_retires_its_source() {
    let (ready_tx, ready_rx) = mpsc::channel();
    let (cycle_tx, cycle_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut server = WaylandServer::new().unwrap();
        let mut client = Some(TestClient::connect(&mut server));
        let mut event_loop = EventLoop::<usize>::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(WaylandSource::new(server).unwrap(), |_, _, calls| {
                *calls += 1;
                Ok(PostAction::Continue)
            })
            .unwrap();
        let (ping, source) = make_ping().unwrap();
        event_loop
            .handle()
            .insert_source(source, |(), _, _| {})
            .unwrap();
        ping.ping();
        let signal = event_loop.get_signal();
        let mut ready_tx = Some(ready_tx);
        let mut calls = 0;
        event_loop
            .run(None, &mut calls, |_| {
                if let Some(ready_tx) = ready_tx.take() {
                    ready_tx
                        .send((signal.clone(), client.take().unwrap()))
                        .unwrap();
                } else {
                    cycle_tx.send(()).unwrap();
                }
            })
            .unwrap();
        calls
    });

    let (signal, client) = ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(
        cycle_rx.recv_timeout(Duration::from_millis(30)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    signal.wakeup();
    cycle_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    signal.stop();
    signal.wakeup();
    assert_eq!(worker.join().unwrap(), 0);
    assert!(client.data.upgrade().is_none());
    client.assert_server_socket_closed();
}
