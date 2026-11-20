use super::*;
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState},
    input::{keyboard::Keycode, pointer::AxisFrame},
};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_touch};
use wayland_protocols::wp::input_timestamps::zv1::client::{
    zwp_input_timestamps_manager_v1::ZwpInputTimestampsManagerV1 as Manager,
    zwp_input_timestamps_v1::{self, ZwpInputTimestampsV1 as Timestamps},
};

type Global = Arc<Mutex<Option<Manager>>>;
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
            && interface == "zwp_input_timestamps_manager_v1"
        {
            assert_eq!(version, 1);
            *global.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);

#[derive(Debug, Clone, PartialEq)]
enum Event {
    Timestamp(u32, u64, u32),
    Input(u32, &'static str, u32),
}
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Event>>>);
impl Log {
    fn input(&self, device: &impl Proxy, name: &'static str, time: u32) {
        self.0
            .lock()
            .unwrap()
            .push(Event::Input(device.id().protocol_id(), name, time));
    }
    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}
struct TimestampLog(Log, u32);
impl Dispatch<Timestamps, TimestampLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Timestamps,
        event: zwp_input_timestamps_v1::Event,
        log: &TimestampLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwp_input_timestamps_v1::Event::Timestamp {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
        } = event
        else {
            unreachable!()
        };
        log.0.0.lock().unwrap().push(Event::Timestamp(
            log.1,
            (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo),
            tv_nsec,
        ));
    }
}
impl Dispatch<wl_pointer::WlPointer, Log> for Probe {
    fn event(
        _: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion { time, .. } => log.input(pointer, "motion", time),
            wl_pointer::Event::Button { time, .. } => log.input(pointer, "button", time),
            wl_pointer::Event::Axis { time, axis, .. } => log.input(
                pointer,
                if axis.into_result().unwrap() == wl_pointer::Axis::HorizontalScroll {
                    "axis-x"
                } else {
                    "axis-y"
                },
                time,
            ),
            wl_pointer::Event::AxisStop { time, axis } => log.input(
                pointer,
                if axis.into_result().unwrap() == wl_pointer::Axis::HorizontalScroll {
                    "stop-x"
                } else {
                    "stop-y"
                },
                time,
            ),
            _ => (),
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, Log> for Probe {
    fn event(
        _: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key { time, .. } = event {
            log.input(keyboard, "key", time);
        }
    }
}
impl Dispatch<wl_touch::WlTouch, Log> for Probe {
    fn event(
        _: &mut Self,
        touch: &wl_touch::WlTouch,
        event: wl_touch::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { time, .. } => log.input(touch, "down", time),
            wl_touch::Event::Motion { time, .. } => log.input(touch, "touch-motion", time),
            wl_touch::Event::Up { time, .. } => log.input(touch, "up", time),
            _ => (),
        }
    }
}
fn manager(client: &mut TestClient, server: &mut WaylandServer) -> Manager {
    let global = Global::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    global.lock().unwrap().clone().unwrap()
}
fn app(server: &mut WaylandServer) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(8, 8, wl_shm::Format::Xrgb8888);
    native.map(&mut client, server, &buffer);
    let id = native.id(server, &client);
    server.place_window(&id, (0, 0).into());
    (client, native, buffer, id)
}
fn pair(
    device: &impl Proxy,
    name: &'static str,
    seconds: u64,
    nanoseconds: u32,
    millis: u32,
) -> [Event; 2] {
    [
        Event::Timestamp(device.id().protocol_id(), seconds, nanoseconds),
        Event::Input(device.id().protocol_id(), name, millis),
    ]
}
fn stamp_log(log: &Log, device: &impl Proxy) -> TimestampLog {
    TimestampLog(log.clone(), device.id().protocol_id())
}

#[test]
fn pointer_timestamps_precede_each_timed_event_and_preserve_submillisecond_and_wrapped_times() {
    let mut server = WaylandServer::new().unwrap();
    let (mut client, _native, _buffer, _) = app(&mut server);
    let manager = manager(&mut client, &mut server);
    let log = Log::default();
    let pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), log.clone());
    let _timestamps =
        manager.get_pointer_timestamps(&pointer, &client.queue.handle(), stamp_log(&log, &pointer));
    client.sync(&mut server);
    // Focus acquisition has no core timestamp; the next motion does.
    let time = InputTime::from_micros(((1u64 << 32) + 17) * 1_000_000 + 123_456);
    server.pointer_motion((1., 1.).into(), time);
    client.sync(&mut server);
    assert!(log.take().is_empty());
    server.pointer_motion((2., 2.).into(), time);
    server.pointer_button(0x110, ButtonState::Pressed, time);
    server.pointer_button(0x110, ButtonState::Released, time);
    server.pointer_axis(
        AxisFrame::new(time)
            .source(AxisSource::Finger)
            .value(Axis::Horizontal, 3.)
            .value(Axis::Vertical, 4.),
    );
    server.pointer_axis(
        AxisFrame::new(time)
            .stop(Axis::Horizontal)
            .stop(Axis::Vertical),
    );
    client.sync(&mut server);
    let expected: Vec<_> = [
        "motion", "button", "button", "axis-x", "axis-y", "stop-x", "stop-y",
    ]
    .into_iter()
    .flat_map(|name| pair(&pointer, name, 0x1_0000_0011, 123_456_000, 17_123))
    .collect();
    assert_eq!(log.take(), expected);
    // A metadata-only axis frame must not leave an unmatched timestamp behind.
    server.pointer_axis(AxisFrame::new(time).source(AxisSource::Finger));
    client.sync(&mut server);
    assert!(log.take().is_empty());
}

#[test]
fn subscriptions_follow_individual_resources_and_survive_manager_destruction_without_reviving_released_inputs()
 {
    let mut server = WaylandServer::new().unwrap();
    let (mut client, _native, _buffer, _) = app(&mut server);
    let manager = manager(&mut client, &mut server);
    let log = Log::default();
    let seat = client.probe.seat.as_ref().unwrap();
    let pointer = seat.get_pointer(&client.queue.handle(), log.clone());
    let other = seat.get_pointer(&client.queue.handle(), log.clone());
    let first =
        manager.get_pointer_timestamps(&pointer, &client.queue.handle(), stamp_log(&log, &pointer));
    let second =
        manager.get_pointer_timestamps(&pointer, &client.queue.handle(), stamp_log(&log, &pointer));
    client.sync(&mut server);
    let time = InputTime::from_micros(8_765_432);
    server.pointer_motion((1., 1.).into(), time);
    client.sync(&mut server);
    log.take();
    server.pointer_motion((2., 2.).into(), time);
    client.sync(&mut server);
    let events = log.take();
    let [stamp, input] = pair(&pointer, "motion", 8, 765_432_000, 8_765);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Timestamp(..)))
            .count(),
        2
    );
    assert!(
        events
            .windows(3)
            .any(|events| events == [stamp.clone(), stamp.clone(), input.clone()])
    );
    assert!(events.contains(&Event::Input(
        other.id().protocol_id(),
        "motion",
        time.millis()
    )));
    first.destroy();
    manager.destroy();
    client.sync(&mut server);
    server.pointer_motion((3., 3.).into(), time);
    client.sync(&mut server);
    let events = log.take();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Timestamp(..)))
            .count(),
        1
    );
    pointer.release();
    let replacement = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), log.clone());
    client.sync(&mut server);
    log.take();
    server.pointer_motion((4., 4.).into(), time);
    client.sync(&mut server);
    assert_eq!(
        log.take()
            .iter()
            .filter(|event| matches!(event, Event::Timestamp(..)))
            .count(),
        0
    );
    second.destroy();
    other.release();
    replacement.release();
    client.sync(&mut server);
    client.disconnect(&mut server);
    assert!(server.windows().next().is_none());
}

#[test]
fn keyboard_timestamps_follow_keyboard_focus_and_do_not_escape_suspended_input() {
    let mut server = WaylandServer::new().unwrap();
    let (mut a, _an, _ab, aid) = app(&mut server);
    let (mut b, _bn, _bb, bid) = app(&mut server);
    let ma = manager(&mut a, &mut server);
    let mb = manager(&mut b, &mut server);
    let la = Log::default();
    let lb = Log::default();
    let ka = a
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&a.queue.handle(), la.clone());
    let kb = b
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&b.queue.handle(), lb.clone());
    let _ta = ma.get_keyboard_timestamps(&ka, &a.queue.handle(), stamp_log(&la, &ka));
    let _tb = mb.get_keyboard_timestamps(&kb, &b.queue.handle(), stamp_log(&lb, &kb));
    a.sync(&mut server);
    b.sync(&mut server);
    let time = InputTime::from_micros(123_456_789);
    for (id, expected, other, device) in [(&aid, &la, &lb, &ka), (&bid, &lb, &la, &kb)] {
        server.set_keyboard_focus(Some(id));
        server.keyboard_key(Keycode::new(30 + 8), KeyState::Pressed, time);
        server.keyboard_key(Keycode::new(30 + 8), KeyState::Released, time);
        a.sync(&mut server);
        b.sync(&mut server);
        assert_eq!(
            expected.take(),
            pair(device, "key", 123, 456_789_000, 123_456)
                .into_iter()
                .chain(pair(device, "key", 123, 456_789_000, 123_456))
                .collect::<Vec<_>>()
        );
        assert!(other.take().is_empty());
    }
    server.set_input_active(false);
    a.sync(&mut server);
    b.sync(&mut server);
    la.take();
    lb.take();
    server.keyboard_key(Keycode::new(30 + 8), KeyState::Pressed, time);
    server.keyboard_key(Keycode::new(30 + 8), KeyState::Released, time);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(la.take().is_empty());
    assert!(lb.take().is_empty());
}

#[test]
fn touch_timestamps_cover_contacts_and_old_subscriptions_stay_inert_after_capability_replacement() {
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
    let (mut client, _native, _buffer, _) = app(&mut server);
    let manager = manager(&mut client, &mut server);
    let log = Log::default();
    let touch = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_touch(&client.queue.handle(), log.clone());
    let _timestamps =
        manager.get_touch_timestamps(&touch, &client.queue.handle(), stamp_log(&log, &touch));
    client.sync(&mut server);
    let time = InputTime::from_micros(77_888_999);
    server
        .state
        .touch_down(Some(0).into(), (1., 1.).into(), time);
    server
        .state
        .touch_motion(Some(0).into(), (2., 2.).into(), time);
    server.state.touch_up(Some(0).into(), time);
    server.state.touch_frame();
    client.sync(&mut server);
    assert_eq!(
        log.take(),
        ["down", "touch-motion", "up"]
            .into_iter()
            .flat_map(|name| pair(&touch, name, 77, 888_999_000, 77_888))
            .collect::<Vec<_>>()
    );
    server.state.set_touch_available(false);
    server.state.set_touch_available(true);
    client.sync(&mut server);
    let replacement = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_touch(&client.queue.handle(), log.clone());
    client.sync(&mut server);
    server
        .state
        .touch_down(Some(0).into(), (1., 1.).into(), time);
    server.state.touch_up(Some(0).into(), time);
    server.state.touch_frame();
    client.sync(&mut server);
    assert_eq!(
        log.take(),
        vec![
            Event::Input(replacement.id().protocol_id(), "down", time.millis()),
            Event::Input(replacement.id().protocol_id(), "up", time.millis())
        ]
    );
}
