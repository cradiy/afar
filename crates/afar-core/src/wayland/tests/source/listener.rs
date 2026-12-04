use std::{
    io::Read,
    os::unix::{fs::symlink, net::UnixListener},
    path::Path,
};

use smithay::reexports::wayland_server::BindError;
use wayland_client::backend::WaylandError;

use super::*;

struct SocketClient {
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
}

impl SocketClient {
    fn connect(path: &Path) -> Self {
        let connection = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        Self {
            connection,
            queue,
            probe: Probe::default(),
        }
    }

    fn sync(&mut self, event_loop: &mut EventLoop<usize>, calls: &mut usize) {
        let done = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.queue.handle(), done.clone());
        self.connection.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::Relaxed) {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .expect("listening socket roundtrip timed out");
            event_loop.dispatch(remaining, calls).unwrap();
            if let Some(read) = self.queue.prepare_read() {
                match read.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("client read failed: {error}"),
                }
            }
            self.queue.dispatch_pending(&mut self.probe).unwrap();
            // Registry handlers queue the binds needed by subsequent requests.
            self.connection.flush().unwrap();
        }
    }

    fn surface(&self) -> wl_surface::WlSurface {
        self.probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&self.queue.handle(), ())
    }

    fn assert_closed(&mut self) {
        let read = self.queue.prepare_read().unwrap();
        let fd = read.connection_fd();
        let mut fds = [PollFd::new(
            &fd,
            PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
        )];
        assert_ne!(
            poll(
                &mut fds,
                Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
            )
            .unwrap(),
            0,
            "server connection was not closed"
        );
        assert!(read.read().is_err());
    }
}

fn bind(path: &Path) -> WaylandSource {
    WaylandSource::bind_absolute(WaylandServer::new().unwrap(), path.to_owned()).unwrap()
}

#[test]
fn listening_socket_accepts_multiple_clients_and_isolates_disconnects() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wayland-test");
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let dispatcher = Dispatcher::new(bind(&path), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let mut clients: Vec<_> = (0..3).map(|_| SocketClient::connect(&path)).collect();
    let mut calls = 0;
    for client in &mut clients {
        client.sync(&mut event_loop, &mut calls);
        client.surface().commit();
        client.sync(&mut event_loop, &mut calls);
    }
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 3);
    drop(clients.remove(0));
    event_loop
        .dispatch(Duration::from_secs(2), &mut calls)
        .unwrap();
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 2);
    for client in &mut clients {
        client.sync(&mut event_loop, &mut calls);
    }
    let before_idle = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, before_idle);
}

#[test]
fn shutdown_closes_active_and_queued_connections_and_allows_rebinding_while_registered() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wayland-test");
    let lock = path.with_extension("lock");
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let dispatcher = Dispatcher::new(bind(&path), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    let registration = event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let mut client = SocketClient::connect(&path);
    let mut calls = 0;
    client.sync(&mut event_loop, &mut calls);
    client.surface().commit();
    client.sync(&mut event_loop, &mut calls);
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 1);
    let mut queued = UnixStream::connect(&path).unwrap();
    queued
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.surface().commit();
    client.connection.flush().unwrap();

    dispatcher.as_source_mut().server_mut().shutdown().unwrap();
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 0);
    assert!(!path.exists());
    assert!(!lock.exists());
    client.assert_closed();
    match queued.read(&mut [0]) {
        Ok(0) => {}
        Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
        result => panic!("queued connection survived shutdown: {result:?}"),
    }

    event_loop
        .handle()
        .insert_source(bind(&path), |_, _, calls| {
            *calls += 1;
            Ok(PostAction::Continue)
        })
        .unwrap();
    // Retiring the old registration must not remove the replacement endpoint.
    event_loop.handle().remove(registration);
    drop(dispatcher);
    let mut replacement = SocketClient::connect(&path);
    replacement.sync(&mut event_loop, &mut calls);
    drop(event_loop);
    replacement.assert_closed();
    assert!(!path.exists());
    assert!(!lock.exists());
}

#[test]
fn occupied_endpoints_and_existing_files_are_preserved() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wayland-test");
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(bind(&path), |_, _, calls| {
            *calls += 1;
            Ok(PostAction::Continue)
        })
        .unwrap();
    assert!(matches!(
        WaylandSource::bind_absolute(WaylandServer::new().unwrap(), path.clone()),
        Err(BindError::AlreadyInUse)
    ));
    let mut client = SocketClient::connect(&path);
    client.sync(&mut event_loop, &mut 0);
    drop(event_loop);
    client.assert_closed();

    fs::write(&path, b"existing file").unwrap();
    assert!(matches!(
        WaylandSource::bind_absolute(WaylandServer::new().unwrap(), path.clone()),
        Err(BindError::AlreadyInUse)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"existing file");
    fs::remove_file(&path).unwrap();
    let target = directory.path().join("missing");
    symlink(&target, &path).unwrap();
    assert!(matches!(
        WaylandSource::bind_absolute(WaylandServer::new().unwrap(), path.clone()),
        Err(BindError::AlreadyInUse)
    ));
    assert_eq!(fs::read_link(&path).unwrap(), target);
}

#[test]
fn bind_auto_reclaims_stale_socket_and_preserves_live_endpoints_and_files() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();

    let stale_path = dir.join("afar-0");
    drop(UnixListener::bind(&stale_path).unwrap());
    fs::write(dir.join("afar-0.lock"), b"").unwrap();
    let (source0, path0) =
        WaylandSource::bind_auto(WaylandServer::new().unwrap(), dir, "afar").unwrap();
    assert_eq!(path0, stale_path);
    let mut loop0 = EventLoop::<usize>::try_new().unwrap();
    loop0
        .handle()
        .insert_source(source0, |_, _, calls| {
            *calls += 1;
            Ok(PostAction::Continue)
        })
        .unwrap();
    let mut calls0 = 0;
    let mut client0 = SocketClient::connect(&path0);
    client0.sync(&mut loop0, &mut calls0);

    let (source1, path1) =
        WaylandSource::bind_auto(WaylandServer::new().unwrap(), dir, "afar").unwrap();
    assert_eq!(path1, dir.join("afar-1"));
    let mut loop1 = EventLoop::<usize>::try_new().unwrap();
    loop1
        .handle()
        .insert_source(source1, |_, _, calls| {
            *calls += 1;
            Ok(PostAction::Continue)
        })
        .unwrap();
    let mut calls1 = 0;
    let mut client0_again = SocketClient::connect(&path0);
    client0_again.sync(&mut loop0, &mut calls0);
    let mut client1 = SocketClient::connect(&path1);
    client1.sync(&mut loop1, &mut calls1);

    let regular = dir.join("afar-2");
    fs::write(&regular, b"existing file").unwrap();
    let link_path = dir.join("afar-3");
    let link_target = dir.join("missing");
    symlink(&link_target, &link_path).unwrap();

    let (_source4, path4) =
        WaylandSource::bind_auto(WaylandServer::new().unwrap(), dir, "afar").unwrap();
    assert_eq!(path4, dir.join("afar-4"));
    assert_eq!(fs::read(&regular).unwrap(), b"existing file");
    assert_eq!(fs::read_link(&link_path).unwrap(), link_target);

    let plain_live_path = dir.join("afar-5");
    let plain_live = UnixListener::bind(&plain_live_path).unwrap();
    let (_source6, path6) =
        WaylandSource::bind_auto(WaylandServer::new().unwrap(), dir, "afar").unwrap();
    assert_eq!(path6, dir.join("afar-6"));
    let _probe_stream = UnixStream::connect(&plain_live_path).unwrap();
    let _accepted = plain_live.accept().unwrap();
}

#[test]
fn listener_survives_disable_enable_and_update_then_cleans_up_on_source_removal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wayland-test");
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let handle = event_loop.handle();
    let registration = handle
        .insert_source(bind(&path), |_, _, calls| {
            *calls += 1;
            Ok(PostAction::Continue)
        })
        .unwrap();
    handle.disable(&registration).unwrap();
    let mut client = SocketClient::connect(&path);
    client.connection.flush().unwrap();
    let mut calls = 0;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, 0);
    handle.enable(&registration).unwrap();
    client.sync(&mut event_loop, &mut calls);
    client.surface().commit();
    client.sync(&mut event_loop, &mut calls);
    handle.update(&registration).unwrap();
    let mut second = SocketClient::connect(&path);
    second.sync(&mut event_loop, &mut calls);

    handle.remove(registration);
    client.assert_closed();
    second.assert_closed();
    assert!(!path.exists());
    assert!(!path.with_extension("lock").exists());
    // A still-live loop must not retain either descriptor after removal.
    let before_idle = calls;
    event_loop.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, before_idle);
    drop(bind(&path));
    assert!(!path.exists());
}

#[derive(Clone, Default)]
struct DesktopGlobals(Arc<Mutex<Vec<String>>>);

impl Dispatch<wl_registry::WlRegistry, DesktopGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &DesktopGlobals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wayland_protocols_misc::{
            zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
            zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        };
        use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "zwlr_layer_shell_v1" => {
                let _: ZwlrLayerShellV1 = registry.bind(name, version, qh, ());
            }
            "zwp_input_method_manager_v2" => {
                let _: ZwpInputMethodManagerV2 = registry.bind(name, version, qh, ());
            }
            "zwp_virtual_keyboard_manager_v1" => {
                let _: ZwpVirtualKeyboardManagerV1 = registry.bind(name, version, qh, ());
            }
            _ => return,
        }
        globals.0.lock().unwrap().push(interface);
    }
}

#[test]
fn desktop_and_input_method_globals_bind_through_the_public_listener_after_reconnection() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wayland-test");
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    let source = Dispatcher::new(bind(&path), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    event_loop.handle().register_dispatcher(source).unwrap();
    let mut calls = 0;
    for _ in 0..2 {
        let mut client = SocketClient::connect(&path);
        let globals = DesktopGlobals::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(&mut event_loop, &mut calls);
        client.sync(&mut event_loop, &mut calls);
        let mut names = globals.0.lock().unwrap().clone();
        names.sort();
        assert_eq!(
            names,
            [
                "zwlr_layer_shell_v1",
                "zwp_input_method_manager_v2",
                "zwp_virtual_keyboard_manager_v1"
            ]
        );
    }
}
