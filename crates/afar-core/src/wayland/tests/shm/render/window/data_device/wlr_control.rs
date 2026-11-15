use super::*;
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self as device, ZwlrDataControlDeviceV1 as Device},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as Manager,
    zwlr_data_control_offer_v1::{self as offer, ZwlrDataControlOfferV1 as Offer},
    zwlr_data_control_source_v1::{self as source, ZwlrDataControlSourceV1 as Source},
};

struct Registry {
    version: u32,
    manager: Option<Manager>,
}
type Global = Arc<Mutex<Registry>>;
type Mimes = Arc<Mutex<Vec<String>>>;

#[derive(Default)]
struct Events {
    clipboard: Option<Offer>,
    primary: Option<Offer>,
    clipboard_updates: usize,
    primary_updates: usize,
    finished: usize,
}
type Log = Arc<Mutex<Events>>;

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
            && interface == "zwlr_data_control_manager_v1"
        {
            assert_eq!(version, 2);
            let mut global = global.lock().unwrap();
            global.manager = Some(registry.bind(name, global.version, qh, ()));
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
}

impl Control {
    fn new(server: &mut WaylandServer, version: u32) -> Self {
        let mut client = TestClient::connect(server);
        let global = Arc::new(Mutex::new(Registry {
            version,
            manager: None,
        }));
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), global.clone());
        client.sync(server);
        let manager = global.lock().unwrap().manager.clone().unwrap();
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
        }
    }

    fn source(&self) -> (Source, SourceLog) {
        let log = SourceLog::default();
        let source = self
            .manager
            .create_data_source(&self.client.queue.handle(), log.clone());
        source.offer("text/plain".into());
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

#[test]
fn wlr_and_ext_controls_share_both_selections_and_transfer_to_focused_applications() {
    let mut server = server();
    let mut ext = control::Control::new(&mut server);
    let (clipboard, clipboard_log) = ext.source(&["text/plain", "text/uri-list"]);
    let (selected, primary_log) = ext.source(&["text/plain"]);
    ext.device.set_selection(Some(&clipboard));
    ext.device.set_primary_selection(Some(&selected));
    ext.client.sync(&mut server);

    let mut wlr = Control::new(&mut server, 2);
    let old_clipboard = wlr.log.lock().unwrap().clipboard.clone().unwrap();
    let old_primary = wlr.log.lock().unwrap().primary.clone().unwrap();
    assert_eq!(
        *old_clipboard.data::<Mimes>().unwrap().lock().unwrap(),
        ["text/plain", "text/uri-list"]
    );
    for (offer, log, bytes) in [
        (&old_clipboard, &clipboard_log, "剪贴板".as_bytes()),
        (&old_primary, &primary_log, b"primary".as_slice()),
    ] {
        let mut reader = receive(offer, "text/plain");
        wlr.client.sync(&mut server);
        ext.client.sync(&mut server);
        control::reply(log, "text/plain", &mut reader, bytes);
    }
    let mut app = App::new(&mut server, (0, 0));
    let primary = primary::Primary::bind(&mut app, &mut server);
    app.focus(&mut server);
    wlr.client.sync(&mut server);
    assert_eq!(wlr.log.lock().unwrap().clipboard_updates, 1);
    assert_eq!(wlr.log.lock().unwrap().primary_updates, 1);

    let (saved, saved_log) = wlr.source();
    let (saved_primary, saved_primary_log) = wlr.source();
    wlr.device.set_selection(Some(&saved));
    wlr.device.set_primary_selection(Some(&saved_primary));
    wlr.client.sync(&mut server);
    ext.client.sync(&mut server);
    app.client.sync(&mut server);
    assert_eq!(clipboard_log.lock().unwrap().cancelled, 1);
    assert_eq!(primary_log.lock().unwrap().cancelled, 1);
    assert_eq!(server.keyboard_focus(), Some(&app.id));

    let ext_clipboard = ext.log.lock().unwrap().clipboard.clone().unwrap();
    let ext_primary = ext.log.lock().unwrap().primary.clone().unwrap();
    for (offer, log, bytes) in [
        (&ext_clipboard, &saved_log, b"wlr clipboard".as_slice()),
        (&ext_primary, &saved_primary_log, b"wlr primary".as_slice()),
    ] {
        let mut reader = control::receive(offer, "text/plain");
        ext.client.sync(&mut server);
        wlr.client.sync(&mut server);
        control::reply(log, "text/plain", &mut reader, bytes);
    }
    let mut reader = super::receive(&app.offer(), "text/plain");
    let mut primary_reader = primary::receive(&primary.offer(), "text/plain");
    app.client.sync(&mut server);
    wlr.client.sync(&mut server);
    control::reply(&saved_log, "text/plain", &mut reader, b"app clipboard");
    control::reply(
        &saved_primary_log,
        "text/plain",
        &mut primary_reader,
        b"app primary",
    );
    for (offer, mime) in [(&old_clipboard, "text/plain"), (&old_primary, "text/plain")] {
        let mut reader = receive(offer, mime);
        wlr.client.sync(&mut server);
        ext.client.sync(&mut server);
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    }
    let current = wlr.log.lock().unwrap().clipboard.clone().unwrap();
    let mut invalid = receive(&current, "image/png");
    wlr.client.sync(&mut server);
    assert_eq!(invalid.read(&mut [0]).unwrap(), 0);
    assert!(saved_log.lock().unwrap().sends.is_empty());

    wlr.device.set_selection(None);
    wlr.client.sync(&mut server);
    ext.client.sync(&mut server);
    app.client.sync(&mut server);
    assert!(ext.log.lock().unwrap().clipboard.is_none());
    assert!(app.log.lock().unwrap().selection.is_none());
    assert!(primary.log.lock().unwrap().is_some());
    assert_eq!(saved_log.lock().unwrap().cancelled, 1);
    saved_primary.destroy();
    wlr.client.sync(&mut server);
    ext.client.sync(&mut server);
    app.client.sync(&mut server);
    assert!(ext.log.lock().unwrap().primary.is_none());
    assert!(primary.log.lock().unwrap().is_none());
    let (next_primary, _) = wlr.source();
    wlr.device.set_primary_selection(Some(&next_primary));
    wlr.client.sync(&mut server);
    ext.client.sync(&mut server);
    assert!(ext.log.lock().unwrap().primary.is_some());
    wlr.client.disconnect(&mut server);
    ext.client.sync(&mut server);
    app.client.sync(&mut server);
    assert!(ext.log.lock().unwrap().primary.is_none());
    assert!(primary.log.lock().unwrap().is_none());
}

#[test]
fn wlr_v1_omits_primary_events_and_device_destruction_preserves_owned_sources() {
    for version in [1, 2] {
        let mut server = server();
        let mut wlr = Control::new(&mut server, version);
        let mut ext = control::Control::new(&mut server);
        let (selected, _) = ext.source(&["text/plain"]);
        ext.device.set_primary_selection(Some(&selected));
        ext.client.sync(&mut server);
        wlr.client.sync(&mut server);
        assert_eq!(
            wlr.log.lock().unwrap().primary_updates,
            if version == 1 { 0 } else { 2 }
        );
        let (source, log) = wlr.source();
        wlr.manager.destroy();
        wlr.device.set_selection(Some(&source));
        wlr.client.sync(&mut server);
        ext.client.sync(&mut server);
        let old = wlr.log.lock().unwrap().clipboard.clone().unwrap();
        wlr.device.destroy();
        wlr.client.sync(&mut server);
        let mut retired = receive(&old, "text/plain");
        wlr.client.sync(&mut server);
        assert_eq!(retired.read(&mut [0]).unwrap(), 0);
        assert!(log.lock().unwrap().sends.is_empty());
        let offer = ext.log.lock().unwrap().clipboard.clone().unwrap();
        let mut reader = control::receive(&offer, "text/plain");
        ext.client.sync(&mut server);
        wlr.client.sync(&mut server);
        control::reply(&log, "text/plain", &mut reader, b"source survives");
        let before = wlr.log.lock().unwrap().clipboard_updates;
        let (replacement, _) = ext.source(&["text/plain"]);
        ext.device.set_selection(Some(&replacement));
        ext.client.sync(&mut server);
        wlr.client.sync(&mut server);
        assert_eq!(log.lock().unwrap().cancelled, 1);
        source.destroy();
        wlr.client.sync(&mut server);
        ext.client.sync(&mut server);
        assert!(ext.log.lock().unwrap().clipboard.is_some());
        assert_eq!(wlr.log.lock().unwrap().clipboard_updates, before);
        assert_eq!(wlr.log.lock().unwrap().finished, 0);
    }
}

#[test]
fn wlr_sources_reject_reuse_and_late_mime_changes_without_disrupting_other_clients() {
    for case in 0..4 {
        let mut server = server();
        let mut wlr = Control::new(&mut server, 2);
        let mut healthy = control::Control::new(&mut server);
        let (source, _) = wlr.source();
        if case == 1 {
            wlr.device.set_primary_selection(Some(&source));
        } else {
            wlr.device.set_selection(Some(&source));
        }
        wlr.client.sync(&mut server);
        let (interface, code) = match case {
            0 | 1 => {
                source.offer("image/png".into());
                (
                    "zwlr_data_control_source_v1",
                    source::Error::InvalidOffer as u32,
                )
            }
            2 => {
                wlr.device.set_primary_selection(Some(&source));
                (
                    "zwlr_data_control_device_v1",
                    device::Error::UsedSource as u32,
                )
            }
            3 => {
                let second = wlr.manager.get_data_device(
                    wlr.client.probe.seat.as_ref().unwrap(),
                    &wlr.client.queue.handle(),
                    Log::default(),
                );
                wlr.client.sync(&mut server);
                second.set_selection(Some(&source));
                (
                    "zwlr_data_control_device_v1",
                    device::Error::UsedSource as u32,
                )
            }
            _ => unreachable!(),
        };
        rejected(&mut wlr.client, &mut server, interface, code);
        healthy.client.sync(&mut server);
        assert!(healthy.log.lock().unwrap().clipboard.is_none());
        assert!(healthy.log.lock().unwrap().primary.is_none());
    }
}
