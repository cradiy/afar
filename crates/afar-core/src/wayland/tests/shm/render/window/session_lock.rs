use super::*;
use super::{
    keyboard::{Event as KeyEvent, bind as bind_keys, key, take as take_keys},
    scene::Canvas,
};
use crate::wayland::{OperationError, WindowOperation};
use smithay::backend::input::{InputTime, KeyState};
use wayland_client::protocol::wl_output;

use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1 as manager, ext_session_lock_surface_v1 as lock_surface,
    ext_session_lock_v1 as lock,
};

mod multi_output;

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
        server.present_lock_frame(
            server
                .output_identity()
                .as_ref()
                .and_then(|identity| server.capture_lock_frame(identity))
                .unwrap(),
        );
        self.client.sync(server);
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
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
    server.set_keyboard_filter(move |_, _, _, _, locked, _| {
        if !locked {
            matched.set(matched.get() + 1);
        }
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
    for operation in [
        WindowOperation::Focus,
        WindowOperation::Close,
        WindowOperation::Move((2, 0).into()),
        WindowOperation::Resize((1, 1).into()),
        WindowOperation::SetMode(WindowModeAction::ToggleFullscreen),
        WindowOperation::SetMinimized(true),
    ] {
        assert_eq!(
            server.execute_window_operation(&id, operation),
            Err(OperationError::Locked)
        );
    }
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
    let stale = server
        .output_identity()
        .as_ref()
        .and_then(|identity| server.capture_lock_frame(identity))
        .unwrap();
    let config = OutputConfiguration {
        size: (12, 6).into(),
        ..server.output_configuration().unwrap()
    };
    server.configure_output(&server.output_identity().unwrap(), config);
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
    let stale = server
        .output_identity()
        .as_ref()
        .and_then(|identity| server.capture_lock_frame(identity))
        .unwrap();
    let retired = server.state.outputs.focused().unwrap().output.downgrade();
    server.replace_output(
        &server.output_identity().unwrap(),
        OutputDescription::nested(),
        config,
    );
    server.present_lock_frame(stale);
    assert!(
        retired.upgrade().is_none(),
        "lock ownership must not retain a retired output"
    );
    server.confirm_cleared_output_lock(&retired);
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
    server.remove_output(&server.output_identity().unwrap());
    server.flush().unwrap();
    assert!(server.session_locked());
    let mut canvas = Canvas::new((12, 6), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 72]);
}

#[test]
fn headless_lock_requires_backend_confirmation_and_protects_the_returning_output() {
    let mut server = server();
    let (_normal, _native, _image, id) = app(&mut server);
    let configuration = server.output_configuration().unwrap();
    server.set_input_active(false);
    server.remove_output(&server.output_identity().unwrap());
    let mut client = TestClient::connect(&mut server);
    let globals = SharedGlobals::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(&mut server);
    let log = Log::default();
    let lock = globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .lock(&client.queue.handle(), log.clone());
    client.sync(&mut server);
    assert!(server.session_locked());
    assert_eq!(log.lock().unwrap().finished, 0);
    assert_eq!(log.lock().unwrap().locked, 0);
    assert!(
        server
            .output_identity()
            .as_ref()
            .and_then(|identity| server.capture_lock_frame(identity))
            .is_none()
    );
    assert!(!server.set_keyboard_focus(Some(&id)));
    server.flush().unwrap();
    client.sync(&mut server);
    assert_eq!(
        log.lock().unwrap().locked,
        0,
        "logical output removal alone must not confirm locking"
    );
    server.confirm_headless_session_lock();
    client.sync(&mut server);
    assert_eq!(log.lock().unwrap().locked, 1);
    server.publish_output(OutputDescription::nested(), configuration);
    server.set_input_active(true);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), None);
    assert!(!server.set_keyboard_focus(Some(&id)));
    assert_eq!(log.lock().unwrap().locked, 1);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);
    lock.unlock_and_destroy();
    client.sync(&mut server);
    assert!(!server.session_locked());
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 32]);
}

#[test]
fn cached_power_state_cannot_confirm_a_lock_without_an_active_backend_clear() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    server.enable_output_power();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (8, 4).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let (_client, _native, _image, id) = app(&mut server);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    server.set_output_powered(&server.output_identity().unwrap(), false);
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 32]);
    server.set_input_active(false);
    server.confirm_cleared_output_lock(&server.output_identity().unwrap());
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    server.set_input_active(true);
    server.confirm_cleared_output_lock(&server.output_identity().unwrap());
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    assert!(!server.set_keyboard_focus(Some(&id)));
    assert_eq!(canvas.draw(&server).0, [0xff00ff00; 32]);
    server.confirm_cleared_output_lock(&server.output_identity().unwrap());
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    locker.unlock(&mut server);
    assert!(!server.session_locked());
    assert_eq!(canvas.draw(&server).0, [0xffff0000; 32]);
}

#[test]
fn lock_subsurface_hits_share_pointer_touch_and_render_coordinates_without_window_fallthrough() {
    use super::touch;
    let mut server = server();
    server.state.set_touch_available(true);
    let mut output = server.output_configuration().unwrap();
    output.location = (10, 20).into();
    server.configure_output(&server.output_identity().unwrap(), output);
    let (mut normal, native, _image, id) = app(&mut server);
    server.place_window(&id, (10, 20).into());
    let (_normal_pointer, normal_pointer) = pointer::bind(&mut normal, &mut server);
    let (_normal_touch, normal_touch) = touch::bind(&mut normal, &mut server);
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let child = locker
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&locker.client.queue.handle(), Log::default());
    let sub = locker.client.subsurface(&child, &locker.surface);
    sub.set_position(1, 1);
    let child_image = locker.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&child_image.file, 0, &[0xff123456; 4]);
    child_image.attach(&child);
    child.commit();
    let empty = locker
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&locker.client.queue.handle(), ());
    locker.surface.set_input_region(Some(&empty));
    locker.surface.commit();
    locker.client.sync(&mut server);
    locker.confirm(&mut server);
    normal.sync(&mut server);
    pointer::take(&normal_pointer);
    touch::take(&normal_touch);
    let (_lock_pointer, lock_pointer) = pointer::bind(&mut locker.client, &mut server);
    let (_lock_touch, lock_touch) = touch::bind(&mut locker.client, &mut server);
    let point = (11.5, 21.5).into();
    server.pointer_motion(point, InputTime::now());
    server
        .state
        .touch_down(Some(0).into(), point, InputTime::now());
    server.state.touch_frame();
    locker.client.sync(&mut server);
    normal.sync(&mut server);
    let child_id = child.id().protocol_id();
    assert!(pointer::take(&lock_pointer).iter().any(
        |event| matches!(event, pointer::Event::Enter(surface, 0.5, 0.5, _) if *surface == child_id)
    ));
    assert!(
        matches!(touch::take(&lock_touch).as_slice(), [touch::Event::Down(surface, 0, 0.5, 0.5, _), touch::Event::Frame] if *surface == child_id)
    );
    assert!(
        server.window_under(point).is_none(),
        "a lock hit must not select an underlying managed window"
    );
    let mut canvas = super::scene::Canvas::new((8, 4), (10, 20), 1.);
    assert_eq!(canvas.draw(&server).0[9], 0xff123456);
    touch::up(&mut server, 0);
    server.state.touch_frame();
    locker.client.sync(&mut server);
    touch::take(&lock_touch);
    let hole = (10.5, 20.5).into();
    server.pointer_motion(hole, InputTime::now());
    server
        .state
        .touch_down(Some(1).into(), hole, InputTime::now());
    server.state.touch_frame();
    locker.client.sync(&mut server);
    normal.sync(&mut server);
    assert_eq!(server.pointer_focus(), None);
    assert!(touch::take(&lock_touch).is_empty());
    assert!(pointer::take(&normal_pointer).is_empty());
    assert!(touch::take(&normal_touch).is_empty());
    touch::up(&mut server, 1);
    server.state.touch_frame();
    locker.unlock(&mut server);
    server.pointer_motion(hole, InputTime::now());
    server
        .state
        .touch_down(Some(2).into(), hole, InputTime::now());
    server.state.touch_frame();
    normal.sync(&mut server);
    assert_eq!(server.window_under(hole).unwrap().window, id);
    assert!(
        matches!(touch::take(&normal_touch).as_slice(), [touch::Event::Down(surface, 2, 0.5, 0.5, _), touch::Event::Frame] if *surface == native.surface.id().protocol_id())
    );
}
