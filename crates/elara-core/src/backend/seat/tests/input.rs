use super::*;
use crate::backend::{SeatInputEvent, SeatInputSource};
use smithay::{
    backend::input::{
        Axis, ButtonState, Device, DeviceCapability, InputEvent, KeyState, KeyboardKeyEvent,
        PointerAxisEvent, PointerButtonEvent,
    },
    reexports::{calloop::Dispatcher, input::Device as InputDevice},
};

#[derive(Default)]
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
        SeatInputEvent::Input(event) => match event {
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
            InputEvent::PointerAxis { event } if event.amount_v120(Axis::Vertical).is_some() => {
                state.wheel += 1
            }
            _ => {}
        },
    }
}

fn pair(keys: &[(u32, KeyState)], code: u32) -> bool {
    keys.contains(&(code, KeyState::Pressed)) && keys.contains(&(code, KeyState::Released))
}

#[test]
#[ignore = "requires isolated virtio input devices assigned to elara-input-test and a console/QMP test driver; never uses the desktop seat"]
fn libinput_seat_pause_resume_hot_remove_and_close_retire_evdev_leases() {
    peer(
        "input::libinput_seat_pause_resume_hot_remove_and_close_retire_evdev_leases",
        "elara-input-test",
        |mut control| {
            let (seat, seat_source) = SeatSession::new().unwrap();
            let mut event_loop = EventLoop::<Live>::try_new().unwrap();
            let source = SeatInputSource::new(&seat).unwrap();
            let source = Dispatcher::new(source, |event, _, state: &mut Live| input(event, state));
            event_loop
                .handle()
                .register_dispatcher(source.clone())
                .unwrap();
            let mut state = Live {
                input: Some(source),
                ..Live::default()
            };
            event_loop
                .handle()
                .insert_source(seat_source, |event, _, state| {
                    state
                        .input
                        .as_ref()
                        .unwrap()
                        .as_source_mut()
                        .seat_event(event)
                        .unwrap();
                    if matches!(event, SeatEvent::ActivateSession) {
                        state.resumed = true;
                    }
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
            assert!(
                state.buttons.is_empty(),
                "the rejected mouse must not send input"
            );
            control.write_all(b"B").unwrap();
            until(&mut event_loop, &mut state, |state| state.removed == 1);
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
            });
            eprintln!("ELARA_INPUT_REMOVE");
            assert_eq!(
                state.buttons,
                [
                    (0x110, ButtonState::Pressed),
                    (0x110, ButtonState::Released)
                ]
            );
            until(&mut event_loop, &mut state, |state| state.removed == 2);
            assert!(
                pair(&state.keys, 40),
                "hot removal must release the held key"
            );
            assert!(
                !state.keys.iter().any(|(key, _)| *key == 54),
                "paused key C leaked"
            );
            state.input.as_ref().unwrap().as_source_mut().close();
            state
                .input
                .as_ref()
                .unwrap()
                .as_source_mut()
                .seat_event(SeatEvent::ActivateSession)
                .unwrap();
            until(&mut event_loop, &mut state, |state| state.removed == 3);
            control.write_all(b"C").unwrap();
            until(&mut event_loop, &mut state, |state| state.done);
            assert_eq!(state.added, 3, "closed input must not reopen devices");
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
