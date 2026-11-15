use super::*;
use std::{io::Write, os::unix::net::UnixListener};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1 as manager, wp_security_context_v1 as context,
};

#[derive(Default)]
struct Globals {
    manager: Option<manager::WpSecurityContextManagerV1>,
    name: u32,
    interfaces: Vec<String>,
}
type Registry = Arc<Mutex<Globals>>;
impl Dispatch<wl_registry::WlRegistry, Registry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &Registry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut globals = globals.lock().unwrap();
            if interface == "wp_security_context_manager_v1" {
                assert_eq!(version, 1);
                globals.manager = Some(registry.bind(name, 1, qh, ()));
                globals.name = name;
            }
            globals.interfaces.push(interface);
        }
    }
}
delegate_noop!(Probe: manager::WpSecurityContextManagerV1);
delegate_noop!(Probe: context::WpSecurityContextV1);

struct Engine {
    client: TestClient,
    manager: manager::WpSecurityContextManagerV1,
    global: u32,
    context: context::WpSecurityContextV1,
    path: PathBuf,
    close: UnixStream,
    _directory: tempfile::TempDir,
}
impl Engine {
    fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = Registry::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        let manager = globals.lock().unwrap().manager.clone().unwrap();
        let global = globals.lock().unwrap().name;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wayland");
        let listener = UnixListener::bind(&path).unwrap();
        let (close, close_fd) = UnixStream::pair().unwrap();
        let context = manager.create_listener(
            listener.as_fd(),
            close_fd.as_fd(),
            &client.queue.handle(),
            (),
        );
        context.set_sandbox_engine("org.example.Sandbox".into());
        context.set_app_id("app-id".into());
        context.set_instance_id("instance-1".into());
        client.sync(server);
        Self {
            client,
            manager,
            global,
            context,
            path,
            close,
            _directory: directory,
        }
    }
    fn commit(&mut self, server: &mut WaylandServer) {
        self.context.commit();
        self.client.sync(server);
    }
}

struct Sandboxed {
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
    globals: Registry,
    socket: UnixStream,
}
impl Sandboxed {
    fn connect(path: &std::path::Path) -> Self {
        let socket = UnixStream::connect(path).unwrap();
        let connection = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
        let queue = connection.new_event_queue();
        let globals = Registry::default();
        connection.display().get_registry(&queue.handle(), ());
        connection
            .display()
            .get_registry(&queue.handle(), globals.clone());
        connection.flush().unwrap();
        Self {
            connection,
            queue,
            probe: Probe::default(),
            globals,
            socket,
        }
    }
    fn sync_with(&mut self, dispatch: impl FnMut()) {
        roundtrip(&self.connection, &mut self.queue, &mut self.probe, dispatch);
    }
    fn sync(&mut self, server: &mut WaylandServer) {
        self.sync_with(|| {
            server.dispatch().unwrap();
        });
    }
    fn map(&mut self, server: &mut WaylandServer) -> WindowId {
        let qh = self.queue.handle();
        let surface = self
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let events = SharedEvents::default();
        let xdg = self
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, events.clone());
        let top = xdg.get_toplevel(&qh, events.clone());
        top.set_app_id("spoofed-app-id".into());
        surface.commit();
        self.sync(server);
        xdg.ack_configure(*events.lock().unwrap().serials.last().unwrap());
        let pixel = self
            .probe
            .single_pixel
            .as_ref()
            .unwrap()
            .create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &qh, Arc::new(AtomicUsize::new(0)));
        surface.attach(Some(&pixel), 0, 0);
        surface.commit();
        self.sync(server);
        server
            .windows()
            .find(|window| window.app_id().as_deref() == Some("spoofed-app-id"))
            .unwrap()
            .id()
            .clone()
    }
}

fn read_error(
    client: &TestClient,
    server: &mut WaylandServer,
) -> wayland_client::backend::WaylandError {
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
    read.read().unwrap_err()
}

fn protocol_error(
    client: &TestClient,
    server: &mut WaylandServer,
) -> wayland_client::backend::protocol::ProtocolError {
    let _error = read_error(client, server);
    client.connection.protocol_error().unwrap()
}

fn resource_error(client: &TestClient, server: &mut WaylandServer) {
    let error = read_error(client, server);
    assert!(
        matches!(error, wayland_client::backend::WaylandError::Io(ref error) if error.raw_os_error() == Some(rustix::io::Errno::NOMEM.raw_os_error())),
        "expected wl_display.no_memory, got {error}"
    );
}

#[test]
fn sandbox_connections_keep_immutable_metadata_and_normal_windows_without_desktop_control_globals()
{
    let mut server = WaylandServer::new().unwrap();
    server.enable_virtual_pointer(|_, _, _| false);
    server.enable_session_lock();
    server.enable_screencopy();
    let mut engine = Engine::new(&mut server);
    let mut child = Sandboxed::connect(&engine.path);
    engine.client.sync(&mut server);
    assert_eq!(
        poll(
            &mut [PollFd::new(&child.socket, PollFlags::IN)],
            Some(&Timespec::default())
        )
        .unwrap(),
        0,
        "uncommitted contexts must not accept clients"
    );
    engine.commit(&mut server);
    child.sync(&mut server);
    let interfaces = child.globals.lock().unwrap().interfaces.clone();
    for allowed in [
        "wl_compositor",
        "xdg_wm_base",
        "wl_seat",
        "wl_data_device_manager",
        "zwp_primary_selection_device_manager_v1",
    ] {
        assert!(
            interfaces.iter().any(|name| name == allowed),
            "missing ordinary client protocol {allowed}"
        );
    }
    for denied in [
        "wp_security_context_manager_v1",
        "zwlr_virtual_pointer_manager_v1",
        "zwp_virtual_keyboard_manager_v1",
        "zwp_input_method_manager_v2",
        "zwlr_layer_shell_v1",
        "ext_data_control_manager_v1",
        "zwlr_data_control_manager_v1",
        "ext_session_lock_manager_v1",
        "zwlr_screencopy_manager_v1",
    ] {
        assert!(
            !interfaces.iter().any(|name| name == denied),
            "sandbox saw privileged global {denied}"
        );
    }
    let mut forged = Sandboxed::connect(&engine.path);
    forged.sync(&mut server);
    let registry = forged
        .connection
        .display()
        .get_registry(&forged.queue.handle(), ());
    let _: manager::WpSecurityContextManagerV1 =
        registry.bind(engine.global, 1, &forged.queue.handle(), ());
    forged.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = forged.queue.prepare_read().unwrap();
    assert!(
        read.read().is_err(),
        "hidden security manager cannot be bound by guessing its name"
    );
    let id = child.map(&mut server);
    let owner = server.window(&id).unwrap().surface().client().unwrap();
    let data = owner.get_data::<ClientState>().unwrap();
    let metadata = data.security_context.as_ref().unwrap();
    assert_eq!(
        metadata.sandbox_engine.as_deref(),
        Some("org.example.Sandbox")
    );
    assert_eq!(metadata.app_id.as_deref(), Some("app-id"));
    assert_eq!(metadata.instance_id.as_deref(), Some("instance-1"));
    assert_eq!(metadata.creator_client_id, engine.client.id);
    server.place_window(&id, (0, 0).into());
    assert!(server.activate_window(&id));
    assert_eq!(server.keyboard_focus(), Some(&id));
    let mut canvas = scene::Canvas::new((1, 1), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xffff0000]);
    engine.context.destroy();
    engine.manager.destroy();
    engine.client.sync(&mut server);
    engine.client.disconnect(&mut server);
    // Readability without hangup must neither revoke the listener nor busy-loop.
    engine.close.write_all(b"x").unwrap();
    let mut later = Sandboxed::connect(&engine.path);
    later.sync(&mut server);
    assert!(later.globals.lock().unwrap().manager.is_none());
    engine.close.shutdown(Shutdown::Write).unwrap();
    let rejected = Sandboxed::connect(&engine.path);
    server.dispatch().unwrap();
    let read = rejected.queue.prepare_read().unwrap();
    assert!(
        read.read().is_err(),
        "hangup must win over a pending accept"
    );
    child.sync(&mut server);
    assert!(server.window(&id).is_some());
    assert!(UnixStream::connect(&engine.path).is_err());
    server.shutdown().unwrap();
    assert!(server.surfaces().next().is_none());
}

#[test]
fn anonymous_contexts_stay_restricted_and_pipe_hangup_retires_the_listener() {
    let mut server = WaylandServer::new().unwrap();
    let mut engine = Engine::new(&mut server);
    let path = engine._directory.path().join("anonymous");
    let listener = UnixListener::bind(&path).unwrap();
    let (reader, writer) = rustix::pipe::pipe().unwrap();
    let context = engine.manager.create_listener(
        listener.as_fd(),
        reader.as_fd(),
        &engine.client.queue.handle(),
        (),
    );
    context.commit();
    engine.client.sync(&mut server);
    drop(listener);
    drop(reader);
    let mut child = Sandboxed::connect(&path);
    child.sync(&mut server);
    assert!(child.globals.lock().unwrap().manager.is_none());
    drop(writer);
    server.dispatch().unwrap();
    assert!(UnixStream::connect(&path).is_err());
    child.sync(&mut server);
}

#[test]
fn context_listener_readiness_wakes_the_outer_calloop_source_and_shutdown_retires_it() {
    use smithay::reexports::calloop::{Dispatcher, EventLoop, PostAction};
    let mut server = WaylandServer::new().unwrap();
    let mut engine = Engine::new(&mut server);
    engine.commit(&mut server);
    let mut loop_ = EventLoop::<usize>::try_new().unwrap();
    let source = Dispatcher::new(WaylandSource::new(server).unwrap(), |_, _, calls| {
        *calls += 1;
        Ok(PostAction::Continue)
    });
    loop_.handle().register_dispatcher(source.clone()).unwrap();
    let mut calls = 0;
    let mut child = Sandboxed::connect(&engine.path);
    child.sync_with(|| {
        loop_.dispatch(Duration::from_secs(2), &mut calls).unwrap();
    });
    assert!(child.probe.compositor.is_some());
    let idle = calls;
    loop_.dispatch(Duration::ZERO, &mut calls).unwrap();
    assert_eq!(calls, idle);
    engine.close.shutdown(Shutdown::Write).unwrap();
    loop_.dispatch(Duration::from_secs(2), &mut calls).unwrap();
    assert!(UnixStream::connect(&engine.path).is_err());
    source.as_source_mut().server_mut().shutdown().unwrap();
    assert!(UnixStream::connect(&engine.path).is_err());
}

#[test]
fn invalid_context_descriptors_and_metadata_requests_disconnect_only_the_sender() {
    let mut server = WaylandServer::new().unwrap();
    let mut good = TestClient::connect(&mut server);
    let mut unused = Engine::new(&mut server);
    unused.context.destroy();
    unused.client.sync(&mut server);
    assert!(UnixStream::connect(&unused.path).is_err());
    let engine = Engine::new(&mut server);
    let listener = UnixListener::bind(engine._directory.path().join("invalid-close")).unwrap();
    let file = tempfile::tempfile().unwrap();
    let invalid_close = engine.manager.create_listener(
        listener.as_fd(),
        file.as_fd(),
        &engine.client.queue.handle(),
        (),
    );
    invalid_close.commit();
    resource_error(&engine.client, &mut server);
    assert!(engine.client.data.upgrade().is_none());
    good.sync(&mut server);
    for non_socket in [false, true] {
        let engine = Engine::new(&mut server);
        let (connected, close) = UnixStream::pair().unwrap();
        let file = tempfile::tempfile().unwrap();
        let fd = if non_socket {
            file.as_fd()
        } else {
            connected.as_fd()
        };
        let _context =
            engine
                .manager
                .create_listener(fd, close.as_fd(), &engine.client.queue.handle(), ());
        let error = protocol_error(&engine.client, &mut server);
        assert_eq!(error.object_interface, "wp_security_context_manager_v1");
        assert_eq!(error.code, manager::Error::InvalidListenFd as u32);
        assert!(engine.client.data.upgrade().is_none());
        good.sync(&mut server);
    }
    let engine = Engine::new(&mut server);
    engine.context.set_app_id("second".into());
    let error = protocol_error(&engine.client, &mut server);
    assert_eq!(error.code, context::Error::AlreadySet as u32);
    assert!(UnixStream::connect(&engine.path).is_err());
    let mut engine = Engine::new(&mut server);
    engine.commit(&mut server);
    engine.context.set_instance_id("changed".into());
    let error = protocol_error(&engine.client, &mut server);
    assert_eq!(error.code, context::Error::AlreadyUsed as u32);
    let mut child = Sandboxed::connect(&engine.path);
    child.sync(&mut server);
    engine.close.shutdown(Shutdown::Write).unwrap();
    good.sync(&mut server);
}

#[test]
fn context_capacity_is_released_by_close_signals_and_shutdown_preserves_engine_owned_paths() {
    let mut server = WaylandServer::new().unwrap();
    let pending = Engine::new(&mut server);
    for index in 0..64 {
        let listener =
            UnixListener::bind(pending._directory.path().join(format!("pending-{index}"))).unwrap();
        let (peer, close) = UnixStream::pair().unwrap();
        let _context = pending.manager.create_listener(
            listener.as_fd(),
            close.as_fd(),
            &pending.client.queue.handle(),
            (),
        );
        drop(peer);
    }
    resource_error(&pending.client, &mut server);
    assert!(pending.client.data.upgrade().is_none());
    let mut engine = Engine::new(&mut server);
    engine.commit(&mut server);
    let mut peers = Vec::new();
    for index in 0..64 {
        let listener =
            UnixListener::bind(engine._directory.path().join(format!("context-{index}"))).unwrap();
        let (peer, close) = UnixStream::pair().unwrap();
        let context = engine.manager.create_listener(
            listener.as_fd(),
            close.as_fd(),
            &engine.client.queue.handle(),
            (),
        );
        context.commit();
        peers.push(peer);
    }
    resource_error(&engine.client, &mut server);
    assert!(engine.client.data.upgrade().is_none());
    drop(peers);
    engine.close.shutdown(Shutdown::Write).unwrap();
    server.dispatch().unwrap();
    let mut replacement = Engine::new(&mut server);
    replacement.commit(&mut server);
    let mut child = Sandboxed::connect(&replacement.path);
    child.sync(&mut server);
    assert!(child.probe.compositor.is_some());
    server.shutdown().unwrap();
    assert!(
        replacement.path.exists(),
        "socket paths belong to the sandbox engine"
    );
    assert!(UnixStream::connect(&replacement.path).is_err());
    assert!(replacement.client.data.upgrade().is_none());
}
