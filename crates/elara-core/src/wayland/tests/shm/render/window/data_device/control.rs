use super::*;
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self as device, ExtDataControlDeviceV1 as Device},
    ext_data_control_manager_v1::ExtDataControlManagerV1 as Manager,
    ext_data_control_offer_v1::{self as offer, ExtDataControlOfferV1 as Offer},
    ext_data_control_source_v1::{self as source, ExtDataControlSourceV1 as Source},
};

#[derive(Default)]
struct ControlGlobal {
    name: Option<u32>,
    manager: Option<Manager>,
}
type Global = Arc<Mutex<ControlGlobal>>;
type Mimes = Arc<Mutex<Vec<String>>>;

#[derive(Default)]
struct ControlEvents {
    clipboard: Option<Offer>,
    primary: Option<Offer>,
    clipboard_updates: usize,
    primary_updates: usize,
    finished: usize,
}
type Log = Arc<Mutex<ControlEvents>>;

impl Dispatch<wl_registry::WlRegistry, Global> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &Global,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "ext_data_control_manager_v1"
        {
            assert_eq!(version, 1);
            let mut global = global.lock().unwrap();
            global.name = Some(name);
            global.manager = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);

impl Dispatch<Device, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &Device,
        event: device::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            device::Event::Selection { id } => {
                log.clipboard = id;
                log.clipboard_updates += 1;
            }
            device::Event::PrimarySelection { id } => {
                log.primary = id;
                log.primary_updates += 1;
            }
            device::Event::Finished => log.finished += 1,
            device::Event::DataOffer { .. } => (),
            _ => unreachable!(),
        }
    }
    event_created_child!(Probe, Device, [0 => (Offer, Mimes::default())]);
}

impl Dispatch<Offer, Mimes> for Probe {
    fn event(
        _: &mut Self,
        _: &Offer,
        event: offer::Event,
        log: &Mimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let offer::Event::Offer { mime_type } = event {
            log.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<Source, SourceLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Source,
        event: source::Event,
        log: &SourceLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            source::Event::Send { mime_type, fd } => log.sends.push((mime_type, fd)),
            source::Event::Cancelled => log.cancelled += 1,
            _ => unreachable!(),
        }
    }
}

struct Control {
    client: TestClient,
    manager: Manager,
    device: Device,
    log: Log,
    name: u32,
}

fn bind(client: &mut TestClient, server: &mut WaylandServer) -> Global {
    let global = Global::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    global
}

impl Control {
    fn new(server: &mut WaylandServer) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let mut client = TestClient::from_sockets(server, server_socket, socket, ClientRole::Shell);
        let global = bind(&mut client, server);
        let global = global.lock().unwrap();
        let manager = global.manager.clone().unwrap();
        let log = Log::default();
        let device = manager.get_data_device(
            client.probe.seat.as_ref().unwrap(),
            &client.queue.handle(),
            log.clone(),
        );
        client.sync(server);
        Self {
            client,
            manager,
            device,
            log,
            name: global.name.unwrap(),
        }
    }

    fn source(&self, mimes: &[&str]) -> (Source, SourceLog) {
        let log = SourceLog::default();
        let source = self
            .manager
            .create_data_source(&self.client.queue.handle(), log.clone());
        for mime in mimes {
            source.offer((*mime).into());
        }
        (source, log)
    }
}

fn receive(offer: &Offer, mime: &str) -> UnixStream {
    let (reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive(mime.into(), writer.as_fd());
    reader
}

fn reply(log: &SourceLog, mime: &str, reader: &mut UnixStream, bytes: &[u8]) {
    let (requested, fd) = log.lock().unwrap().sends.pop().unwrap();
    assert_eq!(requested, mime);
    let mut writer = File::from(fd);
    writer.write_all(bytes).unwrap();
    drop(writer);
    let mut received = Vec::new();
    reader.read_to_end(&mut received).unwrap();
    assert_eq!(received, bytes);
}

#[test]
fn data_control_is_shell_only_and_global_id_knowledge_cannot_grant_access() {
    let mut server = server();
    let mut control = Control::new(&mut server);
    let log = control.log.lock().unwrap();
    assert!(log.clipboard.is_none() && log.primary.is_none());
    assert_eq!((log.clipboard_updates, log.primary_updates), (1, 1));
    drop(log);
    for role in [ClientRole::Application, ClientRole::InputMethod] {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let mut other = TestClient::from_sockets(&mut server, server_socket, socket, role);
        assert!(bind(&mut other, &mut server).lock().unwrap().name.is_none());
        let registry = other
            .connection
            .display()
            .get_registry(&other.queue.handle(), ());
        let _: Manager = registry.bind(control.name, 1, &other.queue.handle(), ());
        other.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(other.data.upgrade().is_none());
        assert!(other.queue.blocking_dispatch(&mut other.probe).is_err());
        control.client.sync(&mut server);
    }
}

#[test]
fn unfocused_shell_observes_current_selections_and_can_take_over_both_channels() {
    let mut server = server();
    let mut app = App::new(&mut server, (0, 0));
    let mut receiver = App::new(&mut server, (12, 0));
    let primary = primary::Primary::bind(&mut app, &mut server);
    let target_primary = primary::Primary::bind(&mut receiver, &mut server);
    let serial = app.focus(&mut server);
    let (clipboard, clipboard_log) = app.source(&["text/plain;charset=utf-8", "text/plain"]);
    let (selected, selected_log) = primary.source(&app, &["text/plain"]);
    app.device.set_selection(Some(&clipboard), serial);
    primary.device.set_selection(Some(&selected), serial);
    app.client.sync(&mut server);
    let mut control = Control::new(&mut server);
    let clipboard_offer = control.log.lock().unwrap().clipboard.clone().unwrap();
    assert_eq!(
        *clipboard_offer.data::<Mimes>().unwrap().lock().unwrap(),
        ["text/plain;charset=utf-8", "text/plain"]
    );
    let primary_offer = control.log.lock().unwrap().primary.clone().unwrap();
    receiver.focus(&mut server);
    control.client.sync(&mut server);
    assert_eq!(control.log.lock().unwrap().clipboard_updates, 1);
    assert_eq!(control.log.lock().unwrap().primary_updates, 1);
    let mut clipboard_bytes = receive(&clipboard_offer, "text/plain;charset=utf-8");
    let mut primary_bytes = receive(&primary_offer, "text/plain");
    control.client.sync(&mut server);
    app.client.sync(&mut server);
    reply(
        &clipboard_log,
        "text/plain;charset=utf-8",
        &mut clipboard_bytes,
        "Clipboard 你好".as_bytes(),
    );
    reply(
        &selected_log,
        "text/plain",
        &mut primary_bytes,
        b"Primary selection",
    );
    let (saved, saved_log) = control.source(&["text/plain;charset=utf-8"]);
    let (saved_primary, saved_primary_log) = control.source(&["text/plain"]);
    control.device.set_selection(Some(&saved));
    control.device.set_primary_selection(Some(&saved_primary));
    control.client.sync(&mut server);
    receiver.client.sync(&mut server);
    app.client.sync(&mut server);
    assert_eq!(clipboard_log.lock().unwrap().cancelled, 1);
    assert_eq!(selected_log.lock().unwrap().cancelled, 1);
    assert_eq!(server.keyboard_focus(), Some(&receiver.id));
    let mut reader = super::receive(&receiver.offer(), "text/plain;charset=utf-8");
    let mut primary_reader = primary::receive(&target_primary.offer(), "text/plain");
    receiver.client.sync(&mut server);
    control.client.sync(&mut server);
    reply(
        &saved_log,
        "text/plain;charset=utf-8",
        &mut reader,
        "Clipboard 你好".as_bytes(),
    );
    reply(
        &saved_primary_log,
        "text/plain",
        &mut primary_reader,
        b"Primary selection",
    );
    let mut stale = receive(&clipboard_offer, "text/plain;charset=utf-8");
    control.client.sync(&mut server);
    app.client.sync(&mut server);
    assert_eq!(stale.read(&mut [0]).unwrap(), 0);
    assert!(clipboard_log.lock().unwrap().sends.is_empty());
    app.client.socket.shutdown(Shutdown::Both).unwrap();
    control.client.sync(&mut server);
    receiver.client.sync(&mut server);
    assert!(control.log.lock().unwrap().clipboard.is_some());
    assert!(control.log.lock().unwrap().primary.is_some());
    control.device.set_selection(None);
    control.client.sync(&mut server);
    receiver.client.sync(&mut server);
    assert!(receiver.log.lock().unwrap().selection.is_none());
    assert!(target_primary.log.lock().unwrap().is_some());
    assert_eq!(saved_log.lock().unwrap().cancelled, 1);
    assert_eq!(saved_primary_log.lock().unwrap().cancelled, 0);
}

#[test]
fn control_manager_and_device_lifetimes_do_not_own_the_active_selection_source() {
    let mut server = server();
    let mut control = Control::new(&mut server);
    let mut app = App::new(&mut server, (0, 0));
    let primary = primary::Primary::bind(&mut app, &mut server);
    app.focus(&mut server);
    let (clipboard, clipboard_log) = control.source(&["text/plain"]);
    let (selected, _) = control.source(&["text/plain"]);
    control.manager.destroy();
    control.device.set_selection(Some(&clipboard));
    control.device.set_primary_selection(Some(&selected));
    control.client.sync(&mut server);
    app.client.sync(&mut server);
    let offer = control.log.lock().unwrap().clipboard.clone().unwrap();
    control.device.destroy();
    control.client.sync(&mut server);
    let mut retired = receive(&offer, "text/plain");
    control.client.sync(&mut server);
    assert_eq!(retired.read(&mut [0]).unwrap(), 0);
    assert!(clipboard_log.lock().unwrap().sends.is_empty());
    let current = app.offer();
    let mut reader = super::receive(&current, "text/plain");
    app.client.sync(&mut server);
    control.client.sync(&mut server);
    reply(
        &clipboard_log,
        "text/plain",
        &mut reader,
        b"survives device destruction",
    );
    assert!(primary.log.lock().unwrap().is_some());
    let before = {
        let log = control.log.lock().unwrap();
        (log.clipboard_updates, log.primary_updates)
    };
    let serial = app.focus(&mut server);
    let (replacement, _) = app.source(&["text/plain"]);
    app.device.set_selection(Some(&replacement), serial);
    app.client.sync(&mut server);
    control.client.sync(&mut server);
    assert_eq!(clipboard_log.lock().unwrap().cancelled, 1);
    clipboard.destroy();
    control.client.sync(&mut server);
    app.client.sync(&mut server);
    assert!(app.log.lock().unwrap().selection.is_some());
    let log = control.log.lock().unwrap();
    assert_eq!((log.clipboard_updates, log.primary_updates), before);
    assert_eq!(log.finished, 0);
    drop(log);
    control.client.socket.shutdown(Shutdown::Both).unwrap();
    app.client.sync(&mut server);
    assert!(primary.log.lock().unwrap().is_none());
    assert!(app.log.lock().unwrap().selection.is_some());
}

#[test]
fn control_sources_are_single_use_and_cannot_change_mime_types_after_selection() {
    for case in 0..4 {
        let mut server = server();
        let mut control = Control::new(&mut server);
        let mut healthy = TestClient::connect(&mut server);
        let (source, _) = control.source(&["text/plain"]);
        if case == 1 {
            control.device.set_primary_selection(Some(&source));
        } else {
            control.device.set_selection(Some(&source));
        }
        control.client.sync(&mut server);
        let (interface, code) = match case {
            0 | 1 => {
                source.offer("image/png".into());
                (
                    "ext_data_control_source_v1",
                    source::Error::InvalidOffer as u32,
                )
            }
            2 => {
                control.device.set_primary_selection(Some(&source));
                (
                    "ext_data_control_device_v1",
                    device::Error::UsedSource as u32,
                )
            }
            3 => {
                let second = control.manager.get_data_device(
                    control.client.probe.seat.as_ref().unwrap(),
                    &control.client.queue.handle(),
                    Log::default(),
                );
                control.client.sync(&mut server);
                second.set_selection(Some(&source));
                (
                    "ext_data_control_device_v1",
                    device::Error::UsedSource as u32,
                )
            }
            _ => unreachable!(),
        };
        rejected(&mut control.client, &mut server, interface, code);
        healthy.sync(&mut server);
    }
}
