use super::*;
use smithay::backend::input::InputTime;
use wayland_client::protocol::wl_touch;

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Down(u32, i32, f64, f64, u32),
    Motion(i32, f64, f64),
    Up(i32),
    Frame,
    Cancel,
}
pub(super) type Log = Arc<Mutex<Vec<Event>>>;
impl Dispatch<wl_touch::WlTouch, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            wl_touch::Event::Down {
                surface,
                id,
                x,
                y,
                serial,
                ..
            } => Event::Down(surface.id().protocol_id(), id, x, y, serial),
            wl_touch::Event::Motion { id, x, y, .. } => Event::Motion(id, x, y),
            wl_touch::Event::Up { id, .. } => Event::Up(id),
            wl_touch::Event::Frame => Event::Frame,
            wl_touch::Event::Cancel => Event::Cancel,
            _ => panic!("unexpected touch event {event:?}"),
        });
    }
}
pub(super) fn bind(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (wl_touch::WlTouch, Log) {
    let log = Log::default();
    let touch = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_touch(&client.queue.handle(), log.clone());
    client.sync(server);
    (touch, log)
}
pub(super) fn take(log: &Log) -> Vec<Event> {
    std::mem::take(&mut *log.lock().unwrap())
}
pub(super) fn down(server: &mut WaylandServer, slot: u32, x: f64, y: f64) {
    server
        .state
        .touch_down(Some(slot).into(), (x, y).into(), InputTime::from_millis(10));
}
fn motion(server: &mut WaylandServer, slot: u32, x: f64, y: f64) {
    server
        .state
        .touch_motion(Some(slot).into(), (x, y).into(), InputTime::from_millis(20));
}
pub(super) fn up(server: &mut WaylandServer, slot: u32) {
    server
        .state
        .touch_up(Some(slot).into(), InputTime::from_millis(30));
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.state.set_touch_available(true);
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (32, 16).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}
fn app(server: &mut WaylandServer, x: i32) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(4, 4, wl_shm::Format::Xrgb8888);
    native.map(&mut client, server, &buffer);
    let id = native.id(server, &client);
    server.place_window(&id, (x, 0).into());
    (client, native, buffer, id)
}

#[test]
fn a_touch_sequence_keeps_its_target_updates_moved_origins_and_never_warps_the_pointer() {
    let mut server = server();
    let (mut a, native, _image, id) = app(&mut server, 0);
    let (mut b, other, _bi, _) = app(&mut server, 8);
    let (_touch, log) = bind(&mut a, &mut server);
    let (_other_touch, other_log) = bind(&mut b, &mut server);
    server.pointer_motion((25., 10.).into(), InputTime::from_millis(1));
    down(&mut server, 0, 1., 1.);
    server.state.touch_frame();
    a.sync(&mut server);
    let surface = native.surface.id().protocol_id();
    assert!(
        matches!(take(&log).as_slice(), [Event::Down(s, 0, 1., 1., _), Event::Frame] if *s == surface)
    );
    server.place_window(&id, (2, 3).into());
    let (_late, late) = bind(&mut a, &mut server);
    assert!(
        matches!(take(&late).as_slice(), [Event::Down(s, 0, -1., -2., _), Event::Frame] if *s == surface)
    );
    down(&mut server, 1, 9., 1.);
    motion(&mut server, 0, 10., 2.);
    server.state.touch_frame();
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(
        matches!(take(&log).as_slice(), [Event::Down(s, 1, 7., -2., _), Event::Motion(0, 8., -1.), Event::Frame] if *s == surface)
    );
    assert!(take(&other_log).is_empty());
    up(&mut server, 0);
    up(&mut server, 1);
    server.state.touch_frame();
    a.sync(&mut server);
    assert_eq!(take(&log), [Event::Up(0), Event::Up(1), Event::Frame]);
    down(&mut server, 0, 9., 1.);
    server.state.touch_frame();
    b.sync(&mut server);
    assert!(
        matches!(take(&other_log).as_slice(), [Event::Down(s, 0, 1., 1., _), Event::Frame] if *s == other.surface.id().protocol_id())
    );
    assert_eq!(server.cursor_position(), Some((25., 10.).into()));
    assert_eq!(server.pointer_focus(), None);
}

#[test]
fn unmaps_and_output_loss_cancel_once_and_remapping_does_not_inherit_old_touches() {
    let mut server = server();
    let (mut client, native, image, _) = app(&mut server, 0);
    let (_touch, log) = bind(&mut client, &mut server);
    down(&mut server, 0, 1., 1.);
    server.state.touch_frame();
    client.sync(&mut server);
    take(&log);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Cancel]);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    motion(&mut server, 0, 1., 1.);
    up(&mut server, 0);
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    down(&mut server, 1, 1., 1.);
    server.state.touch_frame();
    client.sync(&mut server);
    take(&log);
    server.remove_output(&server.output_identity().unwrap());
    server.state.cancel_touch();
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Cancel]);
}

#[test]
fn touch_capability_removal_retires_old_objects_and_restoration_requires_new_bindings() {
    let mut server = server();
    let (mut client, _native, _image, _) = app(&mut server, 0);
    let (_old_touch, old) = bind(&mut client, &mut server);
    down(&mut server, 0, 1., 1.);
    server.state.touch_frame();
    client.sync(&mut server);
    take(&old);
    server.state.set_touch_available(false);
    client.sync(&mut server);
    assert_eq!(take(&old), [Event::Cancel]);
    assert!(
        !client
            .probe
            .seat_caps
            .unwrap()
            .contains(wl_seat::Capability::Touch)
    );
    server.state.set_touch_available(true);
    client.sync(&mut server);
    assert!(
        client
            .probe
            .seat_caps
            .unwrap()
            .contains(wl_seat::Capability::Touch)
    );
    let (_new_touch, new) = bind(&mut client, &mut server);
    down(&mut server, 0, 1., 1.);
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(take(&old).is_empty());
    assert!(matches!(
        take(&new).as_slice(),
        [Event::Down(_, 0, 1., 1., _), Event::Frame]
    ));
    client.disconnect(&mut server);
    let (mut next, _native, _image, _) = app(&mut server, 0);
    let (_touch, log) = bind(&mut next, &mut server);
    down(&mut server, 1, 1., 1.);
    server.state.touch_frame();
    next.sync(&mut server);
    assert!(matches!(
        take(&log).as_slice(),
        [Event::Down(_, 1, 1., 1., _), Event::Frame]
    ));
}

#[test]
fn locking_and_suspension_cancel_touch_without_synthetic_idle_activity_or_retargeting() {
    use crate::wayland::tests::idle::{Event as IdleEvent, Observer};
    let mut server = server();
    server.enable_session_lock();
    let (mut client, _native, _image, _) = app(&mut server, 0);
    let (_touch, log) = bind(&mut client, &mut server);
    let mut idle = Observer::new(&mut server);
    let _watch = idle.watch(0, true, 0, 0);
    idle.sync(&mut server);
    idle.take();
    down(&mut server, 0, 1., 1.);
    server.state.touch_frame();
    idle.sync(&mut server);
    assert_eq!(idle.take(), [(0, IdleEvent::Resumed), (0, IdleEvent::Idle)]);
    client.sync(&mut server);
    take(&log);
    let mut locker = super::session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    client.sync(&mut server);
    idle.sync(&mut server);
    assert_eq!(take(&log), [Event::Cancel]);
    assert!(idle.take().is_empty());
    let (_lock_touch, locked) = bind(&mut locker.client, &mut server);
    motion(&mut server, 0, 1., 1.);
    up(&mut server, 0);
    server.state.touch_frame();
    locker.client.sync(&mut server);
    assert!(take(&locked).is_empty());
    down(&mut server, 1, 1., 1.);
    server.state.touch_frame();
    locker.client.sync(&mut server);
    assert!(matches!(
        take(&locked).as_slice(),
        [Event::Down(_, 1, 1., 1., _), Event::Frame]
    ));
    server.set_input_active(false);
    locker.client.sync(&mut server);
    assert_eq!(take(&locked), [Event::Cancel]);
    down(&mut server, 2, 1., 1.);
    server.set_input_active(true);
    motion(&mut server, 1, 1., 1.);
    up(&mut server, 1);
    server.state.touch_frame();
    locker.client.sync(&mut server);
    assert!(take(&locked).is_empty());
}
