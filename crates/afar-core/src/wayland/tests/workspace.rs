use super::*;
use std::{
    os::unix::net::UnixListener,
    sync::{Arc, Mutex},
};
use wayland_client::{
    backend::ObjectId as ClientObjectId,
    event_created_child,
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1 as group, ext_workspace_handle_v1 as handle,
    ext_workspace_manager_v1 as manager,
};
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1 as sec_ctx;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct WorkspaceStateSnapshot {
    id: Option<String>,
    name: Option<String>,
    coordinates: Vec<u32>,
    state: u32,
    capabilities: u32,
    removed: bool,
}

#[derive(Debug, Default)]
struct GroupEvents {
    capabilities: Vec<u32>,
    output_enters: Vec<wl_output::WlOutput>,
    output_leaves: Vec<wl_output::WlOutput>,
    workspace_enters: Vec<ClientObjectId>,
    workspace_leaves: Vec<ClientObjectId>,
    removed: usize,
}

#[derive(Default)]
struct WorkspaceLog {
    manager_global_found: bool,
    manager: Option<manager::ExtWorkspaceManagerV1>,
    security_manager: Option<sec_ctx::WpSecurityContextManagerV1>,
    groups: Vec<group::ExtWorkspaceGroupHandleV1>,
    handles: Vec<handle::ExtWorkspaceHandleV1>,
    done_count: usize,
    finished: usize,
    outputs: Vec<wl_output::WlOutput>,
}

type SharedLog = Arc<Mutex<WorkspaceLog>>;
type SharedGroup = Arc<Mutex<GroupEvents>>;
type SharedWs = Arc<Mutex<WorkspaceStateSnapshot>>;

impl Dispatch<wl_registry::WlRegistry, SharedLog> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &SharedLog,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_output" {
                let output: wl_output::WlOutput = registry.bind(name, 1, queue, ());
                log.lock().unwrap().outputs.push(output);
            } else if interface == "ext_workspace_manager_v1" {
                assert_eq!(version, 1);
                let manager: manager::ExtWorkspaceManagerV1 =
                    registry.bind(name, 1, queue, log.clone());
                let mut guard = log.lock().unwrap();
                guard.manager_global_found = true;
                guard.manager = Some(manager);
            } else if interface == "wp_security_context_manager_v1" {
                let mgr: sec_ctx::WpSecurityContextManagerV1 = registry.bind(name, 1, queue, ());
                log.lock().unwrap().security_manager = Some(mgr);
            }
        }
    }
}

impl Dispatch<manager::ExtWorkspaceManagerV1, SharedLog> for Probe {
    fn event(
        _: &mut Self,
        _: &manager::ExtWorkspaceManagerV1,
        event: manager::Event,
        log: &SharedLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut guard = log.lock().unwrap();
        match event {
            manager::Event::WorkspaceGroup { workspace_group } => {
                guard.groups.push(workspace_group);
            }
            manager::Event::Workspace { workspace } => {
                guard.handles.push(workspace);
            }
            manager::Event::Done => {
                guard.done_count += 1;
            }
            manager::Event::Finished => {
                guard.finished += 1;
            }
            _ => unreachable!(),
        }
    }

    event_created_child!(
        Probe,
        manager::ExtWorkspaceManagerV1,
        [
            0 => (group::ExtWorkspaceGroupHandleV1, SharedGroup::default()),
            1 => (handle::ExtWorkspaceHandleV1, SharedWs::default()),
        ]
    );
}

impl Dispatch<group::ExtWorkspaceGroupHandleV1, SharedGroup> for Probe {
    fn event(
        _: &mut Self,
        _: &group::ExtWorkspaceGroupHandleV1,
        event: group::Event,
        group_log: &SharedGroup,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut guard = group_log.lock().unwrap();
        match event {
            group::Event::Capabilities { capabilities } => {
                guard.capabilities.push(capabilities.into());
            }
            group::Event::OutputEnter { output } => {
                guard.output_enters.push(output);
            }
            group::Event::OutputLeave { output } => {
                guard.output_leaves.push(output);
            }
            group::Event::WorkspaceEnter { workspace } => {
                guard.workspace_enters.push(workspace.id());
            }
            group::Event::WorkspaceLeave { workspace } => {
                guard.workspace_leaves.push(workspace.id());
            }
            group::Event::Removed => {
                guard.removed += 1;
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<handle::ExtWorkspaceHandleV1, SharedWs> for Probe {
    fn event(
        _: &mut Self,
        _: &handle::ExtWorkspaceHandleV1,
        event: handle::Event,
        ws: &SharedWs,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut ws = ws.lock().unwrap();
        match event {
            handle::Event::Id { id } => ws.id = Some(id),
            handle::Event::Name { name } => ws.name = Some(name),
            handle::Event::Coordinates { coordinates } => {
                ws.coordinates = coordinates
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&chunk| u32::from_ne_bytes(chunk))
                    .collect();
            }
            handle::Event::State { state } => {
                ws.state = state.into();
            }
            handle::Event::Capabilities { capabilities } => {
                ws.capabilities = capabilities.into();
            }
            handle::Event::Removed => {
                ws.removed = true;
            }
            _ => unreachable!(),
        }
    }
}

struct WorkspaceWatcher {
    client: TestClient,
    log: SharedLog,
}

impl WorkspaceWatcher {
    fn new(server: &mut WaylandServer) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let mut client = TestClient::from_sockets(server, server_socket, socket);
        let log = SharedLog::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), log.clone());
        client.sync(server);
        client.sync(server);
        Self { client, log }
    }

    fn sync(&mut self, server: &mut WaylandServer) {
        self.client.sync(server);
    }

    fn manager(&self) -> manager::ExtWorkspaceManagerV1 {
        self.log.lock().unwrap().manager.clone().unwrap()
    }

    fn group(&self) -> group::ExtWorkspaceGroupHandleV1 {
        self.log.lock().unwrap().groups[0].clone()
    }

    fn group_events(&self) -> Arc<Mutex<GroupEvents>> {
        self.group().data::<SharedGroup>().unwrap().clone()
    }

    fn handles(&self) -> Vec<handle::ExtWorkspaceHandleV1> {
        self.log.lock().unwrap().handles.clone()
    }

    fn snapshot(&self, index: usize) -> WorkspaceStateSnapshot {
        self.handles()[index]
            .data::<SharedWs>()
            .unwrap()
            .lock()
            .unwrap()
            .clone()
    }
}

#[test]
fn ext_workspace_lifecycle_create_activate_remove_and_agent_isolation() {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 60_000,
            size: (800, 600).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    ));
    let output_id = server.output_identity().unwrap();

    let mut watcher = WorkspaceWatcher::new(&mut server);
    let done_after_init = {
        let log = watcher.log.lock().unwrap();
        assert!(log.manager_global_found);
        assert_eq!(log.groups.len(), 1);
        assert_eq!(log.handles.len(), 1);
        assert!(log.done_count >= 1);
        log.done_count
    };
    let group_ev = watcher.group_events();
    {
        let g = group_ev.lock().unwrap();
        assert_eq!(
            g.capabilities,
            vec![u32::from(group::GroupCapabilities::CreateWorkspace)]
        );
        assert_eq!(g.output_enters.len(), 1);
        assert_eq!(g.workspace_enters.len(), 1);
    }
    let ws1 = watcher.snapshot(0);
    assert_eq!(ws1.id.as_deref(), Some("slot-1"));
    assert_eq!(ws1.name.as_deref(), Some("1"));
    assert_eq!(ws1.coordinates, vec![0]);
    assert_eq!(ws1.state, u32::from(handle::State::Active));
    assert_eq!(
        ws1.capabilities,
        u32::from(handle::WorkspaceCapabilities::Activate)
    );

    // Creating an isolated Agent space must never expose it over ext-workspace-v1.
    let _agent_space = server.create_agent_space("worker-1");
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 1);
    assert_eq!(watcher.log.lock().unwrap().done_count, done_after_init);

    // Request creating workspace "2" via ext_workspace_group_handle_v1 + commit.
    watcher.group().create_workspace("2".into());
    watcher.manager().commit();
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 2);
    assert_eq!(watcher.log.lock().unwrap().done_count, done_after_init + 1);
    let ws2 = watcher.snapshot(1);
    assert_eq!(ws2.id.as_deref(), Some("slot-2"));
    assert_eq!(ws2.name.as_deref(), Some("2"));
    assert_eq!(ws2.coordinates, vec![1]);
    assert_eq!(ws2.state, 0);
    assert_eq!(
        ws2.capabilities,
        (handle::WorkspaceCapabilities::Activate | handle::WorkspaceCapabilities::Remove).bits()
    );
    assert_eq!(group_ev.lock().unwrap().workspace_enters.len(), 2);

    // Activate workspace 2 atomically via activate + commit.
    let initial_space = server.active_space();
    watcher.handles()[1].activate();
    watcher.manager().commit();
    watcher.sync(&mut server);
    assert_ne!(server.active_space(), initial_space);
    assert_eq!(watcher.snapshot(0).state, 0);
    assert_eq!(
        watcher.snapshot(0).capabilities,
        (handle::WorkspaceCapabilities::Activate | handle::WorkspaceCapabilities::Remove).bits()
    );
    assert_eq!(watcher.snapshot(1).state, u32::from(handle::State::Active));
    assert_eq!(
        watcher.snapshot(1).capabilities,
        u32::from(handle::WorkspaceCapabilities::Activate)
    );

    // Switch back to workspace 1, then remove empty workspace 2 via remove + commit.
    watcher.handles()[0].activate();
    watcher.manager().commit();
    watcher.sync(&mut server);
    assert_eq!(server.active_space(), initial_space);
    watcher.handles()[1].remove();
    watcher.manager().commit();
    watcher.sync(&mut server);
    assert!(watcher.snapshot(1).removed);
    assert_eq!(group_ev.lock().unwrap().workspace_leaves.len(), 1);
    assert_eq!(
        group_ev.lock().unwrap().workspace_leaves[0],
        watcher.handles()[1].id()
    );

    // Removing the output emits output_leave on the group.
    assert!(server.remove_output(&output_id));
    watcher.sync(&mut server);
    assert_eq!(group_ev.lock().unwrap().output_leaves.len(), 1);

    // Inactive seat/session rejects workspace creation/switching requests.
    server.set_input_active(false);
    watcher.group().create_workspace("3".into());
    watcher.manager().commit();
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 2);

    // Stop emits finished and retires the manager cleanly.
    watcher.manager().stop();
    watcher.sync(&mut server);
    assert_eq!(watcher.log.lock().unwrap().finished, 1);
}

#[test]
fn restricted_security_context_clients_do_not_see_ext_workspace_manager() {
    let mut server = WaylandServer::new().unwrap();
    let mut host = TestClient::connect(&mut server);
    let host_log = SharedLog::default();
    host.connection
        .display()
        .get_registry(&host.queue.handle(), host_log.clone());
    host.sync(&mut server);

    let sec_mgr = host_log.lock().unwrap().security_manager.clone().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wayland");
    let _listener = UnixListener::bind(&path).unwrap();
    let (_close_tx, close_rx) = UnixStream::pair().unwrap();
    let context = sec_mgr.create_listener(
        _listener.as_fd(),
        close_rx.as_fd(),
        &host.queue.handle(),
        (),
    );
    context.commit();
    host.sync(&mut server);

    let stream = UnixStream::connect(&path).unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue = conn.new_event_queue();
    let mut probe = Probe::default();
    let sandbox_log = SharedLog::default();
    conn.display()
        .get_registry(&queue.handle(), sandbox_log.clone());
    roundtrip(&conn, &mut queue, &mut probe, || {
        server.dispatch().unwrap();
    });
    assert!(!sandbox_log.lock().unwrap().manager_global_found);
}
