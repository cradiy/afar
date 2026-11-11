use super::*;
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::MetadataExt,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1 as hold, zwp_pointer_gesture_pinch_v1 as pinch,
    zwp_pointer_gesture_swipe_v1 as swipe, zwp_pointer_gestures_v1 as manager,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Swipe,
    Pinch,
    Hold,
}
#[derive(Debug)]
enum Event {
    Begin(Kind, u32, u32),
    Update(Kind, f64, f64, f64),
    End(Kind, i32),
}
#[derive(Default)]
pub(super) struct Gestures {
    pub manager: Option<manager::ZwpPointerGesturesV1>,
    active: Option<Kind>,
    events: Vec<Event>,
}
impl Gestures {
    fn record(&mut self, event: Event) {
        match event {
            Event::Begin(kind, _, _) => {
                assert_eq!(
                    self.active.replace(kind),
                    None,
                    "overlapping native gestures"
                );
            }
            Event::Update(kind, _, _, _) => assert_eq!(self.active, Some(kind)),
            Event::End(kind, _) => assert_eq!(self.active.take(), Some(kind)),
        }
        self.events.push(event);
    }
    fn ended(&self, kind: Kind) -> bool {
        matches!(self.events.last(), Some(Event::End(end, 0)) if *end == kind)
    }
}
delegate_noop!(Probe: manager::ZwpPointerGesturesV1);
impl Dispatch<swipe::ZwpPointerGestureSwipeV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &swipe::ZwpPointerGestureSwipeV1,
        event: swipe::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.gestures.record(match event {
            swipe::Event::Begin {
                surface, fingers, ..
            } => Event::Begin(Kind::Swipe, fingers, surface.id().protocol_id()),
            swipe::Event::Update { dx, dy, .. } => Event::Update(Kind::Swipe, dx, dy, 1.),
            swipe::Event::End { cancelled, .. } => Event::End(Kind::Swipe, cancelled),
            _ => unreachable!(),
        });
    }
}
impl Dispatch<pinch::ZwpPointerGesturePinchV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &pinch::ZwpPointerGesturePinchV1,
        event: pinch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.gestures.record(match event {
            pinch::Event::Begin {
                surface, fingers, ..
            } => Event::Begin(Kind::Pinch, fingers, surface.id().protocol_id()),
            pinch::Event::Update { dx, dy, scale, .. } => Event::Update(Kind::Pinch, dx, dy, scale),
            pinch::Event::End { cancelled, .. } => Event::End(Kind::Pinch, cancelled),
            _ => unreachable!(),
        });
    }
}
impl Dispatch<hold::ZwpPointerGestureHoldV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &hold::ZwpPointerGestureHoldV1,
        event: hold::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.gestures.record(match event {
            hold::Event::Begin {
                surface, fingers, ..
            } => Event::Begin(Kind::Hold, fingers, surface.id().protocol_id()),
            hold::Event::End { cancelled, .. } => Event::End(Kind::Hold, cancelled),
            _ => unreachable!(),
        });
    }
}
pub(super) struct VirtualDevice {
    pub child: ChildGuard,
    pub device: u64,
}
pub(super) fn open_by(pid: u32, device: u64) -> bool {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .any(|entry| {
            entry.is_ok_and(|entry| {
                entry
                    .path()
                    .metadata()
                    .is_ok_and(|metadata| metadata.rdev() == device)
            })
        })
}
impl VirtualDevice {
    pub fn new(
        connection: &Connection,
        queue: &mut EventQueue<Probe>,
        state: &mut Probe,
        pid: u32,
        touchscreen: bool,
    ) -> Self {
        let executable = std::env::var_os("ELARA_NATIVE_UINPUT_HELPER")
            .expect("isolated guest requires the uinput touchpad helper");
        let mut command = Command::new(executable);
        if touchscreen {
            command.arg("touchscreen");
        }
        let mut child = ChildGuard(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.as_mut().unwrap();
        assert_ne!(
            poll(
                &mut [PollFd::new(&*stdout, PollFlags::IN)],
                Some(&Timespec {
                    tv_sec: 5,
                    tv_nsec: 0
                })
            )
            .unwrap(),
            0
        );
        let mut path = String::new();
        BufReader::new(stdout).read_line(&mut path).unwrap();
        let device = std::fs::metadata(path.trim()).unwrap().rdev();
        until(connection, queue, state, |_| open_by(pid, device));
        Self { child, device }
    }
    pub fn send(&mut self, command: u8) {
        let input = self.child.0.stdin.as_mut().unwrap();
        input.write_all(&[command]).unwrap();
        input.flush().unwrap();
    }
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    pid: u32,
    target: u32,
) {
    queue.roundtrip(state).unwrap();
    let manager = state.gestures.manager.as_ref().unwrap();
    let pointer = state.pointer.as_ref().unwrap();
    let swipe = manager.get_swipe_gesture(pointer, qh, ());
    let pinch = manager.get_pinch_gesture(pointer, qh, ());
    let hold = manager.get_hold_gesture(pointer, qh, ());
    queue.roundtrip(state).unwrap();
    let mut touchpad = VirtualDevice::new(connection, queue, state, pid, false);
    let clicks = state.buttons.len();
    touchpad.send(b'T');
    until(connection, queue, state, |state| {
        state.buttons.len() > clicks
            && state.last_button == Some((0x110, wl_pointer::ButtonState::Released))
    });
    assert_eq!(state.buttons.last(), Some(&(target, 0x110)));
    let keys = state.keys.len();
    marker("TOUCHPAD_DRAG_ARM");
    until(connection, queue, state, |state| {
        state.keys[keys..].contains(&(target, 56))
    });
    let endpoint = elara_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let mut control = elara_control::Client::connect(&endpoint).unwrap();
    let before = control.call("state.get", elara_control::json!({})).unwrap();
    let handle = before["focused_window"].clone();
    let old = before["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == handle)
        .unwrap()["geometry"]
        .clone();
    let point = state.pointer_position.unwrap();
    let enters = state.pointer_enters;
    let clicks = state.buttons.len();
    touchpad.send(b'A');
    until(connection, queue, state, |state| {
        state.pointer_surface.is_none()
    });
    until(connection, queue, state, |_| {
        let dragging = control.call("state.get", elara_control::json!({})).unwrap();
        dragging["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == handle)
            .unwrap()["geometry"]["x"]
            != old["x"]
    });
    touchpad.send(b'R');
    touchpad.send(b'U');
    until(connection, queue, state, |state| {
        state.pointer_enters > enters && state.pointer_surface == Some(target)
    });
    let actual = state.pointer_position.unwrap();
    let tolerance = 0.5 + 1. / 256.;
    assert!(
        (actual.0 - point.0).abs() <= tolerance && (actual.1 - point.1).abs() <= tolerance,
        "tap-and-drag lost its grabbed content point: {point:?} -> {actual:?}"
    );
    assert_eq!(
        state.buttons.len(),
        clicks,
        "desktop tap-and-drag leaked a button to the client"
    );
    let after = control.call("state.get", elara_control::json!({})).unwrap();
    let moved = &after["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == handle)
        .unwrap()["geometry"];
    control.call("command.execute", elara_control::json!({"action":"window.move", "target":handle,
        "args":{"dx":old["x"].as_i64().unwrap() - moved["x"].as_i64().unwrap(), "dy":old["y"].as_i64().unwrap() - moved["y"].as_i64().unwrap()}})).unwrap();

    let releases = state.key_releases.len();
    marker("TOUCHPAD_DRAG_RELEASE");
    until(connection, queue, state, |state| {
        state.key_releases[releases..].contains(&(target, 56))
            && state.pointer_surface == Some(target)
    });
    println!(
        "native session: libinput touchpad tapping delivers left click; modifier tap-and-drag moves the window without leaking button edges"
    );
    for (command, kind, fingers) in [
        (b'H', Kind::Hold, 3),
        (b'S', Kind::Swipe, 3),
        (b'P', Kind::Pinch, 2),
    ] {
        state.gestures.events.clear();
        touchpad.send(command);
        until(connection, queue, state, |state| state.gestures.ended(kind));
        assert!(state.gestures.events.iter().any(|event| matches!(event,
            Event::Begin(start, count, surface) if *start == kind && *count == fingers && *surface == target)),
            "wrong native gesture target: {:?}", state.gestures.events);
        if kind == Kind::Swipe {
            assert!(state.gestures.events.iter().any(|event| matches!(event, Event::Update(Kind::Swipe, dx, dy, _) if dx.abs() + dy.abs() > 0.)));
        }
        if kind == Kind::Pinch {
            assert!(state.gestures.events.iter().any(
                |event| matches!(event, Event::Update(Kind::Pinch, _, _, scale) if *scale > 1.)
            ));
        }
    }
    state.gestures.events.clear();
    touchpad.send(b'B');
    until(connection, queue, state, |state| {
        state.gestures.active == Some(Kind::Hold)
    });
    let mut second = VirtualDevice::new(connection, queue, state, pid, false);
    second.send(b'B');
    until(connection, queue, state, |state| {
        state
            .gestures
            .events
            .iter()
            .filter(|event| matches!(event, Event::Begin(Kind::Hold, _, _)))
            .count()
            == 2
    });
    let events = state.gestures.events.len();
    let old_device = touchpad.device;
    drop(touchpad);
    until(connection, queue, state, |_| !open_by(pid, old_device));
    queue.roundtrip(state).unwrap();
    assert_eq!(
        state.gestures.events.len(),
        events,
        "an old device removal cancelled the new device's gesture"
    );
    let current_device = second.device;
    drop(second);
    until(connection, queue, state, |state| {
        state.gestures.active.is_none() && !open_by(pid, current_device)
    });
    // uinput removal releases contacts; libinput ends the hold before DeviceRemoved.
    assert!(
        matches!(
            state.gestures.events.as_slice(),
            [
                Event::Begin(Kind::Hold, 3, _),
                Event::End(Kind::Hold, 1),
                Event::Begin(Kind::Hold, 3, _),
                Event::End(Kind::Hold, 0)
            ]
        ),
        "device handoff events: {:?}",
        state.gestures.events
    );
    swipe.destroy();
    pinch.destroy();
    hold.destroy();
    queue.roundtrip(state).unwrap();
    assert_eq!(state.pointer_surface, Some(target));
    println!(
        "native session: real uinput/libinput swipe, pinch and hold reach Wayland; device handoff and removal retire only their own stream"
    );
}
