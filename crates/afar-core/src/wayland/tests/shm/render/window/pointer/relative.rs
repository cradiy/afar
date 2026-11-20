use super::*;
use smithay::input::pointer::RelativeMotionEvent;
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};

type Manager = zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
pub(super) type Managers = Arc<Mutex<Option<Manager>>>;
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Motion {
    time: u64,
    delta: (f64, f64),
    unaccelerated: (f64, f64),
}
pub(super) type Log = Arc<Mutex<Vec<Motion>>>;

impl Dispatch<wl_registry::WlRegistry, Managers> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        manager: &Managers,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_relative_pointer_manager_v1"
        {
            assert_eq!(version, 1);
            *manager.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);
impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwp_relative_pointer_v1::Event::RelativeMotion {
            utime_hi,
            utime_lo,
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
        } = event
        else {
            panic!("unexpected relative pointer event");
        };
        log.lock().unwrap().push(Motion {
            time: (u64::from(utime_hi) << 32) | u64::from(utime_lo),
            delta: (dx, dy),
            unaccelerated: (dx_unaccel, dy_unaccel),
        });
    }
}

struct App {
    client: TestClient,
    native: Native,
    _image: TestBuffer,
    id: WindowId,
    manager: Manager,
    pointer: wl_pointer::WlPointer,
    events: Events,
    relative: zwp_relative_pointer_v1::ZwpRelativePointerV1,
    log: Log,
}
impl App {
    fn new(server: &mut WaylandServer, x: i32) -> Self {
        let mut client = TestClient::connect(server);
        let managers = Managers::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), managers.clone());
        client.sync(server);
        let manager = managers.lock().unwrap().clone().unwrap();
        let (native, image, id) = placed(&mut client, server, x);
        let (pointer, events) = bind(&mut client, server);
        let log = Log::default();
        let relative = manager.get_relative_pointer(&pointer, &client.queue.handle(), log.clone());
        client.sync(server);
        Self {
            client,
            native,
            _image: image,
            id,
            manager,
            pointer,
            events,
            relative,
            log,
        }
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_relative_pointer();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (16, 4).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}
fn relative(server: &mut WaylandServer) {
    server.pointer_relative_motion(RelativeMotionEvent {
        delta: (24.5, -12.25).into(),
        delta_unaccel: (3.25, -1.5).into(),
        time: InputTime::from_micros(0x1_0000_0064),
    });
}

#[test]
fn relative_motion_uses_pointer_focus_preserves_device_deltas_and_follows_implicit_grabs() {
    let mut server = server();
    let mut a = App::new(&mut server, 0);
    let mut b = App::new(&mut server, 8);
    let (extra_pointer, _events) = bind(&mut a.client, &mut server);
    let extra = Log::default();
    let _extra_relative =
        a.manager
            .get_relative_pointer(&extra_pointer, &a.client.queue.handle(), extra.clone());
    a.pointer.release();
    a.manager.destroy();
    a.client.sync(&mut server);
    server.set_keyboard_focus(Some(&b.id));
    motion(&mut server, 0.5, 0.5);
    relative(&mut server);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert_eq!(
        *a.log.lock().unwrap(),
        [Motion {
            time: 0x1_0000_0064,
            delta: (24.5, -12.25),
            unaccelerated: (3.25, -1.5)
        }]
    );
    assert_eq!(*extra.lock().unwrap(), *a.log.lock().unwrap());
    assert!(b.log.lock().unwrap().is_empty());
    assert_eq!(server.cursor_position(), Some((0.5, 0.5).into()));

    server.pointer_button(0x110, ButtonState::Pressed, time());
    motion(&mut server, 8.5, 0.5);
    relative(&mut server);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert_eq!(a.log.lock().unwrap().len(), 2);
    assert!(b.log.lock().unwrap().is_empty());
    server.pointer_button(0x110, ButtonState::Released, time());
    relative(&mut server);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert_eq!(a.log.lock().unwrap().len(), 2);
    assert_eq!(*b.log.lock().unwrap(), [a.log.lock().unwrap()[0].clone()]);
}

#[test]
fn compositor_move_seat_pause_unmap_and_relative_object_destruction_stop_delivery() {
    let mut server = server();
    let mut app = App::new(&mut server, 0);
    motion(&mut server, 0.5, 0.5);
    relative(&mut server);
    server.pointer_button(0x110, ButtonState::Pressed, time());
    app.client.sync(&mut server);
    let serial = take(&app.events)
        .into_iter()
        .find_map(|event| match event {
            Event::Button(_, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    app.native
        .top
        ._move(app.client.probe.seat.as_ref().unwrap(), serial);
    app.client.sync(&mut server);
    assert!(server.state.interaction.is_some());
    relative(&mut server);
    app.client.sync(&mut server);
    assert_eq!(app.log.lock().unwrap().len(), 1);
    server.pointer_button(0x110, ButtonState::Released, time());
    server.set_input_active(false);
    relative(&mut server);
    server.set_input_active(true);
    relative(&mut server);
    app.client.sync(&mut server);
    assert_eq!(app.log.lock().unwrap().len(), 1);
    motion(&mut server, 0.5, 0.5);
    relative(&mut server);
    app.client.sync(&mut server);
    assert_eq!(app.log.lock().unwrap().len(), 2);

    app.relative.destroy();
    app.client.sync(&mut server);
    relative(&mut server);
    app.client.sync(&mut server);
    assert_eq!(app.log.lock().unwrap().len(), 2);
    let replacement = Log::default();
    let _relative = app.manager.get_relative_pointer(
        &app.pointer,
        &app.client.queue.handle(),
        replacement.clone(),
    );
    app.client.sync(&mut server);
    relative(&mut server);
    app.client.sync(&mut server);
    assert_eq!(replacement.lock().unwrap().len(), 1);
    app.native.surface.attach(None, 0, 0);
    app.native.surface.commit();
    app.client.sync(&mut server);
    relative(&mut server);
    app.client.sync(&mut server);
    assert_eq!(replacement.lock().unwrap().len(), 1);
}
