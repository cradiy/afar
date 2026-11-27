use super::*;
use crate::wayland::pointer_gestures::Kind;
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1 as hold, zwp_pointer_gesture_pinch_v1 as pinch,
    zwp_pointer_gesture_swipe_v1 as swipe, zwp_pointer_gestures_v1 as manager,
};

type Globals = Arc<Mutex<Option<manager::ZwpPointerGesturesV1>>>;
#[derive(Debug, PartialEq)]
enum Gesture {
    Begin(Kind, u32, u32, u32),
    Swipe(u32, f64, f64),
    Pinch(u32, f64, f64, f64, f64),
    End(Kind, u32, i32),
}
type Log = Arc<Mutex<Vec<Gesture>>>;
impl Dispatch<wl_registry::WlRegistry, Globals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &Globals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_pointer_gestures_v1"
        {
            assert_eq!(version, 3);
            *globals.lock().unwrap() = Some(registry.bind(name, 3, qh, ()));
        }
    }
}
delegate_noop!(Probe: manager::ZwpPointerGesturesV1);
impl Dispatch<swipe::ZwpPointerGestureSwipeV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &swipe::ZwpPointerGestureSwipeV1,
        event: swipe::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            swipe::Event::Begin {
                time,
                surface,
                fingers,
                ..
            } => Gesture::Begin(Kind::Swipe, time, surface.id().protocol_id(), fingers),
            swipe::Event::Update { time, dx, dy } => Gesture::Swipe(time, dx, dy),
            swipe::Event::End {
                time, cancelled, ..
            } => Gesture::End(Kind::Swipe, time, cancelled),
            _ => unreachable!(),
        });
    }
}
impl Dispatch<pinch::ZwpPointerGesturePinchV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &pinch::ZwpPointerGesturePinchV1,
        event: pinch::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            pinch::Event::Begin {
                time,
                surface,
                fingers,
                ..
            } => Gesture::Begin(Kind::Pinch, time, surface.id().protocol_id(), fingers),
            pinch::Event::Update {
                time,
                dx,
                dy,
                scale,
                rotation,
            } => Gesture::Pinch(time, dx, dy, scale, rotation),
            pinch::Event::End {
                time, cancelled, ..
            } => Gesture::End(Kind::Pinch, time, cancelled),
            _ => unreachable!(),
        });
    }
}
impl Dispatch<hold::ZwpPointerGestureHoldV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &hold::ZwpPointerGestureHoldV1,
        event: hold::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            hold::Event::Begin {
                time,
                surface,
                fingers,
                ..
            } => Gesture::Begin(Kind::Hold, time, surface.id().protocol_id(), fingers),
            hold::Event::End {
                time, cancelled, ..
            } => Gesture::End(Kind::Hold, time, cancelled),
            _ => unreachable!(),
        });
    }
}

struct Bound {
    manager: manager::ZwpPointerGesturesV1,
    pointer: wl_pointer::WlPointer,
    pointer_events: Events,
    swipe: swipe::ZwpPointerGestureSwipeV1,
    _pinch: pinch::ZwpPointerGesturePinchV1,
    _hold: hold::ZwpPointerGestureHoldV1,
    log: Log,
}
fn bind_gestures(client: &mut TestClient, server: &mut WaylandServer) -> Bound {
    let globals = Globals::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    let (pointer, pointer_events) = bind(client, server);
    let manager = globals.lock().unwrap().take().unwrap();
    let log = Log::default();
    let qh = client.queue.handle();
    let swipe = manager.get_swipe_gesture(&pointer, &qh, log.clone());
    let pinch = manager.get_pinch_gesture(&pointer, &qh, log.clone());
    let hold = manager.get_hold_gesture(&pointer, &qh, log.clone());
    client.sync(server);
    Bound {
        manager,
        pointer,
        pointer_events,
        swipe,
        _pinch: pinch,
        _hold: hold,
        log,
    }
}
fn time(ms: u64) -> InputTime {
    InputTime::from_micros(ms * 1000)
}
fn take_gestures(log: &Log) -> Vec<Gesture> {
    std::mem::take(&mut *log.lock().unwrap())
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_pointer_gestures();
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
fn app(server: &mut WaylandServer, x: i32) -> (TestClient, Native, TestBuffer) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(4, 4, wl_shm::Format::Xrgb8888);
    native.map(&mut client, server, &buffer);
    server.place_window(&native.id(server, &client), (x, 0).into());
    (client, native, buffer)
}

#[test]
fn gestures_are_mutually_exclusive_and_late_objects_do_not_join_a_running_sequence() {
    let mut server = server();
    let (mut client, native, _buffer) = app(&mut server, 0);
    let bound = bind_gestures(&mut client, &mut server);
    let surface = native.surface.id().protocol_id();
    server.pointer_motion((1., 1.).into(), time(1));
    assert!(server.state.gesture_begin(Kind::Hold, 2, time(10)));
    assert!(server.state.gesture_begin(Kind::Swipe, 3, time(20)));
    client.sync(&mut server);
    let late = Log::default();
    let _late =
        bound
            .manager
            .get_swipe_gesture(&bound.pointer, &client.queue.handle(), late.clone());
    bound.manager.release();
    client.sync(&mut server);
    server
        .state
        .gesture_swipe_update((4.25, -2.5).into(), time(21));
    assert!(server.state.gesture_begin(Kind::Pinch, 2, time(30)));
    server
        .state
        .gesture_pinch_update((1.5, 2.25).into(), 1.25, -15., time(31));
    server.state.gesture_end(Kind::Pinch, false, time(40));
    server
        .state
        .gesture_pinch_update((9., 9.).into(), 2., 0., time(41));
    server.state.gesture_end(Kind::Pinch, false, time(42));
    client.sync(&mut server);
    assert_eq!(
        take_gestures(&bound.log),
        [
            Gesture::Begin(Kind::Hold, 10, surface, 2),
            Gesture::End(Kind::Hold, 20, 1),
            Gesture::Begin(Kind::Swipe, 20, surface, 3),
            Gesture::Swipe(21, 4.25, -2.5),
            Gesture::End(Kind::Swipe, 30, 1),
            Gesture::Begin(Kind::Pinch, 30, surface, 2),
            Gesture::Pinch(31, 1.5, 2.25, 1.25, -15.),
            Gesture::End(Kind::Pinch, 40, 0),
        ]
    );
    assert!(take_gestures(&late).is_empty());
}

#[test]
fn focus_changes_and_unmaps_cancel_without_retargeting_updates_or_remaps() {
    let mut server = server();
    let (mut a, _first, _first_buffer) = app(&mut server, 0);
    let (mut b, second, second_buffer) = app(&mut server, 4);
    let first = bind_gestures(&mut a, &mut server);
    let next = bind_gestures(&mut b, &mut server);
    server.pointer_motion((1., 1.).into(), time(1));
    server.state.gesture_begin(Kind::Swipe, 3, time(10));
    a.sync(&mut server);
    take_gestures(&first.log);
    server.pointer_motion((5., 1.).into(), time(20));
    server
        .state
        .gesture_swipe_update((10., 0.).into(), time(21));
    server.state.gesture_end(Kind::Swipe, false, time(22));
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        take_gestures(&first.log),
        [Gesture::End(Kind::Swipe, 20, 1)]
    );
    assert!(take_gestures(&next.log).is_empty());
    server.state.gesture_begin(Kind::Pinch, 2, time(30));
    b.sync(&mut server);
    take_gestures(&next.log);
    second.surface.attach(None, 0, 0);
    second.surface.commit();
    b.sync(&mut server);
    assert!(matches!(
        take_gestures(&next.log).as_slice(),
        [Gesture::End(Kind::Pinch, _, 1)]
    ));
    second.map(&mut b, &mut server, &second_buffer);
    server.place_window(&second.id(&server, &b), (4, 0).into());
    server
        .state
        .gesture_pinch_update((4., 0.).into(), 1.5, 0., time(40));
    server.state.gesture_end(Kind::Pinch, false, time(41));
    b.sync(&mut server);
    assert!(take_gestures(&next.log).is_empty());
    server.state.gesture_begin(Kind::Hold, 1, time(50));
    b.sync(&mut server);
    assert_eq!(
        take_gestures(&next.log),
        [Gesture::Begin(
            Kind::Hold,
            50,
            second.surface.id().protocol_id(),
            1
        )]
    );
    b.disconnect(&mut server);
    server.pointer_motion((1., 1.).into(), time(60));
    server.state.gesture_begin(Kind::Swipe, 3, time(61));
    server.state.gesture_end(Kind::Swipe, false, time(62));
    a.sync(&mut server);
    assert!(matches!(
        take_gestures(&first.log).as_slice(),
        [
            Gesture::Begin(Kind::Swipe, 61, _, 3),
            Gesture::End(Kind::Swipe, 62, 0)
        ]
    ));
}

#[test]
fn implicit_grabs_keep_the_original_target_and_window_grabs_cancel_gestures() {
    let mut server = server();
    let (mut client, native, _buffer) = app(&mut server, 0);
    let (mut other, _second, _second_buffer) = app(&mut server, 4);
    let first = bind_gestures(&mut client, &mut server);
    let next = bind_gestures(&mut other, &mut server);
    server.pointer_motion((1., 1.).into(), time(1));
    server.pointer_button(272, ButtonState::Pressed, time(10));
    server.state.gesture_begin(Kind::Swipe, 3, time(11));
    server.pointer_motion((5., 1.).into(), time(12));
    server.state.gesture_swipe_update((2., 0.).into(), time(13));
    server.pointer_button(272, ButtonState::Released, time(14));
    client.sync(&mut server);
    other.sync(&mut server);
    assert_eq!(
        take_gestures(&first.log),
        [
            Gesture::Begin(Kind::Swipe, 11, native.surface.id().protocol_id(), 3),
            Gesture::Swipe(13, 2., 0.),
            Gesture::End(Kind::Swipe, 14, 1)
        ]
    );
    assert!(take_gestures(&next.log).is_empty());
    server.pointer_motion((1., 1.).into(), time(20));
    take(&first.pointer_events);
    server.pointer_button(272, ButtonState::Pressed, time(21));
    server.state.gesture_begin(Kind::Hold, 1, time(22));
    client.sync(&mut server);
    let serial = take(&first.pointer_events)
        .into_iter()
        .find_map(|event| {
            if let Event::Button(_, wl_pointer::ButtonState::Pressed, serial) = event {
                Some(serial)
            } else {
                None
            }
        })
        .unwrap();
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert!(server.pointer_grabbed());
    assert!(matches!(
        take_gestures(&first.log).as_slice(),
        [
            Gesture::Begin(Kind::Hold, 22, _, 1),
            Gesture::End(Kind::Hold, _, 1)
        ]
    ));
    assert!(!server.state.gesture_begin(Kind::Swipe, 3, time(23)));
    server.pointer_button(272, ButtonState::Released, time(24));
    client.sync(&mut server);
    assert!(take_gestures(&first.log).is_empty());
}

#[test]
fn locking_and_seat_suspension_cancel_once_without_synthetic_idle_activity() {
    use crate::wayland::tests::idle::{Event as IdleEvent, Observer};
    let mut server = server();
    server.enable_session_lock();
    let (mut client, _native, _buffer) = app(&mut server, 0);
    let bound = bind_gestures(&mut client, &mut server);
    let mut idle = Observer::new(&mut server);
    let _notification = idle.watch(0, true, 0, 0);
    idle.sync(&mut server);
    idle.take();
    server.pointer_motion((1., 1.).into(), time(1));
    idle.sync(&mut server);
    idle.take();
    server.state.gesture_begin(Kind::Hold, 2, time(10));
    idle.sync(&mut server);
    assert_eq!(idle.take(), [(0, IdleEvent::Resumed), (0, IdleEvent::Idle)]);
    let mut locker = super::super::session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    client.sync(&mut server);
    idle.sync(&mut server);
    assert!(idle.take().is_empty());
    assert!(matches!(
        take_gestures(&bound.log).as_slice(),
        [
            Gesture::Begin(Kind::Hold, 10, _, 2),
            Gesture::End(Kind::Hold, _, 1)
        ]
    ));
    let locked = bind_gestures(&mut locker.client, &mut server);
    server.pointer_motion((1., 1.).into(), time(20));
    server.state.gesture_begin(Kind::Swipe, 3, time(21));
    locker.client.sync(&mut server);
    take_gestures(&locked.log);
    server.set_input_active(false);
    locker.client.sync(&mut server);
    assert!(matches!(
        take_gestures(&locked.log).as_slice(),
        [Gesture::End(Kind::Swipe, _, 1)]
    ));
    server.state.gesture_swipe_update((1., 0.).into(), time(22));
    server.state.gesture_end(Kind::Swipe, false, time(23));
    server.set_input_active(true);
    server.pointer_motion((1., 1.).into(), time(30));
    server.state.gesture_swipe_update((1., 0.).into(), time(31));
    server.state.gesture_end(Kind::Swipe, false, time(32));
    locker.client.sync(&mut server);
    assert!(take_gestures(&locked.log).is_empty());
    server.state.gesture_begin(Kind::Swipe, 3, time(40));
    locker.client.sync(&mut server);
    take_gestures(&locked.log);
    locked.swipe.destroy();
    locker.client.sync(&mut server);
    server.state.gesture_swipe_update((1., 0.).into(), time(41));
    server.state.gesture_end(Kind::Swipe, false, time(42));
    locker.client.sync(&mut server);
    assert!(take_gestures(&locked.log).is_empty());
}

#[test]
fn enabled_compositor_swipe_intercepts_configured_fingers_without_blocking_other_gestures() {
    use crate::wayland::{CompositorGestureEvent, SwipeAxis, TouchpadGestureConfig};

    let mut server = server();
    let (mut client, native, _buffer) = app(&mut server, 0);
    let bound = bind_gestures(&mut client, &mut server);
    server.pointer_motion((1., 1.).into(), time(1));
    client.sync(&mut server);
    let surface_id = native.surface.id().protocol_id();

    // Default config disables compositor interception so client receives 3-finger swipes.
    assert!(!server.touchpad_gestures().enabled);
    assert!(server.gesture_swipe_begin(3, time(10)));
    server.gesture_swipe_update((20., 0.).into(), time(11));
    server.gesture_swipe_end(false, time(12));
    client.sync(&mut server);
    assert!(server.take_compositor_gestures().is_empty());
    assert!(matches!(
        take_gestures(&bound.log).as_slice(),
        [
            Gesture::Begin(Kind::Swipe, 10, id, 3),
            Gesture::Swipe(11, dx, dy),
            Gesture::End(Kind::Swipe, 12, 0),
        ] if *id == surface_id && (*dx - 20.).abs() < 1e-6 && dy.abs() < 1e-6
    ));

    // Enabling 3-finger compositor swipes intercepts them (even over empty desktop).
    server.set_touchpad_gestures(TouchpadGestureConfig {
        enabled: true,
        swipe_fingers: 3,
        swipe_threshold: 120,
        natural: false,
    });
    server.pointer_motion((7., 3.).into(), time(20)); // Outside any window
    assert!(server.gesture_swipe_begin(3, time(21)));
    server.gesture_swipe_update((0., -24.).into(), time(22));
    server.gesture_swipe_end(false, time(23));
    client.sync(&mut server);
    assert!(take_gestures(&bound.log).is_empty());
    assert_eq!(
        server.take_compositor_gestures(),
        vec![
            CompositorGestureEvent::SwipeBegin { fingers: 3 },
            CompositorGestureEvent::SwipeUpdate {
                dx: 0.,
                dy: -24.,
                total_dx: 0.,
                total_dy: -24.,
                axis: Some(SwipeAxis::Vertical),
            },
            CompositorGestureEvent::SwipeEnd {
                cancelled: false,
                total_dx: 0.,
                total_dy: -24.,
                axis: Some(SwipeAxis::Vertical),
            },
        ]
    );

    // Non-matching finger count and 2-finger pinch still forward to focused client.
    server.pointer_motion((1., 1.).into(), time(30));
    assert!(server.gesture_swipe_begin(4, time(31)));
    server.gesture_swipe_end(false, time(32));
    assert!(server.state.gesture_begin(Kind::Pinch, 2, time(33)));
    server.state.gesture_end(Kind::Pinch, false, time(34));
    client.sync(&mut server);
    assert!(server.take_compositor_gestures().is_empty());
    assert!(matches!(
        take_gestures(&bound.log).as_slice(),
        [
            Gesture::Begin(Kind::Swipe, 31, _, 4),
            Gesture::End(Kind::Swipe, 32, 0),
            Gesture::Begin(Kind::Pinch, 33, _, 2),
            Gesture::End(Kind::Pinch, 34, 0),
        ]
    ));

    // Session lock suppresses compositor interception and passes swipe to lock surface.
    server.enable_session_lock();
    let mut locker = super::super::session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    let locked = bind_gestures(&mut locker.client, &mut server);
    server.pointer_motion((1., 1.).into(), time(40));
    assert!(server.gesture_swipe_begin(3, time(41)));
    server.gesture_swipe_end(false, time(42));
    locker.client.sync(&mut server);
    assert!(server.take_compositor_gestures().is_empty());
    assert!(matches!(
        take_gestures(&locked.log).as_slice(),
        [
            Gesture::Begin(Kind::Swipe, 41, _, 3),
            Gesture::End(Kind::Swipe, 42, 0),
        ]
    ));
}
