use crate::backend::OutputSchedule;
use smithay::reexports::calloop::Dispatcher;

use super::*;

#[derive(Default)]
struct LoopState {
    schedule: OutputSchedule,
    redraws: usize,
    retired: usize,
}

fn protocol_source<'l>(
    event_loop: &mut EventLoop<'l, LoopState>,
    server: WaylandServer,
) -> Dispatcher<'l, WaylandSource, LoopState> {
    let dispatcher = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        |event, _, state: &mut LoopState| {
            if event.output_update && state.schedule.request_update() {
                state.redraws += 1;
            }
            Ok(PostAction::Continue)
        },
    );
    event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    dispatcher
}

fn complete<T: 'static>(event_loop: &mut EventLoop<LoopState>, sync: SyncPoint, resources: T) {
    event_loop
        .handle()
        .insert_source(
            FrameCompletion::new(sync, resources).unwrap(),
            |(resources, result), _, state| {
                result.unwrap();
                drop(resources);
                state.retired += 1;
                if state.schedule.complete_frame() {
                    state.redraws += 1;
                }
            },
        )
        .unwrap();
}

#[test]
fn client_updates_during_gpu_work_coalesce_into_one_followup_frame() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let first = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let second = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    first.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    let elements = tree::tree(&server, &id, &mut renderer);
    server.take_output_update();
    let mut event_loop = EventLoop::<LoopState>::try_new().unwrap();
    let dispatcher = protocol_source(&mut event_loop, server);
    let mut state = LoopState::default();
    assert!(state.schedule.begin_frame());
    let (sync, signal_fd) = fence(true, None);
    complete(&mut event_loop, sync, elements);

    second.attach(&surface);
    surface.commit();
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut state)
            .unwrap()
    });
    assert!(
        !state.schedule.begin_frame(),
        "GPU admission allowed a second in-flight frame"
    );
    assert_eq!(state.redraws, 0);
    assert_eq!(state.retired, 0);
    assert_eq!(first.releases(), 0);
    signal(&signal_fd);
    event_loop
        .dispatch(Duration::from_secs(2), &mut state)
        .unwrap();
    assert_eq!((state.redraws, state.retired), (1, 1));
    surface.damage_buffer(1, 0, 1, 1);
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut state)
            .unwrap()
    });
    assert_eq!(state.redraws, 1, "queued redraw was requested twice");
    assert_eq!(first.releases(), 1);
    assert!(state.schedule.begin_frame());
    let elements = tree::tree(dispatcher.as_source_ref().server(), &id, &mut renderer);
    complete(&mut event_loop, SyncPoint::signaled(), elements);
    event_loop.dispatch(Duration::ZERO, &mut state).unwrap();
    assert_eq!((state.redraws, state.retired), (1, 2));
}

#[test]
fn suspension_preserves_dirty_work_and_waits_for_the_previous_frame_to_retire() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let content = server.surface_content(&id).unwrap();
    server.take_output_update();
    let mut event_loop = EventLoop::<LoopState>::try_new().unwrap();
    protocol_source(&mut event_loop, server);
    let mut state = LoopState::default();
    assert!(state.schedule.begin_frame());
    let (sync, signal_fd) = fence(true, None);
    complete(&mut event_loop, sync, content);
    state.schedule.suspend();
    surface.attach(None, 0, 0);
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut state)
            .unwrap()
    });
    assert!(!state.schedule.begin_frame());
    assert!(!state.schedule.resume(), "resume bypassed GPU admission");
    assert_eq!(state.redraws, 0);
    assert_eq!(buffer.releases(), 0);
    state.schedule.suspend();
    signal(&signal_fd);
    event_loop
        .dispatch(Duration::from_secs(2), &mut state)
        .unwrap();
    assert_eq!((state.redraws, state.retired), (0, 1));
    assert!(state.schedule.resume());
    state.redraws += 1;
    state.schedule.suspend();
    assert!(
        !state.schedule.begin_frame(),
        "stale host redraw bypassed suspension"
    );
    assert!(state.schedule.resume());
    state.redraws += 1;
    assert!(!state.schedule.resume());
    assert!(state.schedule.begin_frame());
    complete(&mut event_loop, SyncPoint::signaled(), ());
    event_loop.dispatch(Duration::ZERO, &mut state).unwrap();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut state)
            .unwrap()
    });
    assert_eq!((state.redraws, state.retired), (2, 2));
    assert_eq!(buffer.releases(), 1);
}

#[test]
fn close_ignores_late_updates_but_retires_the_inflight_client_buffer() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let content = server.surface_content(&id).unwrap();
    server.take_output_update();
    let mut event_loop = EventLoop::<LoopState>::try_new().unwrap();
    protocol_source(&mut event_loop, server);
    let mut state = LoopState::default();
    assert!(state.schedule.begin_frame());
    let (sync, signal_fd) = fence(true, None);
    complete(&mut event_loop, sync, content);
    state.schedule.close();
    surface.destroy();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut state)
            .unwrap()
    });
    assert!(!state.schedule.resume());
    assert!(!state.schedule.begin_frame());
    assert_eq!(buffer.releases(), 0);
    assert_eq!((state.redraws, state.retired), (0, 0));
    signal(&signal_fd);
    event_loop
        .dispatch(Duration::from_secs(2), &mut state)
        .unwrap();
    event_loop.dispatch(Duration::ZERO, &mut state).unwrap();
    read_release(&mut client);
    assert_eq!(buffer.releases(), 1);
    assert_eq!((state.redraws, state.retired), (0, 1));
    assert!(!state.schedule.request_update());
    assert!(!state.schedule.resume());
    assert!(!state.schedule.begin_frame());
}
