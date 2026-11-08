use super::*;
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1 as Manager,
    zwp_primary_selection_device_v1::{self as device, ZwpPrimarySelectionDeviceV1 as Device},
    zwp_primary_selection_offer_v1::{self as offer, ZwpPrimarySelectionOfferV1 as Offer},
    zwp_primary_selection_source_v1::{self as source, ZwpPrimarySelectionSourceV1 as Source},
};

type ManagerSlot = Arc<Mutex<Option<Manager>>>;
type PrimaryLog = Arc<Mutex<Option<Offer>>>;
type MimeLog = Arc<Mutex<Vec<String>>>;

impl Dispatch<wl_registry::WlRegistry, ManagerSlot> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        manager: &ManagerSlot,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_primary_selection_device_manager_v1"
        {
            assert_eq!(version, 1);
            *manager.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);

impl Dispatch<Device, PrimaryLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Device,
        event: device::Event,
        log: &PrimaryLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let device::Event::Selection { id } = event {
            *log.lock().unwrap() = id;
        }
    }
    event_created_child!(Probe, Device, [0 => (Offer, MimeLog::default())]);
}

impl Dispatch<Offer, MimeLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Offer,
        event: offer::Event,
        mimes: &MimeLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let offer::Event::Offer { mime_type } = event {
            mimes.lock().unwrap().push(mime_type);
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

pub(super) struct Primary {
    manager: Manager,
    pub(super) device: Device,
    pub(super) log: PrimaryLog,
}

impl Primary {
    pub(super) fn bind(app: &mut App, server: &mut WaylandServer) -> Self {
        let manager = ManagerSlot::default();
        app.client
            .connection
            .display()
            .get_registry(&app.client.queue.handle(), manager.clone());
        app.client.sync(server);
        let manager = manager.lock().unwrap().clone().unwrap();
        let log = PrimaryLog::default();
        let device = manager.get_device(
            app.client.probe.seat.as_ref().unwrap(),
            &app.client.queue.handle(),
            log.clone(),
        );
        app.client.sync(server);
        Self {
            manager,
            device,
            log,
        }
    }

    pub(super) fn source(&self, app: &App, mimes: &[&str]) -> (Source, SourceLog) {
        let log = SourceLog::default();
        let source = self
            .manager
            .create_source(&app.client.queue.handle(), log.clone());
        for mime in mimes {
            source.offer((*mime).into());
        }
        (source, log)
    }

    pub(super) fn offer(&self) -> Offer {
        self.log.lock().unwrap().clone().unwrap()
    }
}

pub(super) fn receive(offer: &Offer, mime: &str) -> UnixStream {
    let (reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive(mime.into(), writer.as_fd());
    reader
}

#[test]
fn primary_selection_requires_focused_input_and_remains_independent_of_clipboard() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let pa = Primary::bind(&mut a, &mut server);
    let pb = Primary::bind(&mut b, &mut server);
    let serial = a.focus(&mut server);
    let (clipboard, clip_log) = a.source(&["text/plain"]);
    a.device.set_selection(Some(&clipboard), serial);
    let (selection, log) = pa.source(&a, &["text/plain;charset=utf-8", "text/plain"]);
    pa.device
        .set_selection(Some(&selection), serial.wrapping_add(500));
    a.client.sync(&mut server);
    assert!(
        pa.log.lock().unwrap().is_none(),
        "forged serial must not set primary selection"
    );
    pa.device.set_selection(Some(&selection), serial);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(pb.log.lock().unwrap().is_none());
    let bserial = b.focus(&mut server);
    a.client.sync(&mut server);
    assert!(
        pa.log.lock().unwrap().is_none(),
        "focus loss must clear the old client's offer"
    );
    let current = pb.offer();
    assert_eq!(
        *current.data::<MimeLog>().unwrap().lock().unwrap(),
        ["text/plain;charset=utf-8", "text/plain"]
    );
    let mut reader = receive(&current, "text/plain;charset=utf-8");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let (mime, fd) = log.lock().unwrap().sends.pop().unwrap();
    assert_eq!(mime, "text/plain;charset=utf-8");
    let mut writer = File::from(fd);
    writer.write_all("Primary Δ selection".as_bytes()).unwrap();
    drop(writer);
    let mut bytes = String::new();
    reader.read_to_string(&mut bytes).unwrap();
    assert_eq!(bytes, "Primary Δ selection");

    let clip_offer = b.offer();
    let mut reader = super::receive(&clip_offer, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let (_, fd) = clip_log.lock().unwrap().sends.pop().unwrap();
    let mut writer = File::from(fd);
    writer.write_all(b"Separate clipboard").unwrap();
    drop(writer);
    let mut bytes = String::new();
    reader.read_to_string(&mut bytes).unwrap();
    assert_eq!(bytes, "Separate clipboard");

    pa.device.set_selection(None, serial);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert_eq!(
        pb.offer(),
        current,
        "an unfocused client cannot clear the selection"
    );
    let (replacement, replacement_log) = pb.source(&b, &["text/plain"]);
    pb.device.set_selection(Some(&replacement), bserial);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().cancelled, 1);
    pb.device.set_selection(None, bserial);
    b.client.sync(&mut server);
    assert!(pb.log.lock().unwrap().is_none());
    assert_eq!(replacement_log.lock().unwrap().cancelled, 1);
    assert_eq!(b.offer(), clip_offer);
    assert_eq!(clip_log.lock().unwrap().cancelled, 0);
}

#[test]
fn primary_selection_revokes_stale_offers_across_focus_pause_and_source_exit() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let pa = Primary::bind(&mut a, &mut server);
    let pb = Primary::bind(&mut b, &mut server);
    let serial = a.focus(&mut server);
    let (selection, log) = pa.source(&a, &["text/plain"]);
    pa.device.set_selection(Some(&selection), serial);
    a.client.sync(&mut server);
    b.focus(&mut server);
    let stale = pb.offer();
    a.focus(&mut server);
    let before_pause = b.focus(&mut server);
    let current = pb.offer();
    for (offer, mime) in [(&stale, "text/plain"), (&current, "image/png")] {
        let mut reader = receive(offer, mime);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        assert!(log.lock().unwrap().sends.is_empty());
    }
    server.set_input_active(false);
    b.client.sync(&mut server);
    assert!(pb.log.lock().unwrap().is_none());
    pb.device.set_selection(None, before_pause);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().cancelled, 0);
    let mut reader = receive(&current, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    assert!(log.lock().unwrap().sends.is_empty());
    server.set_input_active(true);
    b.focus(&mut server);
    let resumed = pb.offer();
    assert_ne!(resumed, current);
    pb.device.set_selection(None, before_pause);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(
        pb.offer(),
        resumed,
        "a pre-pause serial must not regain authority"
    );
    assert_eq!(log.lock().unwrap().cancelled, 0);
    selection.destroy();
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(pb.log.lock().unwrap().is_none());
    let serial = a.focus(&mut server);
    let (selection, _) = pa.source(&a, &["text/plain"]);
    pa.device.set_selection(Some(&selection), serial);
    a.client.sync(&mut server);
    b.focus(&mut server);
    assert!(pb.log.lock().unwrap().is_some());
    a.client.disconnect(&mut server);
    b.client.sync(&mut server);
    assert!(pb.log.lock().unwrap().is_none());
}

#[test]
fn primary_selection_late_devices_receive_current_offer_and_retire_independently() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let pa = Primary::bind(&mut a, &mut server);
    let serial = a.focus(&mut server);
    let (selection, log) = pa.source(&a, &["text/plain"]);
    pa.device.set_selection(Some(&selection), serial);
    a.client.sync(&mut server);
    b.focus(&mut server);
    let first = Primary::bind(&mut b, &mut server);
    let old = first.offer();
    let second = Primary::bind(&mut b, &mut server);
    let live = second.offer();
    first.device.destroy();
    first.manager.destroy();
    b.client.sync(&mut server);
    let mut reader = receive(&old, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    assert!(log.lock().unwrap().sends.is_empty());
    let _reader = receive(&live, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().sends.len(), 1);
    assert_eq!(log.lock().unwrap().cancelled, 0);
}
