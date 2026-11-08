use super::*;
use wayland_client::event_created_child;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list,
};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Metadata {
    pub identifier: String,
    pub title: String,
    pub app_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Identifier,
    Title,
    AppId,
    Done,
    Closed,
}

#[derive(Default)]
pub(super) struct HandleEvents {
    pending: Metadata,
    pub states: Vec<Metadata>,
    pub events: Vec<Event>,
}
pub(super) type HandleLog = Arc<Mutex<HandleEvents>>;

#[derive(Default)]
pub(super) struct ListEvents {
    pub manager: Option<wayland_client::Weak<list::ExtForeignToplevelListV1>>,
    pub name: Option<u32>,
    pub handles: Vec<handle::ExtForeignToplevelHandleV1>,
    pub finished: usize,
}
pub(super) type ListLog = Arc<Mutex<ListEvents>>;

impl Dispatch<wl_registry::WlRegistry, ListLog> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &ListLog,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "ext_foreign_toplevel_list_v1"
        {
            assert_eq!(version, 1);
            let manager: list::ExtForeignToplevelListV1 =
                registry.bind(name, 1, queue, log.clone());
            let mut events = log.lock().unwrap();
            events.name = Some(name);
            events.manager = Some(manager.downgrade());
        }
    }
}

impl Dispatch<list::ExtForeignToplevelListV1, ListLog> for Probe {
    fn event(
        _: &mut Self,
        _: &list::ExtForeignToplevelListV1,
        event: list::Event,
        log: &ListLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            list::Event::Toplevel { toplevel } => log.handles.push(toplevel),
            list::Event::Finished => log.finished += 1,
            _ => unreachable!(),
        }
    }
    event_created_child!(Probe, list::ExtForeignToplevelListV1, [0 => (handle::ExtForeignToplevelHandleV1, HandleLog::default())]);
}
impl Dispatch<handle::ExtForeignToplevelHandleV1, HandleLog> for Probe {
    fn event(
        _: &mut Self,
        _: &handle::ExtForeignToplevelHandleV1,
        event: handle::Event,
        log: &HandleLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        assert!(
            !log.events.contains(&Event::Closed),
            "events arrived after closed"
        );
        let event = match event {
            handle::Event::Identifier { identifier } => {
                log.pending.identifier = identifier;
                Event::Identifier
            }
            handle::Event::Title { title } => {
                log.pending.title = title;
                Event::Title
            }
            handle::Event::AppId { app_id } => {
                log.pending.app_id = app_id;
                Event::AppId
            }
            handle::Event::Done => {
                let state = log.pending.clone();
                log.states.push(state);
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
    pub log: ListLog,
}
impl Watcher {
    pub fn new(server: &mut WaylandServer) -> Self {
        Self::with_role(server, ClientRole::Shell)
    }
    pub fn with_role(server: &mut WaylandServer, role: ClientRole) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let mut client = TestClient::from_sockets(server, server_socket, socket, role);
        let log = Self::bind(&client);
        client.sync(server);
        client.sync(server);
        Self { client, log }
    }
    pub fn bind(client: &TestClient) -> ListLog {
        let log = ListLog::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), log.clone());
        log
    }
    pub fn sync(&mut self, server: &mut WaylandServer) {
        self.client.sync(server);
    }
    pub fn handles(&self) -> Vec<handle::ExtForeignToplevelHandleV1> {
        self.log.lock().unwrap().handles.clone()
    }
}

pub(super) fn events(handle: &handle::ExtForeignToplevelHandleV1) -> HandleLog {
    handle.data::<HandleLog>().unwrap().clone()
}
pub(super) fn metadata(handle: &handle::ExtForeignToplevelHandleV1) -> Metadata {
    events(handle)
        .lock()
        .unwrap()
        .states
        .last()
        .unwrap()
        .clone()
}
