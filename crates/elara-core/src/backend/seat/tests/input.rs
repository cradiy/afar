use super::*;
use crate::backend::{SeatInputEvent, SeatInputSource};
use crate::wayland::{KeyboardAction, WaylandServer, WindowId};
use smithay::{
    backend::input::{
        Axis, ButtonState, Device, DeviceCapability, InputEvent, KeyState, KeyboardKeyEvent,
        PointerAxisEvent, PointerButtonEvent,
    },
    reexports::{calloop::Dispatcher, input::Device as InputDevice},
};
use std::cell::RefCell;
use wayland_client::{
    Proxy,
    protocol::{wl_keyboard, wl_pointer},
};

mod wire;

struct Live {
    input: Option<Dispatcher<'static, SeatInputSource, Live>>,
    retained: Option<InputDevice>,
    added: usize,
    removed: usize,
    resumed: bool,
    done: bool,
    keys: Vec<(u32, KeyState)>,
    buttons: Vec<(u32, ButtonState)>,
    motion: usize,
    wheel: usize,
    open_failures: Vec<std::path::PathBuf>,
    server: WaylandServer,
    restore_focus: WindowId,
    pending_close: Rc<RefCell<Option<WindowId>>>,
    commands: usize,
    clicks: usize,
}

#[track_caller]
fn until(event_loop: &mut EventLoop<Live>, state: &mut Live, ready: impl Fn(&Live) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready(state) {
        assert!(
            Instant::now() < deadline,
            "input transition timed out: added={}, removed={}, keys={:?}, buttons={:?}, motion={}, wheel={}",
            state.added,
            state.removed,
            state.keys,
            state.buttons,
            state.motion,
            state.wheel
        );
        event_loop
            .dispatch(Duration::from_millis(20), state)
            .unwrap();
    }
}

fn ready(phase: u8) {
    eprintln!("ELARA_INPUT_READY {phase}");
}

fn input(event: SeatInputEvent, state: &mut Live) {
    match event {
        SeatInputEvent::OpenFailed(error) => {
            assert!(
                matches!(&error.error, SeatError::Session(SessionError::FailedToOpenDevice(errno)) if *errno == rustix::io::Errno::ACCESS),
                "unexpected input rejection: {error}"
            );
            let name = std::fs::read_to_string(
                Path::new("/sys/class/input")
                    .join(error.path.file_name().unwrap())
                    .join("device/name"),
            )
            .unwrap();
            assert!(
                name.contains("Mouse"),
                "reported the wrong rejected device: {error}"
            );
            state.open_failures.push(error.path);
        }
        SeatInputEvent::Input(event) => {
            let clicks = &mut state.clicks;
            state.server.handle_libinput_event(
                &event,
                |server, _, _| {
                    *clicks += 1;
                    if !server.pointer_grabbed()
                        && let Some(point) = server.cursor_position()
                        && let Some(hit) = server.window_under(point)
                        && server.pointer_focus() == Some(hit.surface)
                    {
                        server.set_keyboard_focus(Some(&hit.window));
                    }
                    false
                },
                |_, _| {},
            );
            if let Some(target) = state.pending_close.borrow_mut().take() {
                assert!(state.server.close_window(&target));
                state.commands += 1;
            }
            state.server.flush().unwrap();
            match event {
                InputEvent::DeviceAdded { device } => {
                    state.added += 1;
                    if state.retained.is_none()
                        && Device::has_capability(&device, DeviceCapability::Keyboard)
                    {
                        state.retained = Some(device);
                    }
                }
                InputEvent::DeviceRemoved { .. } => state.removed += 1,
                InputEvent::Keyboard { event } => {
                    state.keys.push((event.key_code().raw(), event.state()))
                }
                InputEvent::PointerButton { event } => {
                    state.buttons.push((event.button_code(), event.state()))
                }
                InputEvent::PointerMotion { .. } => state.motion += 1,
                InputEvent::PointerAxis { event }
                    if event.amount_v120(Axis::Vertical).is_some() =>
                {
                    state.wheel += 1
                }
                _ => {}
            }
        }
    }
}

fn pair(keys: &[(u32, KeyState)], code: u32) -> bool {
    keys.contains(&(code, KeyState::Pressed)) && keys.contains(&(code, KeyState::Released))
}

#[test]
#[ignore = "requires isolated input devices on elara-input-test, ELARA_INPUT_TEST_HELPER and a console/QMP test driver; never uses the desktop seat"]
fn libinput_seat_pause_resume_hot_remove_and_close_retire_evdev_leases() {
    peer(
        "input::libinput_seat_pause_resume_hot_remove_and_close_retire_evdev_leases",
        "elara-input-test",
        |mut control| {
            let (seat, seat_source) = SeatSession::new().unwrap();
            let mut server = WaylandServer::new().unwrap();
            let mut wire = wire::Wire::new(&mut server);
            let first = wire.windows[0].surface.id().protocol_id();
            let second = wire.windows[1].surface.id().protocol_id();
            let pending_close = Rc::new(RefCell::new(None));
            let captured = pending_close.clone();
            server.set_keyboard_filter(move |mods, symbol, target, _, _| {
                if mods.alt
                    && symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_F4
                {
                    *captured.borrow_mut() = target.cloned();
                    KeyboardAction::Consume
                } else {
                    KeyboardAction::Forward
                }
            });
            let mut event_loop = EventLoop::<Live>::try_new().unwrap();
            let source = SeatInputSource::new(&seat).unwrap();
            let source = Dispatcher::new(source, |event, _, state: &mut Live| input(event, state));
            event_loop
                .handle()
                .register_dispatcher(source.clone())
                .unwrap();
            let mut state = Live {
                input: Some(source),
                retained: None,
                added: 0,
                removed: 0,
                resumed: false,
                done: false,
                keys: Vec::new(),
                buttons: Vec::new(),
                motion: 0,
                wheel: 0,
                open_failures: Vec::new(),
                server,
                restore_focus: wire.windows[0].id.clone(),
                pending_close,
                commands: 0,
                clicks: 0,
            };
            event_loop
                .handle()
                .insert_source(seat_source, |event, _, state| {
                    if matches!(event, SeatEvent::PauseSession) {
                        state.server.set_input_active(false);
                    }
                    state
                        .input
                        .as_ref()
                        .unwrap()
                        .as_source_mut()
                        .seat_event(event)
                        .unwrap();
                    if matches!(event, SeatEvent::ActivateSession) {
                        state.server.set_input_active(true);
                        assert!(state.server.set_keyboard_focus(Some(&state.restore_focus)));
                        state.resumed = true;
                    }
                    state.server.flush().unwrap();
                })
                .unwrap();
            event_loop
                .handle()
                .insert_source(
                    Generic::new(control.try_clone().unwrap(), Interest::READ, Mode::Level),
                    |_, socket, state| {
                        let mut marker = [0];
                        (&**socket).read_exact(&mut marker)?;
                        assert_eq!(marker, *b"C");
                        state.done = true;
                        Ok(PostAction::Continue)
                    },
                )
                .unwrap();
            until(&mut event_loop, &mut state, |state| {
                state.added == 1 && state.open_failures.len() == 1
            });
            ready(1);
            until(&mut event_loop, &mut state, |state| pair(&state.keys, 38));
            wire.sync(&mut state.server);
            assert_eq!(
                wire.probe.keys,
                [
                    (first, 30, wl_keyboard::KeyState::Pressed),
                    (first, 30, wl_keyboard::KeyState::Released),
                ]
            );
            assert!(
                state.buttons.is_empty(),
                "the rejected mouse must not send input"
            );
            control.write_all(b"B").unwrap();
            until(&mut event_loop, &mut state, |state| state.removed == 1);
            wire.sync(&mut state.server);
            assert_eq!(wire.probe.focus, None);
            eprintln!("ELARA_INPUT_PAUSED");
            let mut barrier = String::new();
            std::io::stdin().read_line(&mut barrier).unwrap();
            assert_eq!(barrier.trim(), "G");
            control.write_all(b"P").unwrap();
            until(&mut event_loop, &mut state, |state| {
                state.resumed && state.added == 3
            });
            assert_eq!(
                state.keys.len(),
                2,
                "paused keys must not replay after resume"
            );
            ready(2);
            until(&mut event_loop, &mut state, |state| {
                pair(&state.keys, 56)
                    && state.keys.contains(&(40, KeyState::Pressed))
                    && state.buttons.len() == 2
                    && state.motion > 0
                    && state.wheel > 0
                    && state.commands == 1
            });
            wire.sync(&mut state.server);
            assert_eq!(wire.probe.closed, [second]);
            assert_eq!(wire.probe.v120, [(wl_pointer::Axis::VerticalScroll, -120)]);
            assert!(
                !wire.probe.keys.iter().any(|(_, key, _)| *key == 62),
                "shortcut F4 leaked to the client"
            );
            assert_eq!(
                wire.probe.buttons,
                [
                    (Some(second), 0x110, wl_pointer::ButtonState::Pressed),
                    (Some(second), 0x110, wl_pointer::ButtonState::Released),
                ],
                "click focus must update before button delivery"
            );
            assert!(
                wire.probe
                    .enters
                    .iter()
                    .any(|(surface, keys)| *surface == second && keys.contains(&32)),
                "held key D must accompany the click focus transition"
            );
            let position = state.server.cursor_position().unwrap();
            assert!(position.x >= 66.0 && position.x < 10.0 + 85.0 / 1.5);
            assert!(position.y >= 60.0 && position.y < 20.0 + 61.0 / 1.5);
            assert_eq!(state.clicks, 1);
            let mut helper = ChildGuard(
                Command::new(std::env::var_os("ELARA_INPUT_TEST_HELPER").unwrap())
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let mut initialized = [0; 2];
            helper
                .0
                .stdout
                .as_mut()
                .unwrap()
                .read_exact(&mut initialized)
                .unwrap();
            assert_eq!(initialized, *b"I\n");
            until(&mut event_loop, &mut state, |state| state.added == 4);
            helper.0.stdin.as_mut().unwrap().write_all(b"KM").unwrap();
            until(&mut event_loop, &mut state, |state| {
                state
                    .keys
                    .iter()
                    .filter(|event| **event == (40, KeyState::Pressed))
                    .count()
                    == 2
                    && state.buttons.len() == 3
            });
            wire.sync(&mut state.server);
            assert_eq!(
                wire.probe
                    .keys
                    .iter()
                    .filter(|(_, key, pressed)| *key == 32
                        && *pressed == wl_keyboard::KeyState::Pressed)
                    .count(),
                1,
                "two keyboards holding D must send one press"
            );
            eprintln!("ELARA_INPUT_OVERLAP");
            until(&mut event_loop, &mut state, |state| {
                state.buttons.len() == 4
            });
            wire.sync(&mut state.server);
            assert_eq!(
                wire.probe.buttons.len(),
                3,
                "duplicate mouse press reached the client"
            );
            assert_eq!(
                state.clicks, 2,
                "duplicate mouse press invoked focus policy"
            );
            helper.0.stdin.as_mut().unwrap().write_all(b"m").unwrap();
            until(&mut event_loop, &mut state, |state| {
                state.buttons.len() == 5
            });
            wire.sync(&mut state.server);
            assert_eq!(
                wire.probe.buttons.len(),
                3,
                "first mouse release ended the second mouse's press"
            );
            assert!(state.server.pointer_grabbed());
            eprintln!("ELARA_INPUT_RELEASE_POINTER");
            until(&mut event_loop, &mut state, |state| {
                state.buttons.len() == 6
            });
            wire.sync(&mut state.server);
            assert_eq!(wire.probe.buttons.len(), 4);
            assert!(!state.server.pointer_grabbed());
            eprintln!("ELARA_INPUT_REMOVE");
            until(&mut event_loop, &mut state, |state| state.removed == 2);
            wire.sync(&mut state.server);
            assert!(
                !wire
                    .probe
                    .keys
                    .iter()
                    .any(|(_, key, pressed)| *key == 32
                        && *pressed == wl_keyboard::KeyState::Released),
                "unplugging one keyboard released the second keyboard's held key"
            );
            helper.0.stdin.as_mut().unwrap().write_all(b"k").unwrap();
            until(&mut event_loop, &mut state, |state| {
                state
                    .keys
                    .iter()
                    .filter(|event| **event == (40, KeyState::Released))
                    .count()
                    == 2
            });
            wire.sync(&mut state.server);
            assert!(
                wire.probe
                    .keys
                    .contains(&(second, 32, wl_keyboard::KeyState::Released)),
                "hot removal must release the focused client's held key"
            );
            assert!(
                !wire.probe.keys.iter().any(|(_, key, _)| *key == 46),
                "paused key C reached the wire"
            );
            assert!(
                pair(&state.keys, 40),
                "hot removal must release the held key"
            );
            assert!(
                !state.keys.iter().any(|(key, _)| *key == 54),
                "paused key C leaked"
            );
            state.server.close_input();
            state.input.as_ref().unwrap().as_source_mut().close();
            state
                .input
                .as_ref()
                .unwrap()
                .as_source_mut()
                .seat_event(SeatEvent::ActivateSession)
                .unwrap();
            until(&mut event_loop, &mut state, |state| state.removed == 4);
            control.write_all(b"C").unwrap();
            until(&mut event_loop, &mut state, |state| state.done);
            wire.sync(&mut state.server);
            assert_eq!(wire.probe.focus, None);
            assert_eq!(state.added, 4, "closed input must not reopen devices");
            assert_eq!(
                state.open_failures.len(),
                1,
                "a resumed mouse must open successfully"
            );
        },
        broker,
    );
}

fn broker(socket: &mut UnixStream, control: &mut UnixStream) {
    let mut devices = std::collections::HashMap::<i32, std::fs::File>::new();
    let mut next_id = 17i32;
    let mut closing = false;
    let mut deny_mouse = true;
    loop {
        let mut fds = [
            PollFd::new(&*socket, PollFlags::IN),
            PollFd::new(&*control, PollFlags::IN),
        ];
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 15,
                tv_nsec: 0,
            }),
        )
        .unwrap();
        let seat_ready = fds[0].revents().contains(PollFlags::IN);
        let control_ready = fds[1].revents().contains(PollFlags::IN);
        assert!(
            seat_ready || control_ready,
            "input peer did not make progress"
        );
        if seat_ready {
            let (opcode, body) = receive_message(socket);
            match opcode {
                3 => {
                    assert!(!closing, "closed source tried to reopen an input device");
                    let size = u16::from_ne_bytes([body[0], body[1]]) as usize;
                    assert_eq!(size, body.len() - 2);
                    assert_eq!(body.last(), Some(&0));
                    let path = Path::new(std::str::from_utf8(&body[2..body.len() - 1]).unwrap());
                    assert_eq!(path.parent(), Some(Path::new("/dev/input")));
                    let name = std::fs::read_to_string(
                        Path::new("/sys/class/input")
                            .join(path.file_name().unwrap())
                            .join("device/name"),
                    )
                    .unwrap();
                    assert!(
                        name.starts_with("QEMU Virtio"),
                        "refusing non-test input device: {name}"
                    );
                    if deny_mouse && name.contains("Mouse") {
                        deny_mouse = false;
                        send(
                            socket,
                            u16::MAX,
                            &rustix::io::Errno::ACCESS.raw_os_error().to_ne_bytes(),
                        );
                        continue;
                    }
                    let device = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(path)
                        .unwrap();
                    device_reply(socket, next_id, device.as_fd());
                    devices.insert(next_id, device);
                    next_id += 1;
                }
                4 => {
                    let id = i32::from_ne_bytes(body.try_into().unwrap());
                    drop(devices.remove(&id).expect("unknown provider lease"));
                    send(socket, SERVER | 4, &[]);
                }
                5 => {
                    assert!(
                        devices.is_empty(),
                        "disable acknowledged with input devices still open"
                    );
                    send(socket, SERVER | 9, &[]);
                }
                7 => send(socket, SERVER | 7, &[]),
                2 => {
                    assert!(closing && devices.is_empty());
                    send(socket, SERVER | 2, &[]);
                    return;
                }
                opcode => panic!("unexpected seat request {opcode}"),
            }
        }
        if control_ready {
            let mut marker = [0];
            control.read_exact(&mut marker).unwrap();
            match marker[0] {
                b'B' => {
                    assert_eq!(devices.len(), 1);
                    for device in devices.values() {
                        assert!(
                            rustix::fs::fcntl_getfl(device)
                                .unwrap()
                                .contains(OFlags::NONBLOCK)
                        );
                    }
                    send(socket, SERVER | 5, &[]);
                }
                b'P' => {
                    assert!(devices.is_empty());
                    send(socket, SERVER | 6, &[]);
                }
                b'C' => closing = true,
                marker => panic!("unknown input marker {marker}"),
            }
        }
        if closing && devices.is_empty() {
            control.write_all(b"C").unwrap();
            close_seat(socket);
            return;
        }
    }
}
