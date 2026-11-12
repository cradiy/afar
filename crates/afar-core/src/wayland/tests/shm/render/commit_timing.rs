use super::*;
use smithay::reexports::calloop::{Dispatcher, EventLoop, PostAction};

fn clock_time() -> Duration {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

fn timestamp(timer: &wp_commit_timer_v1::WpCommitTimerV1, deadline: Duration) {
    timer.set_timestamp(
        (deadline.as_secs() >> 32) as u32,
        deadline.as_secs() as u32,
        deadline.subsec_nanos(),
    );
}

fn timed_server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_presentation(rustix::time::ClockId::Monotonic);
    server
}

fn timer(
    client: &TestClient,
    surface: &wl_surface::WlSurface,
) -> wp_commit_timer_v1::WpCommitTimerV1 {
    client
        .probe
        .commit_timing
        .as_ref()
        .unwrap()
        .get_timer(surface, &client.queue.handle(), ())
}

fn wait_timer(server: &mut WaylandServer) {
    let mut fds = [PollFd::new(
        &server.state.commit_timing.timer,
        PollFlags::IN,
    )];
    assert_eq!(
        poll(
            &mut fds,
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    server.dispatch().unwrap();
}

#[test]
fn timed_commits_preserve_order_and_wake_an_idle_event_loop_after_timer_destruction() {
    let mut server = timed_server();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let first = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let second = client.buffer(4, 1, wl_shm::Format::Xrgb8888);
    let last = client.buffer(6, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&last.file, 0, &[0xff00ff00; 6]);
    first.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let original = server.surface_content(&id).unwrap().buffer.id();
    assert!(server.take_output_update());
    let timer = timer(&client, &surface);
    let deadline = clock_time() + Duration::from_millis(300);
    timestamp(&timer, deadline);
    second.attach(&surface);
    surface.commit();
    // Neither destroying the timing objects nor a later untimed commit can
    // remove an existing constraint or bypass the surface's commit order.
    timer.destroy();
    client.probe.commit_timing.take().unwrap().destroy();
    last.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    assert_eq!(server.surface_content(&id).unwrap().buffer.id(), original);
    assert!(!server.take_output_update());

    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    let source = Dispatcher::new(WaylandSource::new(server).unwrap(), |event, _, count| {
        if event.output_update {
            assert_eq!(
                event.requests, 0,
                "deadline required another client request"
            );
            *count += 1;
        }
        Ok(PostAction::Continue)
    });
    loop_.handle().register_dispatcher(source.clone()).unwrap();
    let mut count = 0;
    let limit = Instant::now() + Duration::from_secs(2);
    while count == 0 {
        loop_
            .dispatch(
                Some(limit.saturating_duration_since(Instant::now())),
                &mut count,
            )
            .unwrap();
        assert!(
            Instant::now() < limit,
            "commit timer failed to wake the event loop"
        );
    }
    assert!(clock_time() >= deadline);
    let server = source.as_source_ref();
    let mut renderer = PixmanRenderer::new().unwrap();
    let element = import(server.server(), &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &element), [0xff00ff00; 6]);
}

#[test]
fn unsigned_far_future_constraints_retire_on_surface_destruction_disconnect_and_shutdown() {
    for cleanup in 0..3 {
        let mut server = timed_server();
        let mut client = TestClient::connect(&mut server);
        let surface = client.create_surface();
        let timer = timer(&client, &surface);
        let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
        timer.set_timestamp(u32::MAX, u32::MAX, 999_999_999);
        buffer.attach(&surface);
        surface.commit();
        client.sync(&mut server);
        let id = client.server_surface(&server, &surface).id();
        assert!(server.surface_content(&id).is_none());
        match cleanup {
            0 => {
                surface.destroy();
                client.sync(&mut server);
                assert_eq!(buffer.releases(), 1);
            }
            1 => client.disconnect(&mut server),
            2 => {
                server.shutdown().unwrap();
                assert!(client.data.upgrade().is_none());
            }
            _ => unreachable!(),
        }
        assert!(server.surface(&id).is_none());
        assert_eq!(
            rustix::time::timerfd_gettime(&server.state.commit_timing.timer)
                .unwrap()
                .it_value,
            Timespec::default(),
            "a retired surface left the shared timer armed"
        );
    }
}

#[test]
fn synchronized_child_deadlines_gate_the_parent_transaction() {
    let mut server = timed_server();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let _role = client.subsurface(&child, &parent);
    let parent_buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let first = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    let second = client.buffer(3, 1, wl_shm::Format::Xrgb8888);
    first.attach(&child);
    child.commit();
    parent_buffer.attach(&parent);
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &child).id();
    let original = server.surface_content(&id).unwrap().buffer.id();
    let timer = timer(&client, &child);
    let deadline = clock_time() + Duration::from_millis(150);
    timestamp(&timer, deadline);
    second.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert_eq!(server.surface_content(&id).unwrap().buffer.id(), original);
    wait_timer(&mut server);
    assert!(clock_time() >= deadline);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (3, 1).into());
}

#[test]
fn malformed_timing_requests_disconnect_only_the_sender_with_the_standard_error() {
    for case in 0..5 {
        let mut server = timed_server();
        let mut healthy = TestClient::connect(&mut server);
        let mut client = TestClient::connect(&mut server);
        let surface = client.create_surface();
        let timer = timer(&client, &surface);
        client.sync(&mut server);
        let (interface, code) = match case {
            0 => {
                timer.set_timestamp(0, 1, 1_000_000_000);
                (
                    "wp_commit_timer_v1",
                    wp_commit_timer_v1::Error::InvalidTimestamp as u32,
                )
            }
            1 => {
                timer.set_timestamp(0, 1, u32::MAX);
                (
                    "wp_commit_timer_v1",
                    wp_commit_timer_v1::Error::InvalidTimestamp as u32,
                )
            }
            2 => {
                timestamp(&timer, clock_time());
                timestamp(&timer, clock_time());
                (
                    "wp_commit_timer_v1",
                    wp_commit_timer_v1::Error::TimestampExists as u32,
                )
            }
            3 => {
                surface.destroy();
                timestamp(&timer, clock_time());
                (
                    "wp_commit_timer_v1",
                    wp_commit_timer_v1::Error::SurfaceDestroyed as u32,
                )
            }
            4 => {
                let _duplicate = self::timer(&client, &surface);
                (
                    "wp_commit_timing_manager_v1",
                    wp_commit_timing_manager_v1::Error::CommitTimerExists as u32,
                )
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
            (interface, code)
        );
        assert!(client.data.upgrade().is_none());
        let surface = healthy.create_surface();
        surface.commit();
        healthy.sync(&mut server);
        assert!(healthy.server_surface(&server, &surface).is_alive());
    }
}

#[test]
fn timing_is_not_advertised_without_a_monotonic_presentation_clock() {
    for clock in [None, Some(rustix::time::ClockId::Realtime)] {
        let mut server = WaylandServer::new().unwrap();
        if let Some(clock) = clock {
            server.enable_presentation(clock);
        }
        let client = TestClient::connect(&mut server);
        assert!(client.probe.commit_timing.is_none());
    }
}

#[test]
fn a_client_cannot_retain_an_unbounded_queue_of_timed_commits() {
    let mut server = timed_server();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let timer = timer(&client, &surface);
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    for _ in 0..64 {
        timer.set_timestamp(u32::MAX, u32::MAX, 0);
        buffer.attach(&surface);
        surface.commit();
    }
    client.sync(&mut server);
    assert!(client.data.upgrade().is_some());
    timer.set_timestamp(u32::MAX, u32::MAX, 0);
    buffer.attach(&surface);
    surface.commit();
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(client.data.upgrade().is_none());
    assert_eq!(
        rustix::time::timerfd_gettime(&server.state.commit_timing.timer)
            .unwrap()
            .it_value,
        Timespec::default()
    );
    let mut healthy = TestClient::connect(&mut server);
    let surface = healthy.create_surface();
    let timer = self::timer(&healthy, &surface);
    let buffer = healthy.buffer(2, 1, wl_shm::Format::Xrgb8888);
    timestamp(&timer, clock_time() + Duration::from_millis(50));
    buffer.attach(&surface);
    surface.commit();
    healthy.sync(&mut server);
    wait_timer(&mut server);
    let id = healthy.server_surface(&server, &surface).id();
    assert!(server.surface_content(&id).is_some());
}
