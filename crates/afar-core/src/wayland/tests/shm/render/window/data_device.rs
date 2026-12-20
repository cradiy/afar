use super::*;
use std::{
    io::{Read, Write},
    os::fd::OwnedFd,
};
use wayland_client::{
    event_created_child,
    protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source},
};

mod control;
mod primary;
mod retarget;
mod toplevel_drag;
mod touch;
mod wlr_control;

#[derive(Default)]
struct Registry {
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    version: u32,
}
type Globals = Arc<Mutex<Registry>>;
impl Dispatch<wl_registry::WlRegistry, Globals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &Globals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_data_device_manager"
        {
            assert_eq!(version, 3);
            let mut data = data.lock().unwrap();
            data.manager = Some(registry.bind(name, data.version, qh, ()));
        }
    }
}
delegate_noop!(Probe: wl_data_device_manager::WlDataDeviceManager);

#[derive(Default)]
struct DeviceEvents {
    selection: Option<wl_data_offer::WlDataOffer>,
    selections: usize,
    entered: Option<(
        wl_surface::WlSurface,
        f64,
        f64,
        u32,
        Option<wl_data_offer::WlDataOffer>,
    )>,
    leaves: usize,
    drops: usize,
    motions: Vec<(f64, f64)>,
    order: Vec<&'static str>,
}
type DeviceLog = Arc<Mutex<DeviceEvents>>;
#[derive(Default)]
struct OfferEvents {
    mimes: Vec<String>,
    actions: Vec<wl_data_device_manager::DndAction>,
    source_actions: Option<wl_data_device_manager::DndAction>,
}
type OfferLog = Arc<Mutex<OfferEvents>>;
impl Dispatch<wl_data_device::WlDataDevice, DeviceLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        data: &DeviceLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut data = data.lock().unwrap();
        match event {
            wl_data_device::Event::Selection { id } => {
                data.selection = id;
                data.selections += 1;
                data.order.push("selection");
            }
            wl_data_device::Event::DataOffer { .. } => (),
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => data.entered = Some((surface, x, y, serial, id)),
            wl_data_device::Event::Leave => data.leaves += 1,
            wl_data_device::Event::Drop => data.drops += 1,
            wl_data_device::Event::Motion { x, y, .. } => data.motions.push((x, y)),
            _ => panic!("unexpected data-device event"),
        }
    }
    event_created_child!(Probe, wl_data_device::WlDataDevice, [0 => (wl_data_offer::WlDataOffer, OfferLog::default())]);
}
impl Dispatch<wayland_client::protocol::wl_keyboard::WlKeyboard, DeviceLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_keyboard::WlKeyboard,
        event: wayland_client::protocol::wl_keyboard::Event,
        data: &DeviceLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wayland_client::protocol::wl_keyboard::Event::Enter { .. }
        ) {
            data.lock().unwrap().order.push("enter");
        }
    }
}
impl Dispatch<wl_data_offer::WlDataOffer, OfferLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        data: &OfferLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut data = data.lock().unwrap();
        match event {
            wl_data_offer::Event::Offer { mime_type } => data.mimes.push(mime_type),
            wl_data_offer::Event::Action { dnd_action } => {
                data.actions.push(dnd_action.into_result().unwrap())
            }
            wl_data_offer::Event::SourceActions { source_actions } => {
                data.source_actions = Some(source_actions.into_result().unwrap())
            }
            _ => panic!("unexpected data-offer event"),
        }
    }
}
#[derive(Default)]
struct SourceEvents {
    sends: Vec<(String, OwnedFd)>,
    cancelled: usize,
    dropped: usize,
    finished: usize,
    actions: Vec<wl_data_device_manager::DndAction>,
    accepted: Vec<Option<String>>,
}
type SourceLog = Arc<Mutex<SourceEvents>>;
impl Dispatch<wl_data_source::WlDataSource, SourceLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        data: &SourceLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut data = data.lock().unwrap();
        match event {
            wl_data_source::Event::Send { mime_type, fd } => data.sends.push((mime_type, fd)),
            wl_data_source::Event::Cancelled => data.cancelled += 1,
            wl_data_source::Event::DndDropPerformed => data.dropped += 1,
            wl_data_source::Event::DndFinished => data.finished += 1,
            wl_data_source::Event::Action { dnd_action } => {
                data.actions.push(dnd_action.into_result().unwrap())
            }
            wl_data_source::Event::Target { mime_type } => data.accepted.push(mime_type),
            _ => panic!("unexpected data-source event"),
        }
    }
}

struct App {
    client: TestClient,
    manager: wl_data_device_manager::WlDataDeviceManager,
    device: wl_data_device::WlDataDevice,
    log: DeviceLog,
    native: Native,
    _image: TestBuffer,
    id: WindowId,
    _keyboard: wayland_client::protocol::wl_keyboard::WlKeyboard,
    keys: keyboard::Events,
}
impl App {
    fn new(server: &mut WaylandServer, position: (i32, i32)) -> Self {
        Self::with_version(server, position, 3)
    }
    fn with_version(server: &mut WaylandServer, position: (i32, i32), version: u32) -> Self {
        let mut client = TestClient::connect(server);
        let globals = Arc::new(Mutex::new(Registry {
            manager: None,
            version,
        }));
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        let manager = globals.lock().unwrap().manager.clone().unwrap();
        let log = DeviceLog::default();
        let device = manager.get_data_device(
            client.probe.seat.as_ref().unwrap(),
            &client.queue.handle(),
            log.clone(),
        );
        let native = Native::new(&client);
        let image = pixels(&client, 8);
        native.map(&mut client, server, &image);
        let id = native.id(server, &client);
        server.place_window(&id, position.into());
        let (keyboard, keys) = keyboard::bind(&mut client, server);
        Self {
            client,
            manager,
            device,
            log,
            native,
            _image: image,
            id,
            _keyboard: keyboard,
            keys,
        }
    }
    fn focus(&mut self, server: &mut WaylandServer) -> u32 {
        server.set_keyboard_focus(Some(&self.id));
        self.client.sync(server);
        self.keys
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                keyboard::Event::Enter(_, _, serial) => Some(*serial),
                _ => None,
            })
            .unwrap()
    }
    fn source(&self, mimes: &[&str]) -> (wl_data_source::WlDataSource, SourceLog) {
        let log = SourceLog::default();
        let source = self
            .manager
            .create_data_source(&self.client.queue.handle(), log.clone());
        for mime in mimes {
            source.offer((*mime).into());
        }
        (source, log)
    }
    fn offer(&self) -> wl_data_offer::WlDataOffer {
        self.log.lock().unwrap().selection.clone().unwrap()
    }
}
pub(super) fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (80, 40).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
}
fn receive(offer: &wl_data_offer::WlDataOffer, mime: &str) -> UnixStream {
    let (reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive(mime.into(), writer.as_fd());
    reader
}

#[test]
fn clipboard_focus_serials_mime_transfers_replacement_and_source_exit() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let serial = a.focus(&mut server);
    let (source, log) = a.source(&["text/plain;charset=utf-8", "text/uri-list"]);
    a.device
        .set_selection(Some(&source), serial.wrapping_add(500));
    a.client.sync(&mut server);
    assert!(a.log.lock().unwrap().selection.is_none());
    a.device.set_selection(Some(&source), serial);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(b.log.lock().unwrap().selection.is_none());
    let _observer = b
        .client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&b.client.queue.handle(), b.log.clone());
    b.client.sync(&mut server);
    b.log.lock().unwrap().order.clear();
    b.focus(&mut server);
    assert_eq!(b.log.lock().unwrap().order, ["selection", "enter"]);
    let offer = b.offer();
    assert_eq!(
        offer.data::<OfferLog>().unwrap().lock().unwrap().mimes,
        ["text/plain;charset=utf-8", "text/uri-list"]
    );
    for (mime, bytes) in [
        ("text/plain;charset=utf-8", "你好，Wayland".as_bytes()),
        ("text/uri-list", b"file:///tmp/a.txt\r\n".as_slice()),
    ] {
        let mut reader = receive(&offer, mime);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        let (requested, fd) = log.lock().unwrap().sends.pop().unwrap();
        assert_eq!(requested, mime);
        let mut writer = File::from(fd);
        writer.write_all(bytes).unwrap();
        drop(writer);
        let mut actual = Vec::new();
        reader.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, bytes);
    }
    a.device.set_selection(None, serial);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(b.log.lock().unwrap().selection.is_some());
    let bserial = b.focus(&mut server);
    b.device.set_selection(None, bserial);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(b.log.lock().unwrap().selection.is_none());
    assert_eq!(log.lock().unwrap().cancelled, 1);
    let (next, _) = b.source(&["text/plain"]);
    b.device.set_selection(Some(&next), bserial);
    b.client.sync(&mut server);
    a.focus(&mut server);
    assert!(a.log.lock().unwrap().selection.is_some());
    b.client.disconnect(&mut server);
    a.client.sync(&mut server);
    assert!(a.log.lock().unwrap().selection.is_none());
}

#[test]
fn clipboard_old_offers_stay_invalid_after_focus_returns_and_selection_changes() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let serial = a.focus(&mut server);
    let (source, log) = a.source(&["text/plain"]);
    a.device.set_selection(Some(&source), serial);
    a.client.sync(&mut server);
    b.focus(&mut server);
    let stale = b.offer();
    a.focus(&mut server);
    b.focus(&mut server);
    let current = b.offer();
    for (offer, mime) in [(&stale, "text/plain"), (&current, "image/png")] {
        let mut reader = receive(offer, mime);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(log.lock().unwrap().sends.is_empty());
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    }
    let (new_source, _) = b.source(&["text/plain"]);
    let serial = b.focus(&mut server);
    b.device.set_selection(Some(&new_source), serial);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let mut reader = receive(&current, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(log.lock().unwrap().sends.is_empty());
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
}

#[test]
fn clipboard_slow_large_transfer_does_not_hold_the_compositor_loop() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let serial = a.focus(&mut server);
    let (source, log) = a.source(&["application/octet-stream"]);
    a.device.set_selection(Some(&source), serial);
    a.client.sync(&mut server);
    b.focus(&mut server);
    let mut reader = receive(&b.offer(), "application/octet-stream");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let (_, fd) = log.lock().unwrap().sends.pop().unwrap();
    let mut writer = UnixStream::from(fd);
    writer.set_nonblocking(true).unwrap();
    let bytes = vec![0x5a; 2 * 1024 * 1024];
    let mut written = 0;
    loop {
        match writer.write(&bytes[written..]) {
            Ok(n) => {
                written += n;
                assert!(written < bytes.len());
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("{error}"),
        }
    }
    let mut c = TestClient::connect(&mut server);
    let surface = c.create_surface();
    surface.commit();
    c.sync(&mut server);
    assert!(
        server
            .surface(&c.server_surface(&server, &surface).id())
            .is_some()
    );
    writer.set_nonblocking(false).unwrap();
    let remaining = bytes[written..].to_vec();
    let sender = std::thread::spawn(move || writer.write_all(&remaining).unwrap());
    let mut actual = Vec::new();
    reader.read_to_end(&mut actual).unwrap();
    sender.join().unwrap();
    assert_eq!(actual, bytes);
}

fn press(app: &mut App, server: &mut WaylandServer, point: (f64, f64)) -> u32 {
    let (_pointer, events) = pointer::bind(&mut app.client, server);
    server.pointer_motion(point.into(), smithay::backend::input::InputTime::now());
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    app.client.sync(server);
    pointer::take(&events)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Button(
                _,
                wayland_client::protocol::wl_pointer::ButtonState::Pressed,
                serial,
            ) => Some(serial),
            _ => None,
        })
        .unwrap()
}
fn motion(server: &mut WaylandServer, point: (f64, f64)) {
    server.pointer_motion(point.into(), smithay::backend::input::InputTime::now());
}
fn release(server: &mut WaylandServer) {
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Released,
        smithay::backend::input::InputTime::now(),
    );
}
fn start(
    app: &mut App,
    server: &mut WaylandServer,
    source: Option<&wl_data_source::WlDataSource>,
    icon: Option<&wl_surface::WlSurface>,
) {
    let serial = press(app, server, (0.5, 0.5));
    app.device
        .start_drag(source, &app.native.surface, icon, serial);
    app.client.sync(server);
    assert!(server.state.data_device.drag.is_some());
}

pub(super) fn check_x11_drag_boundary(server: &mut WaylandServer, target: (f64, f64)) {
    let previous = server.keyboard_focus().cloned();
    let mut app = App::new(server, (120, 40));
    let (source, log) = app.source(&["text/plain"]);
    source.set_actions(wl_data_device_manager::DndAction::Copy);
    let serial = press(&mut app, server, (120.5, 40.5));
    app.device
        .start_drag(Some(&source), &app.native.surface, None, serial);
    app.client.sync(server);
    motion(server, target);
    app.client.sync(server);
    assert!(server.state.data_device.drag.is_some());
    assert!(
        server.pointer_focus().is_none(),
        "X11 must not receive a native drag"
    );
    release(server);
    app.client.sync(server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(log.lock().unwrap().cancelled, 1);
    assert_eq!(app.log.lock().unwrap().drops, 0);
    assert_eq!(server.keyboard_focus(), previous.as_ref());
    app.client.disconnect(server);
}

fn dropped_offer(app: &App) -> (u32, wl_data_offer::WlDataOffer) {
    let log = app.log.lock().unwrap();
    let (_, _, _, serial, offer) = log.entered.as_ref().unwrap();
    (*serial, offer.clone().unwrap())
}

#[test]
fn scene_frame_batches_do_not_cross_drag_icon_generations() {
    let mut server = server();
    let mut app = App::new(&mut server, (0, 0));
    let icon = app.client.create_surface();
    let image = pixels(&app.client, 2);
    image.attach(&icon);
    icon.commit();
    start(&mut app, &mut server, None, Some(&icon));
    let old_done = Arc::new(AtomicBool::new(false));
    icon.frame(&app.client.queue.handle(), old_done.clone());
    icon.commit();
    app.client.sync(&mut server);
    let mut canvas = scene::Canvas::new((8, 2), (0, 0), 1.0);
    let (_, _, visibility) = canvas.render(&server);
    let stale = server.capture_scene_frame_callbacks(None, &visibility);
    release(&mut server);
    app.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    start(&mut app, &mut server, None, Some(&icon));
    let new_done = Arc::new(AtomicBool::new(false));
    icon.frame(&app.client.queue.handle(), new_done.clone());
    icon.commit();
    app.client.sync(&mut server);
    assert_eq!(
        stale
            .into_iter()
            .map(|callbacks| server.send_frame_callbacks(callbacks, Duration::from_millis(1)))
            .sum::<usize>(),
        0
    );
    app.client.sync(&mut server);
    assert!(!old_done.load(Ordering::Relaxed));
    assert!(!new_done.load(Ordering::Relaxed));
    canvas.draw_frame(&mut server);
    app.client.sync(&mut server);
    assert!(old_done.load(Ordering::Relaxed));
    assert!(new_done.load(Ordering::Relaxed));
    release(&mut server);
    app.client.sync(&mut server);
}

#[test]
fn drag_copy_move_and_ask_transfer_after_drop_and_finish_once_without_changing_keyboard_focus() {
    use wl_data_device_manager::DndAction as Action;
    for preferred in [Action::Copy, Action::Move, Action::Ask] {
        let mut server = server();
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        a.focus(&mut server);
        let (source, log) = a.source(&["text/uri-list"]);
        source.set_actions(Action::Copy | Action::Move | Action::Ask);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (13.25, 0.5));
        b.client.sync(&mut server);
        let (serial, offer) = dropped_offer(&b);
        {
            let log = b.log.lock().unwrap();
            let (surface, x, y, _, _) = log.entered.as_ref().unwrap();
            assert_eq!(surface, &b.native.surface);
            assert_eq!((*x, *y), (1.25, 0.5));
        }
        offer.accept(serial, Some("text/uri-list".into()));
        offer.set_actions(Action::Copy | Action::Move | Action::Ask, preferred);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert_eq!(
            log.lock().unwrap().accepted.last(),
            Some(&Some("text/uri-list".into()))
        );
        assert_eq!(log.lock().unwrap().actions.last(), Some(&preferred));
        assert_eq!(server.keyboard_focus(), Some(&a.id));
        release(&mut server);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(server.state.data_device.drag.is_none());
        assert_eq!(b.log.lock().unwrap().drops, 1);
        assert_eq!(b.log.lock().unwrap().leaves, 0);
        let mut reader = receive(&offer, "text/uri-list");
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        let (_, fd) = log.lock().unwrap().sends.pop().unwrap();
        let mut writer = File::from(fd);
        writer.write_all(b"file:///tmp/drag.txt\r\n").unwrap();
        drop(writer);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"file:///tmp/drag.txt\r\n");
        if preferred == Action::Ask {
            offer.set_actions(Action::Move, Action::Move);
        }
        offer.finish();
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert_eq!(log.lock().unwrap().dropped, 1);
        assert_eq!(log.lock().unwrap().finished, 1);
        assert_eq!(log.lock().unwrap().cancelled, 0);
    }
}

#[test]
fn drag_cancellation_retires_sources_host_and_output_without_dropping() {
    use wl_data_device_manager::DndAction as Action;
    for reason in [0, 3, 4, 5, 6] {
        let mut server = server();
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        a.focus(&mut server);
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (12.5, 0.5));
        b.client.sync(&mut server);
        let (serial, offer) = dropped_offer(&b);
        offer.accept(serial, Some("text/plain".into()));
        offer.set_actions(Action::Copy, Action::Copy);
        b.client.sync(&mut server);
        match reason {
            0 => {
                source.destroy();
                a.client.sync(&mut server);
            }
            3 => server.set_input_active(false),
            4 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            6 => {
                keyboard::take(&a.keys);
                keyboard::key(
                    &mut server,
                    1,
                    smithay::backend::input::KeyState::Pressed,
                    10,
                );
                keyboard::key(
                    &mut server,
                    1,
                    smithay::backend::input::KeyState::Released,
                    11,
                );
            }
            _ => server.handle_pointer_event(
                &smithay::backend::winit::WinitEvent::PointerLeft,
                (0, 0).into(),
                1.0.into(),
            ),
        }
        a.client.sync(&mut server);
        b.client.sync(&mut server);
        assert!(server.state.data_device.drag.is_none(), "reason {reason}");
        assert!(!server.state.pointer.is_button_pressed(0x110));
        assert_eq!(b.log.lock().unwrap().drops, 0);
        if reason == 6 {
            assert!(
                keyboard::take(&a.keys)
                    .iter()
                    .all(|event| !matches!(event, keyboard::Event::Key(1, _, _, _)))
            );
        }
        if reason != 0 {
            assert_eq!(log.lock().unwrap().cancelled, 1, "reason {reason}");
        }
    }
}

#[test]
fn drag_without_a_source_only_sends_events_within_the_initiating_client() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let own = Native::new(&a.client);
    let image = pixels(&a.client, 8);
    own.map(&mut a.client, &mut server, &image);
    let id = own.id(&server, &a.client);
    server.place_window(&id, (24, 0).into());
    start(&mut a, &mut server, None, None);
    motion(&mut server, (12.5, 0.5));
    motion(&mut server, (13.5, 0.5));
    b.client.sync(&mut server);
    assert!(b.log.lock().unwrap().entered.is_none());
    assert!(b.log.lock().unwrap().motions.is_empty());
    motion(&mut server, (24.5, 0.5));
    a.client.sync(&mut server);
    {
        let log = a.log.lock().unwrap();
        let (surface, _, _, _, offer) = log.entered.as_ref().unwrap();
        assert_eq!(surface, &own.surface);
        assert!(offer.is_none());
    }
    release(&mut server);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert_eq!(a.log.lock().unwrap().drops, 1);
    assert_eq!(b.log.lock().unwrap().drops, 0);
}

#[test]
fn drag_requests_cannot_borrow_another_clients_grab_or_replace_its_origin() {
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let serial = press(&mut a, &mut server, (0.5, 0.5));
    let (foreign, _) = b.source(&["text/plain"]);
    b.device
        .start_drag(Some(&foreign), &b.native.surface, None, serial);
    b.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    let other = a.client.create_surface();
    let (source, _) = a.source(&["text/plain"]);
    a.device.start_drag(Some(&source), &other, None, serial);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    release(&mut server);
    a.device
        .start_drag(Some(&source), &a.native.surface, None, serial);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
}

fn rejected(client: &mut TestClient, server: &mut WaylandServer, interface: &str, code: u32) {
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(
        client.data.upgrade().is_none(),
        "invalid request was accepted"
    );
    assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
    let error = client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, interface);
    assert_eq!(error.code, code);
}

#[test]
fn data_device_protocol_errors_only_disconnect_the_offending_client() {
    use wl_data_device_manager::DndAction as Action;
    for case in 0..12 {
        let mut server = server();
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        let serial = a.focus(&mut server);
        let (source, _) = a.source(&["text/plain"]);
        if case < 7 {
            let (interface, code, target_bad) = match case {
                0 => {
                    source.set_actions(Action::from_bits_retain(8));
                    (
                        "wl_data_source",
                        wl_data_source::Error::InvalidActionMask as u32,
                        false,
                    )
                }
                1 => {
                    source.set_actions(Action::Copy);
                    source.set_actions(Action::Move);
                    (
                        "wl_data_source",
                        wl_data_source::Error::InvalidSource as u32,
                        false,
                    )
                }
                2 => {
                    source.set_actions(Action::Copy);
                    a.device.set_selection(Some(&source), serial);
                    (
                        "wl_data_source",
                        wl_data_source::Error::InvalidSource as u32,
                        false,
                    )
                }
                3 => {
                    a.device.set_selection(Some(&source), serial);
                    a.client.sync(&mut server);
                    a.device.set_selection(Some(&source), serial);
                    (
                        "wl_data_device",
                        wl_data_device::Error::UsedSource as u32,
                        false,
                    )
                }
                4 => {
                    a.device.set_selection(Some(&source), serial);
                    a.client.sync(&mut server);
                    source.set_actions(Action::Copy);
                    (
                        "wl_data_source",
                        wl_data_source::Error::InvalidSource as u32,
                        false,
                    )
                }
                5 | 6 => {
                    a.device.set_selection(Some(&source), serial);
                    a.client.sync(&mut server);
                    b.focus(&mut server);
                    if case == 5 {
                        b.offer().finish();
                    } else {
                        b.offer().set_actions(Action::Copy, Action::Copy);
                    }
                    (
                        "wl_data_offer",
                        if case == 5 {
                            wl_data_offer::Error::InvalidFinish
                        } else {
                            wl_data_offer::Error::InvalidOffer
                        } as u32,
                        true,
                    )
                }
                _ => unreachable!(),
            };
            if target_bad {
                rejected(&mut b.client, &mut server, interface, code);
                a.client.sync(&mut server);
                assert!(server.window(&a.id).is_some());
            } else {
                rejected(&mut a.client, &mut server, interface, code);
                b.client.sync(&mut server);
                assert!(server.window(&b.id).is_some());
            }
        } else {
            source.set_actions(Action::Copy | Action::Move | Action::Ask);
            start(&mut a, &mut server, Some(&source), None);
            motion(&mut server, (12.5, 0.5));
            b.client.sync(&mut server);
            let (enter, offer) = dropped_offer(&b);
            offer.accept(enter, Some("text/plain".into()));
            let code = match case {
                7 => {
                    offer.set_actions(Action::Copy, Action::Copy);
                    b.client.sync(&mut server);
                    offer.finish();
                    wl_data_offer::Error::InvalidFinish
                }
                8 => {
                    offer.set_actions(Action::from_bits_retain(8), Action::None);
                    wl_data_offer::Error::InvalidActionMask
                }
                9 => {
                    offer.set_actions(Action::Copy, Action::Move);
                    wl_data_offer::Error::InvalidAction
                }
                10 => {
                    offer.set_actions(Action::Ask, Action::Ask);
                    b.client.sync(&mut server);
                    release(&mut server);
                    b.client.sync(&mut server);
                    offer.finish();
                    wl_data_offer::Error::InvalidFinish
                }
                11 => {
                    offer.set_actions(Action::Copy, Action::Copy);
                    b.client.sync(&mut server);
                    release(&mut server);
                    b.client.sync(&mut server);
                    offer.finish();
                    b.client.sync(&mut server);
                    let _reader = receive(&offer, "text/plain");
                    wl_data_offer::Error::InvalidFinish
                }
                _ => unreachable!(),
            };
            rejected(&mut b.client, &mut server, "wl_data_offer", code as u32);
            a.client.sync(&mut server);
            assert!(server.window(&a.id).is_some());
        }
    }
}

#[test]
fn drag_requires_acceptance_and_compatible_actions_and_cancels_abandoned_drops() {
    use wl_data_device_manager::DndAction as Action;
    for case in 0..6 {
        let mut server = server();
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (12.5, 0.5));
        b.client.sync(&mut server);
        let (enter, offer) = dropped_offer(&b);
        if case != 0 {
            offer.accept(
                if case == 1 {
                    enter.wrapping_add(1)
                } else {
                    enter
                },
                Some("text/plain".into()),
            );
        }
        offer.set_actions(
            if case == 2 {
                Action::Move
            } else {
                Action::Copy
            },
            if case == 2 {
                Action::Move
            } else {
                Action::Copy
            },
        );
        b.client.sync(&mut server);
        if case == 5 {
            offer.destroy();
            b.client.sync(&mut server);
        }
        release(&mut server);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        if case < 3 || case == 5 {
            assert_eq!(b.log.lock().unwrap().drops, 0);
            assert_eq!(log.lock().unwrap().cancelled, 1);
        } else {
            assert_eq!(b.log.lock().unwrap().drops, 1);
            if case == 3 {
                offer.destroy();
                b.client.sync(&mut server);
            } else {
                b.client.disconnect(&mut server);
            }
            a.client.sync(&mut server);
            assert_eq!(log.lock().unwrap().cancelled, 1);
            assert_eq!(log.lock().unwrap().finished, 0);
        }
    }
}

#[test]
fn data_device_negotiated_versions_do_not_send_unavailable_action_or_finish_events() {
    use wl_data_device_manager::DndAction as Action;
    for (source_version, target_version) in [(1, 3), (3, 1)] {
        let mut server = server();
        let mut a = App::with_version(&mut server, (0, 0), source_version);
        let mut b = App::with_version(&mut server, (12, 0), target_version);
        let (source, log) = a.source(&["text/plain"]);
        if source_version == 3 {
            source.set_actions(Action::Copy);
        }
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (12.5, 0.5));
        b.client.sync(&mut server);
        let (serial, offer) = dropped_offer(&b);
        offer.accept(serial, Some("text/plain".into()));
        if target_version == 3 {
            offer.set_actions(Action::Copy, Action::Copy);
        }
        b.client.sync(&mut server);
        release(&mut server);
        b.client.sync(&mut server);
        assert_eq!(b.log.lock().unwrap().drops, 1);
        let mut reader = receive(&offer, "text/plain");
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        let (_, fd) = log.lock().unwrap().sends.pop().unwrap();
        let mut writer = File::from(fd);
        writer.write_all(b"copy").unwrap();
        drop(writer);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"copy");
        if target_version == 3 {
            offer.finish();
        } else {
            offer.destroy();
        }
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        if source_version == 3 {
            assert_eq!(log.lock().unwrap().finished, 1);
        } else {
            assert!(log.lock().unwrap().actions.is_empty());
            assert_eq!(log.lock().unwrap().finished, 0);
        }
        let (cancelled, cancelled_log) = a.source(&["text/plain"]);
        if source_version == 3 {
            cancelled.set_actions(Action::Copy);
        }
        start(&mut a, &mut server, Some(&cancelled), None);
        motion(&mut server, (79.5, 39.5));
        release(&mut server);
        a.client.sync(&mut server);
        assert_eq!(
            cancelled_log.lock().unwrap().cancelled,
            usize::from(source_version == 3)
        );
    }
}

#[test]
fn pointer_drag_keeps_the_active_implicit_grab_when_another_button_remains_held() {
    use smithay::backend::input::{ButtonState, InputTime};
    let mut server = server();
    let mut app = App::new(&mut server, (0, 0));
    let serial = press(&mut app, &mut server, (0.5, 0.5));
    server.pointer_button(273, ButtonState::Pressed, InputTime::now());
    release(&mut server);
    app.device
        .start_drag(None, &app.native.surface, None, serial);
    app.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    server.pointer_button(273, ButtonState::Released, InputTime::now());
    app.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(app.log.lock().unwrap().drops, 1);
}

#[test]
fn subsurface_presses_authorize_root_origin_drag_and_survive_child_destruction() {
    use wl_data_device_manager::DndAction as Action;
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let child = a.client.create_surface();
    let subsurface = a.client.subsurface(&child, &a.native.surface);
    subsurface.set_position(0, 0);
    let child_buf = pixels(&a.client, 4);
    child_buf.attach(&child);
    child.commit();
    a.native.surface.commit();
    a.client.sync(&mut server);

    let child_id = a.client.server_surface(&server, &child).id();
    let serial = press(&mut a, &mut server, (1.5, 0.5));
    assert_eq!(server.pointer_focus(), Some(child_id));

    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Copy);
    let icon = a.client.create_surface();
    let icon_buf = pixels(&a.client, 2);
    icon_buf.attach(&icon);
    icon.commit();
    // Chrome passes the parent window surface as origin while pressed on a child subsurface.
    a.device
        .start_drag(Some(&source), &a.native.surface, Some(&icon), serial);
    a.client.sync(&mut server);
    assert!(
        server.state.data_device.drag.is_some(),
        "subsurface press must authorize parent-origin drag"
    );

    // Destroying the child subsurface mid-drag must not cancel a drag whose root window stays mapped.
    subsurface.destroy();
    child.destroy();
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(log.lock().unwrap().cancelled, 0);

    motion(&mut server, (12.5, 0.5));
    b.client.sync(&mut server);
    assert!(
        server.state.data_device.drag.is_some(),
        "drag dropped/cancelled unexpectedly before target enter"
    );
    assert_eq!(
        server.window_under((12.5, 0.5).into()).map(|h| h.window),
        Some(b.id.clone()),
        "pointer must hit target b at (12.5, 0.5)"
    );
    assert!(
        b.log.lock().unwrap().entered.is_some(),
        "b must receive wl_data_device.enter"
    );
    let (enter_serial, offer) = dropped_offer(&b);
    offer.accept(enter_serial, Some("text/plain".into()));
    offer.set_actions(Action::Copy, Action::Copy);
    b.client.sync(&mut server);
    release(&mut server);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(b.log.lock().unwrap().drops, 1);
    assert_eq!(log.lock().unwrap().dropped, 1);
}

#[test]
fn pre_start_drag_icon_offset_applies_immediately_and_updates_fractional_scale_across_outputs() {
    let mut server = server();
    let _second = super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (80, 80).into(),
            scale: 2.0,
            location: (80, 0).into(),
        },
    );
    let mut app = App::new(&mut server, (0, 0));
    let icon = app.client.create_surface();
    let scales: Arc<Mutex<Vec<(u32, u32)>>> = Arc::default();
    let fractional = app
        .client
        .probe
        .fractional_scale
        .as_ref()
        .unwrap()
        .get_fractional_scale(&icon, &app.client.queue.handle(), scales.clone());
    let image = app.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff99; 4]);
    icon.offset(2, 1);
    image.attach(&icon);
    icon.commit();
    app.client.sync(&mut server);
    assert_eq!(
        std::mem::take(&mut *scales.lock().unwrap())
            .last()
            .map(|&(_, s)| s),
        Some(120)
    );

    start(&mut app, &mut server, None, Some(&icon));
    motion(&mut server, (10.0, 2.0));
    let mut canvas = scene::Canvas::new((32, 8), (0, 0), 1.0);
    let actual = canvas.draw_frame(&mut server);
    assert_eq!(actual[3 * 32 + 12], 0xff00ff99);
    assert_eq!(actual[4 * 32 + 13], 0xff00ff99);

    motion(&mut server, (90.0, 10.0));
    app.client.sync(&mut server);
    assert_eq!(
        std::mem::take(&mut *scales.lock().unwrap())
            .last()
            .map(|&(_, s)| s),
        Some(240),
        "drag_icon moving onto a 2x output must receive updated preferred scale"
    );

    release(&mut server);
    app.client.sync(&mut server);
    fractional.destroy();
}

#[test]
fn compositor_owned_png_clipboard_serves_wl_data_device_and_data_control_without_blocking() {
    let mut server = server();
    let mut receiver = App::new(&mut server, (0, 0));
    receiver.focus(&mut server);
    let mut control = control::Control::new(&mut server);

    // Exceed typical 64 KiB pipe capacity so synchronous server writes would deadlock.
    let mut png_bytes = Vec::with_capacity(160 * 1024);
    png_bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    for index in 0..(160 * 1024 - 8) {
        png_bytes.push((index % 251) as u8);
    }
    server.set_clipboard_png(Arc::from(png_bytes.as_slice()));
    receiver.client.sync(&mut server);
    control.client.sync(&mut server);

    let wl_offer = receiver.offer();
    assert_eq!(
        wl_offer.data::<OfferLog>().unwrap().lock().unwrap().mimes,
        ["image/png"]
    );
    let ext_offer = control.log.lock().unwrap().clipboard.clone().unwrap();
    assert_eq!(
        *ext_offer
            .data::<control::Mimes>()
            .unwrap()
            .lock()
            .unwrap(),
        ["image/png"]
    );

    let mut wl_reader = receive(&wl_offer, "image/png");
    let mut ext_reader = control::receive(&ext_offer, "image/png");
    receiver.client.sync(&mut server);
    control.client.sync(&mut server);

    let mut wl_actual = Vec::new();
    wl_reader.read_to_end(&mut wl_actual).unwrap();
    assert_eq!(wl_actual, png_bytes);

    let mut ext_actual = Vec::new();
    ext_reader.read_to_end(&mut ext_actual).unwrap();
    assert_eq!(ext_actual, png_bytes);
}

#[test]
fn drag_with_icon_survives_origin_unmap_renders_post_start_offset_and_drops_on_target() {
    use wl_data_device_manager::DndAction as Action;
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Move);

    // Match GPUI's single-tab tear-off sequence: commit icon buffer before start_drag,
    // apply wl_surface.offset after start_drag, then unmap the origin window.
    let icon = a.client.create_surface();
    let image = a.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff22cc88; 4]);
    image.attach(&icon);
    icon.commit();
    a.client.sync(&mut server);

    start(&mut a, &mut server, Some(&source), Some(&icon));
    assert!(a.log.lock().unwrap().entered.is_some());
    assert_eq!(a.log.lock().unwrap().leaves, 0);

    icon.offset(-1, -1);
    icon.commit();
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    a.client.sync(&mut server);

    assert!(
        server.state.data_device.drag.is_some(),
        "drag with active source must survive origin unmap"
    );
    assert_eq!(log.lock().unwrap().cancelled, 0);

    motion(&mut server, (6.0, 4.0));
    a.client.sync(&mut server);
    assert_eq!(
        a.log.lock().unwrap().leaves,
        1,
        "unmapped origin must receive wl_data_device.leave"
    );
    let mut canvas = scene::Canvas::new((32, 8), (0, 0), 1.0);
    let actual = canvas.draw_frame(&mut server);
    assert_eq!(actual[3 * 32 + 5], 0xff22cc88);
    assert_eq!(actual[4 * 32 + 6], 0xff22cc88);

    motion(&mut server, (12.5, 0.5));
    b.client.sync(&mut server);
    let (serial, offer) = dropped_offer(&b);
    offer.accept(serial, Some("text/plain".into()));
    offer.set_actions(Action::Move, Action::Move);
    b.client.sync(&mut server);

    release(&mut server);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(b.log.lock().unwrap().drops, 1);
    assert_eq!(log.lock().unwrap().dropped, 1);
    assert_eq!(log.lock().unwrap().cancelled, 0);
}

#[test]
fn unmapped_origin_drag_still_cancels_when_output_is_removed() {
    use wl_data_device_manager::DndAction as Action;
    let mut server = server();
    let mut a = App::new(&mut server, (0, 0));
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Move);
    let icon = a.client.create_surface();
    let image = a.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff22cc88; 4]);
    image.attach(&icon);
    icon.commit();
    a.client.sync(&mut server);

    start(&mut a, &mut server, Some(&source), Some(&icon));
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(log.lock().unwrap().cancelled, 0);

    server.remove_output(&server.output_identity().unwrap());
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(log.lock().unwrap().cancelled, 1);
}

#[test]
fn space_switch_during_data_drag_keeps_drag_alive_and_enters_target_on_new_space() {
    use wl_data_device_manager::DndAction as Action;
    let mut server = server();
    let space1 = server.active_space();
    let space2 = server.ensure_interactive_space(2).unwrap();
    let agent = server.create_agent_space("agent-worker");

    let mut a = App::new(&mut server, (0, 0));
    assert!(server.switch_space(space2));
    let mut b = App::new(&mut server, (0, 0));
    assert!(server.switch_space(space1));

    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Move);
    let icon = a.client.create_surface();
    let image = a.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff22cc88; 4]);
    image.attach(&icon);
    icon.commit();
    a.client.sync(&mut server);

    start(&mut a, &mut server, Some(&source), Some(&icon));
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(log.lock().unwrap().cancelled, 0);

    assert!(
        !server.switch_space(agent),
        "dragging must not switch into non-interactive agent spaces"
    );
    assert!(
        server.switch_space(space2),
        "active data drag must allow switching to another interactive space"
    );
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(log.lock().unwrap().cancelled, 0);
    assert!(
        b.log.lock().unwrap().entered.is_some(),
        "target window on the newly active space must receive wl_data_device.enter"
    );

    let (serial, offer) = dropped_offer(&b);
    offer.accept(serial, Some("text/plain".into()));
    offer.set_actions(Action::Move, Action::Move);
    b.client.sync(&mut server);

    release(&mut server);
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(b.log.lock().unwrap().drops, 1);
    assert_eq!(log.lock().unwrap().dropped, 1);
    assert_eq!(log.lock().unwrap().cancelled, 0);
}

#[test]
fn late_set_actions_after_drop_is_ignored_without_disconnecting_client() {
    use wl_data_device_manager::DndAction as Action;

    // 1. Concrete drop action (`Copy`): a late post-drop `set_actions` (e.g.
    //    sent asynchronously in response to a pre-drop motion) must be ignored
    //    without altering the locked action or disconnecting the destination.
    {
        let mut server = server();
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy | Action::Move | Action::Ask);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (12.5, 0.5));
        b.client.sync(&mut server);
        let (serial, offer) = dropped_offer(&b);
        let offer_log = offer.data::<OfferLog>().unwrap().clone();
        offer.accept(serial, Some("text/plain".into()));
        offer.set_actions(Action::Copy | Action::Move, Action::Copy);
        b.client.sync(&mut server);
        a.client.sync(&mut server);

        release(&mut server);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert_eq!(b.log.lock().unwrap().drops, 1);
        let source_actions_before = log.lock().unwrap().actions.clone();
        let offer_actions_before = offer_log.lock().unwrap().actions.clone();
        assert_eq!(source_actions_before.last(), Some(&Action::Copy));
        assert_eq!(offer_actions_before.last(), Some(&Action::Copy));

        offer.set_actions(Action::Copy | Action::Move, Action::Move);
        offer.set_actions(Action::Copy, Action::Copy);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(b.client.connection.protocol_error().is_none());
        assert!(server.window(&b.id).is_some());
        assert_eq!(log.lock().unwrap().actions, source_actions_before);
        assert_eq!(offer_log.lock().unwrap().actions, offer_actions_before);

        offer.finish();
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(b.client.connection.protocol_error().is_none());
        assert_eq!(log.lock().unwrap().finished, 1);
        assert_eq!(log.lock().unwrap().cancelled, 0);
    }

    // 2. `Ask` drop: an in-flight pre-drop `Ask` update after `drop` is ignored,
    //    then resolving to `Move` notifies the source (without emitting a
    //    post-drop `wl_data_offer.action`) and finishes cleanly.
    {
        let mut server = server();
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy | Action::Move | Action::Ask);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (12.5, 0.5));
        b.client.sync(&mut server);
        let (serial, offer) = dropped_offer(&b);
        let offer_log = offer.data::<OfferLog>().unwrap().clone();
        offer.accept(serial, Some("text/plain".into()));
        offer.set_actions(Action::Copy | Action::Move | Action::Ask, Action::Ask);
        b.client.sync(&mut server);
        a.client.sync(&mut server);

        release(&mut server);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert_eq!(b.log.lock().unwrap().drops, 1);
        let source_actions_before = log.lock().unwrap().actions.clone();
        let offer_actions_before = offer_log.lock().unwrap().actions.clone();
        assert_eq!(source_actions_before.last(), Some(&Action::Ask));
        assert_eq!(offer_actions_before.last(), Some(&Action::Ask));

        offer.set_actions(Action::Copy | Action::Move | Action::Ask, Action::Ask);
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(b.client.connection.protocol_error().is_none());
        assert_eq!(log.lock().unwrap().actions, source_actions_before);

        offer.set_actions(Action::Move, Action::Move);
        offer.finish();
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(b.client.connection.protocol_error().is_none());
        let mut expected_source_actions = source_actions_before;
        expected_source_actions.push(Action::Move);
        assert_eq!(log.lock().unwrap().actions, expected_source_actions);
        assert_eq!(offer_log.lock().unwrap().actions, offer_actions_before);
        assert_eq!(log.lock().unwrap().finished, 1);
        assert_eq!(log.lock().unwrap().cancelled, 0);
    }
}
