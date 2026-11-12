use super::*;
use wayland_client::{backend::ObjectId, event_created_child, protocol::wl_output};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub title: String,
    pub app_id: String,
    pub states: Vec<u32>,
    pub outputs: Vec<ObjectId>,
    pub parent: Option<ObjectId>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Title,
    AppId,
    State,
    Enter,
    Leave,
    Parent,
    Done,
    Closed,
}

#[derive(Default)]
pub(super) struct HandleEvents {
    pending: Snapshot,
    pub snapshots: Vec<Snapshot>,
    pub events: Vec<Event>,
}
type HandleLog = Arc<Mutex<HandleEvents>>;

pub(super) struct Subscription {
    pub version: u32,
    pub name: Option<u32>,
    pub manager: Option<wayland_client::Weak<manager::ZwlrForeignToplevelManagerV1>>,
    pub handles: Vec<handle::ZwlrForeignToplevelHandleV1>,
    pub output_name: Option<u32>,
    pub finished: usize,
}
pub(super) type Log = Arc<Mutex<Subscription>>;

impl Dispatch<wl_registry::WlRegistry, Log> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Log,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut subscription = log.lock().unwrap();
            match interface.as_str() {
                "zwlr_foreign_toplevel_manager_v1" => {
                    assert_eq!(version, 3);
                    subscription.name = Some(name);
                    // Do not retain a proxy whose user data owns this same log.
                    let manager: manager::ZwlrForeignToplevelManagerV1 =
                        registry.bind(name, subscription.version, qh, log.clone());
                    subscription.manager = Some(manager.downgrade());
                }
                "wl_output" => subscription.output_name = Some(name),
                _ => (),
            }
        }
    }
}

impl Dispatch<manager::ZwlrForeignToplevelManagerV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &manager::ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            manager::Event::Toplevel { toplevel } => {
                assert_eq!(log.finished, 0);
                log.handles.push(toplevel);
            }
            manager::Event::Finished => log.finished += 1,
            _ => unreachable!(),
        }
    }
    event_created_child!(Probe, manager::ZwlrForeignToplevelManagerV1, [0 => (handle::ZwlrForeignToplevelHandleV1, HandleLog::default())]);
}

impl Dispatch<handle::ZwlrForeignToplevelHandleV1, HandleLog> for Probe {
    fn event(
        _: &mut Self,
        _: &handle::ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        log: &HandleLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        assert!(!log.events.contains(&Event::Closed), "event after closed");
        let event = match event {
            handle::Event::Title { title } => {
                log.pending.title = title;
                Event::Title
            }
            handle::Event::AppId { app_id } => {
                log.pending.app_id = app_id;
                Event::AppId
            }
            handle::Event::State { state } => {
                let (states, remainder) = state.as_chunks::<4>();
                assert!(remainder.is_empty());
                log.pending.states = states
                    .iter()
                    .map(|bytes| u32::from_ne_bytes(*bytes))
                    .collect();
                Event::State
            }
            handle::Event::OutputEnter { output } => {
                assert!(!log.pending.outputs.contains(&output.id()));
                log.pending.outputs.push(output.id());
                Event::Enter
            }
            handle::Event::OutputLeave { output } => {
                assert!(log.pending.outputs.contains(&output.id()));
                log.pending.outputs.retain(|id| *id != output.id());
                Event::Leave
            }
            handle::Event::Parent { parent } => {
                log.pending.parent = parent.map(|parent| parent.id());
                Event::Parent
            }
            handle::Event::Done => {
                let snapshot = log.pending.clone();
                log.snapshots.push(snapshot);
                Event::Done
            }
            handle::Event::Closed => Event::Closed,
            _ => unreachable!(),
        };
        log.events.push(event);
    }
}

pub(super) struct Watcher {
    pub client: TestClient,
    pub registry: wl_registry::WlRegistry,
    pub log: Log,
}

impl Watcher {
    pub fn new(server: &mut WaylandServer) -> Self {
        Self::with_role(server, ClientRole::Shell, 3)
    }
    pub fn with_role(server: &mut WaylandServer, role: ClientRole, version: u32) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let mut client = TestClient::from_sockets(server, server_socket, socket, role);
        let (registry, log) = Self::bind(&client, version);
        client.sync(server);
        client.sync(server);
        Self {
            client,
            registry,
            log,
        }
    }
    pub fn bind(client: &TestClient, version: u32) -> (wl_registry::WlRegistry, Log) {
        let log = Arc::new(Mutex::new(Subscription {
            version,
            name: None,
            manager: None,
            handles: Vec::new(),
            output_name: None,
            finished: 0,
        }));
        let registry = client
            .connection
            .display()
            .get_registry(&client.queue.handle(), log.clone());
        (registry, log)
    }
    pub fn sync(&mut self, server: &mut WaylandServer) {
        self.client.sync(server);
    }
    pub fn handles(&self) -> Vec<handle::ZwlrForeignToplevelHandleV1> {
        self.log.lock().unwrap().handles.clone()
    }
    pub fn output(&self) -> wl_output::WlOutput {
        self.registry.bind(
            self.log.lock().unwrap().output_name.unwrap(),
            4,
            &self.client.queue.handle(),
            (),
        )
    }
}

pub(super) fn events(handle: &handle::ZwlrForeignToplevelHandleV1) -> HandleLog {
    handle.data::<HandleLog>().unwrap().clone()
}
pub(super) fn snapshot(handle: &handle::ZwlrForeignToplevelHandleV1) -> Snapshot {
    events(handle)
        .lock()
        .unwrap()
        .snapshots
        .last()
        .unwrap()
        .clone()
}
