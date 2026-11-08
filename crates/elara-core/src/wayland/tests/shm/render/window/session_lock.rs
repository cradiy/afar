use super::*;
use super::{
    keyboard::{Event as KeyEvent, bind as bind_keys, key, take as take_keys},
    scene::Canvas,
};
use smithay::backend::input::{InputTime, KeyState};
use wayland_client::protocol::wl_output;
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1 as manager, ext_session_lock_surface_v1 as lock_surface,
    ext_session_lock_v1 as lock,
};

#[derive(Default)]
struct Globals {
    manager: Option<manager::ExtSessionLockManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
}
type SharedGlobals = Arc<Mutex<Globals>>;
#[derive(Default)]
struct Events {
    locked: usize,
    finished: usize,
    configures: Vec<(u32, u32, u32)>,
    output_events: Vec<bool>,
}
type Log = Arc<Mutex<Events>>;
impl Dispatch<wl_registry::WlRegistry, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &SharedGlobals,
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
            match interface.as_str() {
                "ext_session_lock_manager_v1" => {
                    assert_eq!(version, 1);
                    globals.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => globals
                    .outputs
                    .push(registry.bind(name, version.min(4), qh, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: manager::ExtSessionLockManagerV1);
impl Dispatch<lock::ExtSessionLockV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &lock::ExtSessionLockV1,
        event: lock::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut events = log.lock().unwrap();
        match event {
            lock::Event::Locked => events.locked += 1,
            lock::Event::Finished => events.finished += 1,
            _ => unreachable!(),
        }
    }
}
impl Dispatch<lock_surface::ExtSessionLockSurfaceV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &lock_surface::ExtSessionLockSurfaceV1,
        event: lock_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let lock_surface::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            log.lock().unwrap().configures.push((serial, width, height));
        }
    }
}

impl Dispatch<wl_surface::WlSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { .. } => log.lock().unwrap().output_events.push(true),
            wl_surface::Event::Leave { .. } => log.lock().unwrap().output_events.push(false),
            _ => unreachable!(),
        }
    }
}

pub(super) struct Locker {
    pub client: TestClient,
    pub surface: wl_surface::WlSurface,
    role: lock_surface::ExtSessionLockSurfaceV1,
    lock: lock::ExtSessionLockV1,
    globals: SharedGlobals,
    log: Log,
    buffer: Option<TestBuffer>,
}
impl Locker {
    pub fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = SharedGlobals::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        let log = Log::default();
        let g = globals.lock().unwrap();
        let lock = g
            .manager
            .as_ref()
            .unwrap()
            .lock(&client.queue.handle(), log.clone());
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&client.queue.handle(), log.clone());
        let role = lock.get_lock_surface(
            &surface,
            g.outputs.last().unwrap(),
            &client.queue.handle(),
            log.clone(),
        );
        drop(g);
        client.sync(server);
        Self {
            client,
            surface,
            role,
            lock,
            globals,
            log,
            buffer: None,
        }
    }
    pub fn map(&mut self, server: &mut WaylandServer) {
        let (serial, width, height) = *self.log.lock().unwrap().configures.last().unwrap();
        let buffer = self
            .client
            .buffer(width as i32, height as i32, wl_shm::Format::Xrgb8888);
        write_pixels(
            &buffer.file,
            0,
            &vec![0xff00ff00; (width * height) as usize],
        );
        self.role.ack_configure(serial);
        buffer.attach(&self.surface);
        self.surface.commit();
        self.client.sync(server);
        self.buffer = Some(buffer);
    }
    pub fn unlock(&mut self, server: &mut WaylandServer) {
        self.lock.unlock_and_destroy();
        self.client.sync(server);
    }

    pub fn confirm(&mut self, server: &mut WaylandServer) {
        server.present_lock_frame(server.capture_lock_frame().unwrap());
        self.client.sync(server);
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (8, 4).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}
fn app(server: &mut WaylandServer) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(8, 4, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &[0xffff0000; 32]);
    native.map(&mut client, server, &buffer);
    let id = native.id(server, &client);
    server.place_window(&id, (0, 0).into());
    server.set_keyboard_focus(Some(&id));
    (client, native, buffer, id)
}

#[test]
fn session_lock_hides_desktop_before_confirmation_and_routes_only_physical_input_to_the_lock() {
    use std::{cell::Cell, rc::Rc};
    let mut server = server();
    let (mut client, native, _image, id) = app(&mut server);
    let (_keyboard, app_keys) = bind_keys(&mut client, &mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 32]);
    let count = Rc::new(Cell::new(0));
    let matched = count.clone();
    server.set_keyboard_filter(move |_, _, _, _| {
        matched.set(matched.get() + 1);
        KeyboardAction::Forward
    });
    key(&mut server, 30, KeyState::Pressed, 1);
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let (_keyboard, lock_keys) = bind_keys(&mut locker.client, &mut server);
    assert!(server.session_locked());
    assert!(server.keyboard_focus().is_none());
    assert!(!server.set_keyboard_focus(Some(&id)));
    assert!(!server.place_window(&id, (2, 0).into()));
    assert!(!server.close_window(&id));
    assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    locker.confirm(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    assert_eq!(locker.log.lock().unwrap().output_events, [true]);
    assert_eq!(canvas.draw_frame(&mut server), [0xff00ff00; 32]);
    client.sync(&mut server);
    take_keys(&app_keys);
    take_keys(&lock_keys);
    let matched = count.get();
    key(&mut server, 64, KeyState::Pressed, 2);
    key(&mut server, 64, KeyState::Released, 3);
    client.sync(&mut server);
    locker.client.sync(&mut server);
    assert!(take_keys(&app_keys).is_empty());
    assert_eq!(
        count.get(),
        matched,
        "normal desktop bindings must not run while locked"
    );
    assert!(
        take_keys(&lock_keys)
            .iter()
            .any(|event| matches!(event, KeyEvent::Key(64, _, _, _)))
    );
    server.pointer_motion((2., 2.).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus(),
        Some(locker.client.server_surface(&server, &locker.surface).id())
    );
    locker.lock.unlock_and_destroy();
    locker.client.sync(&mut server);
    assert!(!server.session_locked());
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 32]);
    assert!(server.set_keyboard_focus(Some(&id)));
    native.surface.commit();
    client.sync(&mut server);
}

#[test]
fn lock_client_or_surface_destruction_never_reveals_the_desktop_or_allows_a_second_locker() {
    for disconnect in [false, true] {
        let mut server = server();
        let (_client, _native, _image, id) = app(&mut server);
        let mut locker = Locker::new(&mut server);
        locker.map(&mut server);
        locker.confirm(&mut server);
        let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
        assert_eq!(canvas.draw(&server).0, [0xff00ff00; 32]);
        server.take_output_update();
        if disconnect {
            locker.client.disconnect(&mut server);
            wait_for_pool_cleanup(&locker.buffer.as_ref().unwrap().file);
        } else {
            locker.role.destroy();
            locker.client.sync(&mut server);
        }
        assert!(server.session_locked());
        assert!(
            server.take_output_update(),
            "lock removal must wake the display backend"
        );
        assert!(!server.set_keyboard_focus(Some(&id)));
        assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);
        let another = Locker::new(&mut server);
        assert_eq!(another.log.lock().unwrap().finished, 1);
        assert_eq!(another.log.lock().unwrap().locked, 0);
        assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);
    }
}

#[test]
fn stale_protected_frames_cannot_confirm_a_reconfigured_or_replaced_output() {
    let mut server = server();
    let (_client, _native, _image, _id) = app(&mut server);
    let mut locker = Locker::new(&mut server);
    let stale = server.capture_lock_frame().unwrap();
    let config = OutputConfiguration {
        size: (12, 6).into(),
        ..server.output_configuration().unwrap()
    };
    server.configure_output(config);
    server.present_lock_frame(stale);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    assert_eq!(
        locker
            .log
            .lock()
            .unwrap()
            .configures
            .last()
            .map(|(_, w, h)| (*w, *h)),
        Some((12, 6))
    );
    let stale = server.capture_lock_frame().unwrap();
    let retired = server.state.output.as_ref().unwrap().output.downgrade();
    server.replace_output(OutputDescription::nested(), config);
    server.present_lock_frame(stale);
    assert!(
        retired.upgrade().is_none(),
        "lock ownership must not retain a retired output"
    );
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    let surface = locker
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.client.queue.handle(), locker.log.clone());
    let role = locker.lock.get_lock_surface(
        &surface,
        locker.globals.lock().unwrap().outputs.last().unwrap(),
        &locker.client.queue.handle(),
        locker.log.clone(),
    );
    locker.surface = surface;
    locker.role = role;
    locker.client.sync(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    let mut canvas = Canvas::new((12, 6), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xff00ff00; 72]);
    server.set_input_active(false);
    server.set_input_active(true);
    server.flush().unwrap();
    assert!(server.session_locked());
    assert_eq!(canvas.draw(&server).0, [0xff00ff00; 72]);
    server.remove_output();
    server.flush().unwrap();
    assert!(server.session_locked());
    let mut canvas = Canvas::new((12, 6), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 72]);
}

#[test]
fn cached_power_state_cannot_confirm_a_lock_without_an_active_backend_clear() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    server.enable_output_power();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (8, 4).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let (_client, _native, _image, id) = app(&mut server);
    server.set_output_powered(true);
    server.set_output_powered(false);
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);
    server.set_input_active(false);
    server.confirm_cleared_output_lock();
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    server.set_input_active(true);
    server.confirm_cleared_output_lock();
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    assert!(!server.set_keyboard_focus(Some(&id)));
    assert_eq!(canvas.draw(&server).0, [0xff00ff00; 32]);
    server.confirm_cleared_output_lock();
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    locker.unlock(&mut server);
    assert!(!server.session_locked());
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 32]);
}
