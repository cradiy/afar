use super::*;
use crate::wayland::{OperationOutcome, WindowOperation};
use afar_protocols::afar_always_on_top::client::{
    afar_always_on_top_manager_v1::{AfarAlwaysOnTopManagerV1, Error as ManagerError},
    afar_always_on_top_v1::{self, AfarAlwaysOnTopV1, State as PinState},
};

type PinGlobal = Arc<Mutex<Option<AfarAlwaysOnTopManagerV1>>>;
type PinStates = Arc<Mutex<Vec<PinState>>>;

delegate_noop!(Probe: AfarAlwaysOnTopManagerV1);

impl Dispatch<wl_registry::WlRegistry, PinGlobal> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        manager: &PinGlobal,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "afar_always_on_top_manager_v1"
        {
            assert_eq!(version, 1);
            *manager.lock().unwrap() = Some(registry.bind(name, 1, queue, ()));
        }
    }
}

impl Dispatch<AfarAlwaysOnTopV1, PinStates> for Probe {
    fn event(
        _: &mut Self,
        _: &AfarAlwaysOnTopV1,
        event: afar_always_on_top_v1::Event,
        states: &PinStates,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let afar_always_on_top_v1::Event::State { state } = event {
            states.lock().unwrap().push(state.into_result().unwrap());
        }
    }
}

fn manager(client: &mut TestClient, server: &mut WaylandServer) -> AfarAlwaysOnTopManagerV1 {
    let global = PinGlobal::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    global.lock().unwrap().take().unwrap()
}

#[test]
fn pre_map_and_layout_placement_evaluate_always_on_top_by_layout() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (40, 30), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let mgr = manager(&mut client, &mut server);
    let buffer = client.buffer(10, 8, wl_shm::Format::Xrgb8888);

    // Request always-on-top before initial mapping and initial size configure.
    let floating = Native::new(&client);
    let floating_states = PinStates::default();
    let floating_pin = mgr.get_always_on_top(
        &floating.top,
        &client.queue.handle(),
        floating_states.clone(),
    );
    client.sync(&mut server);
    assert_eq!(*floating_states.lock().unwrap(), [PinState::Normal]);

    floating_pin.set_always_on_top();
    floating.map(&mut client, &mut server, &buffer);
    let floating_id = floating.id(&server, &client);
    let target = server.window(&floating_id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (2, 2).into(),
                size: Some((12, 10).into()),
            }]
        })
        .unwrap();
    client.sync(&mut server);

    assert!(server.window_always_on_top(&floating_id));
    assert_eq!(
        *floating_states.lock().unwrap(),
        [PinState::Normal, PinState::AlwaysOnTop]
    );

    // A later normal window stacks beneath the pinned window.
    let cover = Native::new(&client);
    cover.map(&mut client, &mut server, &buffer);
    let cover_id = cover.id(&server, &client);
    server.place_window(&cover_id, (2, 2).into());
    server.activate_window(&cover_id);
    assert_eq!(
        server.window_under((5.0, 5.0).into()).unwrap().window,
        floating_id
    );

    // Pre-map request rejected cleanly when placed as non-floating fullscreen.
    let fullscreen = Native::new(&client);
    let fullscreen_states = PinStates::default();
    let fullscreen_pin = mgr.get_always_on_top(
        &fullscreen.top,
        &client.queue.handle(),
        fullscreen_states.clone(),
    );
    fullscreen_pin.set_always_on_top();
    fullscreen.top.set_fullscreen(None);
    fullscreen.map(&mut client, &mut server, &buffer);
    let fullscreen_id = fullscreen.id(&server, &client);
    assert!(server.place_window(&fullscreen_id, (16, 0).into()));
    client.sync(&mut server);

    assert!(!server.window_always_on_top(&fullscreen_id));
    assert_eq!(
        *fullscreen_states.lock().unwrap(),
        [PinState::Normal, PinState::Normal]
    );
}

#[test]
fn runtime_requests_bidirectional_sync_controller_destruction_and_parent_branch() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (40, 30), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let mgr = manager(&mut client, &mut server);
    let buffer = client.buffer(10, 8, wl_shm::Format::Xrgb8888);

    let parent = Native::new(&client);
    parent.map(&mut client, &mut server, &buffer);
    let parent_id = parent.id(&server, &client);
    server.place_window(&parent_id, (2, 2).into());

    let dialog = Native::new(&client);
    dialog.top.set_parent(Some(&parent.top));
    dialog.map(&mut client, &mut server, &buffer);
    let dialog_id = dialog.id(&server, &client);
    server.place_window(&dialog_id, (4, 4).into());

    let parent_states = PinStates::default();
    let parent_pin =
        mgr.get_always_on_top(&parent.top, &client.queue.handle(), parent_states.clone());
    client.sync(&mut server);
    assert_eq!(*parent_states.lock().unwrap(), [PinState::Normal]);

    // Client request pins both parent and child dialog.
    parent_pin.set_always_on_top();
    client.sync(&mut server);
    assert!(server.window_always_on_top(&parent_id));
    assert!(server.window_always_on_top(&dialog_id));
    assert_eq!(
        *parent_states.lock().unwrap(),
        [PinState::Normal, PinState::AlwaysOnTop]
    );

    // Controller bound on the child dialog sees the inherited state immediately.
    let dialog_states = PinStates::default();
    let dialog_pin =
        mgr.get_always_on_top(&dialog.top, &client.queue.handle(), dialog_states.clone());
    client.sync(&mut server);
    assert_eq!(*dialog_states.lock().unwrap(), [PinState::AlwaysOnTop]);

    // External compositor control updates both controllers symmetrically.
    assert_eq!(
        server.execute_window_operation(&parent_id, WindowOperation::SetAlwaysOnTop(Some(false))),
        Ok(OperationOutcome::Applied)
    );
    client.sync(&mut server);
    assert_eq!(
        *parent_states.lock().unwrap(),
        [PinState::Normal, PinState::AlwaysOnTop, PinState::Normal]
    );
    assert_eq!(
        *dialog_states.lock().unwrap(),
        [PinState::AlwaysOnTop, PinState::Normal]
    );

    assert_eq!(
        server.execute_window_operation(&dialog_id, WindowOperation::SetAlwaysOnTop(Some(true))),
        Ok(OperationOutcome::Applied)
    );
    client.sync(&mut server);
    assert_eq!(
        *parent_states.lock().unwrap(),
        [
            PinState::Normal,
            PinState::AlwaysOnTop,
            PinState::Normal,
            PinState::AlwaysOnTop,
        ]
    );
    assert_eq!(
        *dialog_states.lock().unwrap(),
        [PinState::AlwaysOnTop, PinState::Normal, PinState::AlwaysOnTop]
    );

    // Destroying the Wayland controller leaves pinning intact; a new controller sees AlwaysOnTop.
    parent_pin.destroy();
    client.sync(&mut server);
    assert!(server.window_always_on_top(&parent_id));
    let rebound_states = PinStates::default();
    let rebound = mgr.get_always_on_top(
        &parent.top,
        &client.queue.handle(),
        rebound_states.clone(),
    );
    client.sync(&mut server);
    assert_eq!(*rebound_states.lock().unwrap(), [PinState::AlwaysOnTop]);

    // Unmapping clears pinned state and pushes Normal; setting before remap restores on placement.
    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    client.sync(&mut server);
    assert!(!server.window_always_on_top(&parent_id));
    assert_eq!(
        *rebound_states.lock().unwrap(),
        [PinState::AlwaysOnTop, PinState::Normal]
    );

    rebound.set_always_on_top();
    let serial = parent.initial(&mut client, &mut server);
    parent.xdg.ack_configure(serial);
    buffer.attach(&parent.surface);
    parent.surface.commit();
    client.sync(&mut server);
    server.place_window(&parent_id, (2, 2).into());
    client.sync(&mut server);
    assert!(server.window_always_on_top(&parent_id));
    assert_eq!(
        *rebound_states.lock().unwrap(),
        [
            PinState::AlwaysOnTop,
            PinState::Normal,
            PinState::AlwaysOnTop
        ]
    );

    // Tiled window runtime request is rejected with Normal.
    let tiled = Native::new(&client);
    tiled.map(&mut client, &mut server, &buffer);
    let tiled_id = tiled.id(&server, &client);
    assert!(server.place_window(&tiled_id, (16, 0).into()));
    let tiled_target = server.window(&tiled_id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: tiled_target,
                geometry: Rectangle::new((16, 0).into(), (10, 8).into()),
                mode_origin: (16, 0).into(),
            }]
        })
        .unwrap();
    let tiled_states = PinStates::default();
    let tiled_pin =
        mgr.get_always_on_top(&tiled.top, &client.queue.handle(), tiled_states.clone());
    client.sync(&mut server);
    tiled_pin.set_always_on_top();
    client.sync(&mut server);
    assert!(!server.window_always_on_top(&tiled_id));
    assert_eq!(
        *tiled_states.lock().unwrap(),
        [PinState::Normal, PinState::Normal]
    );

    // Destroying the toplevel makes the controller inert without affecting state.
    rebound.unset_always_on_top();
    client.sync(&mut server);
    assert!(!server.window_always_on_top(&parent_id));
    parent.top.destroy();
    parent.xdg.destroy();
    parent.surface.destroy();
    client.sync(&mut server);
    rebound.set_always_on_top();
    rebound.destroy();
    dialog_pin.destroy();
    tiled_pin.destroy();
    client.sync(&mut server);
    assert!(client.connection.protocol_error().is_none());
}

#[test]
fn protocol_errors_and_client_disconnect_remain_isolated() {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::time::Duration;

    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let mut bad = TestClient::connect(&mut server);

    let healthy_mgr = manager(&mut healthy, &mut server);
    let healthy_native = Native::new(&healthy);
    let healthy_buf = healthy.buffer(8, 8, wl_shm::Format::Xrgb8888);
    healthy_native.map(&mut healthy, &mut server, &healthy_buf);
    let healthy_id = healthy_native.id(&server, &healthy);
    server.place_window(&healthy_id, (0, 0).into());
    let healthy_states = PinStates::default();
    let healthy_pin = healthy_mgr.get_always_on_top(
        &healthy_native.top,
        &healthy.queue.handle(),
        healthy_states.clone(),
    );
    healthy_pin.set_always_on_top();
    healthy.sync(&mut server);
    assert!(server.window_always_on_top(&healthy_id));

    let bad_mgr = manager(&mut bad, &mut server);
    let bad_native = Native::new(&bad);
    let _first = bad_mgr.get_always_on_top(
        &bad_native.top,
        &bad.queue.handle(),
        PinStates::default(),
    );
    let _second = bad_mgr.get_always_on_top(
        &bad_native.top,
        &bad.queue.handle(),
        PinStates::default(),
    );

    bad.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = bad.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap()),
        )
        .unwrap(),
        1
    );
    assert!(read.read().is_err());
    let error = bad.connection.protocol_error().unwrap();
    assert_eq!(
        error.object_interface.as_str(),
        "afar_always_on_top_manager_v1"
    );
    assert_eq!(error.code, ManagerError::AlreadyExists as u32);

    assert!(server.window_always_on_top(&healthy_id));
    healthy.sync(&mut server);
    assert!(healthy.connection.protocol_error().is_none());

    // Abrupt disconnect of a pinned client cleans up without disturbing a healthy peer.
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let mut doomed = TestClient::connect(&mut server);
    let healthy_mgr = manager(&mut healthy, &mut server);
    let doomed_mgr = manager(&mut doomed, &mut server);
    let h_win = Native::new(&healthy);
    let d_win = Native::new(&doomed);
    let h_buf = healthy.buffer(8, 8, wl_shm::Format::Xrgb8888);
    let d_buf = doomed.buffer(8, 8, wl_shm::Format::Xrgb8888);
    h_win.map(&mut healthy, &mut server, &h_buf);
    d_win.map(&mut doomed, &mut server, &d_buf);
    let h_id = h_win.id(&server, &healthy);
    let d_id = d_win.id(&server, &doomed);
    server.place_window(&h_id, (0, 0).into());
    server.place_window(&d_id, (2, 2).into());
    let h_states = PinStates::default();
    let d_states = PinStates::default();
    let h_pin = healthy_mgr.get_always_on_top(&h_win.top, &healthy.queue.handle(), h_states.clone());
    let d_pin = doomed_mgr.get_always_on_top(&d_win.top, &doomed.queue.handle(), d_states.clone());
    h_pin.set_always_on_top();
    d_pin.set_always_on_top();
    healthy.sync(&mut server);
    doomed.sync(&mut server);
    assert!(server.window_always_on_top(&h_id));
    assert!(server.window_always_on_top(&d_id));

    doomed.socket.shutdown(std::net::Shutdown::Both).unwrap();
    healthy.sync(&mut server);
    assert!(server.window(&d_id).is_none());
    assert!(server.window_always_on_top(&h_id));
}
