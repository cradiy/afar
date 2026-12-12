use std::{
    io::{IoSlice, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
};
use smithay::reexports::calloop::{EventLoop, Interest, Mode, generic::Generic};

use super::*;

mod graphics;
mod input;

const CHILD: &str = "AFAR_SEAT_TEST_CONTROL";
const SERVER: u16 = 1 << 15;
const DEVICE: &str = "/dev/dri/afar-test";

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn message(opcode: u16, body: &[u8]) -> Vec<u8> {
    let mut packet = Vec::from(opcode.to_ne_bytes());
    packet.extend_from_slice(&(body.len() as u16).to_ne_bytes());
    packet.extend_from_slice(body);
    packet
}

fn send(socket: &mut UnixStream, opcode: u16, body: &[u8]) {
    socket.write_all(&message(opcode, body)).unwrap();
}

fn receive_message(socket: &mut UnixStream) -> (u16, Vec<u8>) {
    let mut header = [0; 4];
    socket.read_exact(&mut header).unwrap();
    let opcode = u16::from_ne_bytes([header[0], header[1]]);
    let size = u16::from_ne_bytes([header[2], header[3]]);
    let mut body = vec![0; size as usize];
    socket.read_exact(&mut body).unwrap();
    (opcode, body)
}

fn receive(socket: &mut UnixStream) -> (u16, Vec<u8>) {
    loop {
        let (opcode, body) = receive_message(socket);
        if opcode == 7 {
            assert!(body.is_empty());
            send(socket, SERVER | 7, &[]);
        } else {
            return (opcode, body);
        }
    }
}

fn marker(socket: &mut UnixStream, expected: u8) {
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    assert_eq!(byte[0], expected);
}

fn peer(
    test: &str,
    seat: &str,
    client: impl FnOnce(UnixStream),
    server: impl FnOnce(&mut UnixStream, &mut UnixStream),
) {
    if let Some(path) = std::env::var_os(CHILD) {
        let control = UnixStream::connect(path).unwrap();
        control
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client(control);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("seat.sock");
    let control = directory.path().join("control.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let observer = UnixListener::bind(&control).unwrap();
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("backend::seat::tests::{test}"),
                "--nocapture",
                "--include-ignored",
            ])
            .env("LIBSEAT_BACKEND", "seatd")
            .env("SEATD_SOCK", socket)
            .env(CHILD, control)
            .spawn()
            .unwrap(),
    );
    for socket in [&observer, &listener] {
        let mut fds = [PollFd::new(socket, PollFlags::IN)];
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 5,
                tv_nsec: 0,
            }),
        )
        .unwrap();
        assert!(
            fds[0].revents().contains(PollFlags::IN),
            "seat test child did not connect"
        );
    }
    let (mut control, _) = observer.accept().unwrap();
    let (mut socket, _) = listener.accept().unwrap();
    for stream in [&socket, &control] {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
    }
    assert_eq!(receive(&mut socket), (1, Vec::new()));
    let name = format!("{seat}\0");
    let mut opened = Vec::from((name.len() as u16).to_ne_bytes());
    opened.extend_from_slice(name.as_bytes());
    let mut initial = message(SERVER | 1, &opened);
    initial.extend_from_slice(&message(SERVER | 6, &[]));
    socket.write_all(&initial).unwrap();
    server(&mut socket, &mut control);
    assert!(child.0.wait().unwrap().success());
}

fn device_request(socket: &mut UnixStream, path: &str) {
    let (opcode, body) = receive(socket);
    assert_eq!(opcode, 3);
    assert_eq!(
        u16::from_ne_bytes([body[0], body[1]]) as usize,
        path.len() + 1
    );
    assert_eq!(&body[2..], format!("{path}\0").as_bytes());
}

fn device_reply(socket: &mut UnixStream, id: i32, device: std::os::fd::BorrowedFd<'_>) {
    let body = message(SERVER | 3, &id.to_ne_bytes());
    let fds = [device];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(
        sendmsg(
            &*socket,
            &[IoSlice::new(&body)],
            &mut ancillary,
            SendFlags::empty()
        )
        .unwrap(),
        body.len()
    );
}

fn open_device_with_id(socket: &mut UnixStream, id: i32) -> UnixStream {
    device_request(socket, DEVICE);
    // A socket descriptor exercises ownership without opening a physical device.
    let (device, peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    device_reply(socket, id, device.as_fd());
    peer
}

fn open_device(socket: &mut UnixStream) -> UnixStream {
    open_device_with_id(socket, 17)
}

fn close_device_request(socket: &mut UnixStream, id: i32) {
    assert_eq!(receive(socket), (4, id.to_ne_bytes().to_vec()));
}

fn close_seat(socket: &mut UnixStream) {
    assert_eq!(receive(socket), (2, Vec::new()));
    send(socket, SERVER | 2, &[]);
}

struct CountedSeat(SeatSource, Rc<Cell<usize>>);

impl EventSource for CountedSeat {
    type Event = SeatEvent;
    type Metadata = SeatSession;
    type Ret = ();
    type Error = SeatError;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: F,
    ) -> Result<PostAction, SeatError>
    where
        F: FnMut(SeatEvent, &mut SeatSession),
    {
        self.1.set(self.1.get() + 1);
        self.0.process_events(readiness, token, callback)
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.0.register(poll, factory)
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.0.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.0.unregister(poll)
    }
}

fn run_until_marker(
    source: SeatSource,
    mut control: UnixStream,
    mut callback: impl FnMut(SeatEvent, &mut SeatSession),
) -> calloop::Result<()> {
    let mut event_loop = EventLoop::<bool>::try_new().unwrap();
    let dispatches = Rc::new(Cell::new(0));
    event_loop
        .handle()
        .insert_source(CountedSeat(source, dispatches.clone()), |event, seat, _| {
            callback(event, seat)
        })
        .unwrap();
    let observer = control.try_clone().unwrap();
    event_loop
        .handle()
        .insert_source(
            Generic::new(observer, Interest::READ, Mode::Level),
            |_, socket, done| {
                let mut byte = [0];
                (&**socket).read_exact(&mut byte)?;
                assert_eq!(byte, *b"C");
                *done = true;
                Ok(PostAction::Remove)
            },
        )
        .unwrap();
    control.write_all(b"B").unwrap();
    let mut done = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done {
        event_loop.dispatch(Duration::from_millis(100), &mut done)?;
        assert!(
            Instant::now() < deadline,
            "seat owner did not finish device retirement"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let count = dispatches.get();
        event_loop.dispatch(Duration::ZERO, &mut done)?;
        if dispatches.get() == count {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "idle seat source keeps waking itself"
        );
    }
    let count = dispatches.get();
    event_loop.dispatch(Duration::from_millis(20), &mut done)?;
    assert_eq!(
        dispatches.get(),
        count,
        "an idle seat must not dispatch without new events"
    );
    Ok(())
}

#[test]
fn last_graphics_reference_returns_the_original_lease_on_the_owner_loop() {
    peer(
        "last_graphics_reference_returns_the_original_lease_on_the_owner_loop",
        "afar-test",
        |mut control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let device = seat.open_device(Path::new(DEVICE)).unwrap();
            let last = device.clone();
            drop(device);
            control.write_all(b"L").unwrap();
            marker(&mut control, b'R');
            let mut worker = control.try_clone().unwrap();
            thread::spawn(move || {
                let extracted: Result<OwnedFd, _> = last.try_into();
                drop(extracted.unwrap_err());
                worker.write_all(b"D").unwrap();
            })
            .join()
            .unwrap();
            run_until_marker(source, control, |event, _| {
                panic!("unexpected seat event: {event:?}")
            })
            .unwrap();
        },
        |socket, control| {
            let mut device = open_device(socket);
            marker(control, b'L');
            let mut fds = [PollFd::new(&*socket, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&Timespec::default())).unwrap(), 0);
            control.write_all(b"R").unwrap();
            // The rendering worker must finish before libseat's close reply exists.
            marker(control, b'D');
            marker(control, b'B');
            close_device_request(socket, 17);
            send(socket, SERVER | 4, &[]);
            assert_eq!(device.read(&mut [0]).unwrap(), 0);
            control.write_all(b"C").unwrap();
            close_seat(socket);
        },
    );
}

#[test]
fn paused_graphics_release_their_lease_before_disable_acknowledgement() {
    peer(
        "paused_graphics_release_their_lease_before_disable_acknowledgement",
        "afar-test",
        |control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let mut device = Some(seat.open_device(Path::new(DEVICE)).unwrap());
            run_until_marker(source, control, |event, seat| {
                assert!(matches!(event, SeatEvent::PauseSession));
                assert!(!seat.is_active());
                drop(device.take().unwrap());
                assert!(matches!(
                    seat.open_device(Path::new(DEVICE)),
                    Err(SeatError::Inactive)
                ));
            })
            .unwrap();
        },
        |socket, control| {
            let mut device = open_device(socket);
            marker(control, b'B');
            send(socket, SERVER | 5, &[]);
            close_device_request(socket, 17);
            send(socket, SERVER | 4, &[]);
            assert_eq!(device.read(&mut [0]).unwrap(), 0);
            assert_eq!(receive(socket), (5, Vec::new()));
            send(socket, SERVER | 9, &[]);
            control.write_all(b"C").unwrap();
            close_seat(socket);
        },
    );
}

#[test]
fn late_device_drop_closes_fds_after_the_seat_source_is_gone() {
    peer(
        "late_device_drop_closes_fds_after_the_seat_source_is_gone",
        "afar-test",
        |mut control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let device = seat.open_device(Path::new(DEVICE)).unwrap();
            drop(source);
            assert!(!seat.is_active());
            assert!(matches!(
                seat.open_device(Path::new(DEVICE)),
                Err(SeatError::Closed)
            ));
            control.write_all(b"X").unwrap();
            marker(&mut control, b'R');
            thread::spawn(move || drop(device)).join().unwrap();
            control.write_all(b"D").unwrap();
        },
        |socket, control| {
            let mut device = open_device(socket);
            close_seat(socket);
            marker(control, b'X');
            control.write_all(b"R").unwrap();
            marker(control, b'D');
            assert_eq!(device.read(&mut [0]).unwrap(), 0);
            assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        },
    );
}

#[test]
fn release_failure_closes_access_and_pauses_once() {
    peer(
        "release_failure_closes_access_and_pauses_once",
        "afar-test",
        |control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            drop(seat.open_device(Path::new(DEVICE)).unwrap());
            let mut pauses = 0;
            let error = run_until_marker(source, control, |event, seat| {
                assert!(matches!(event, SeatEvent::PauseSession));
                assert!(!seat.is_active());
                assert!(matches!(
                    seat.open_device(Path::new(DEVICE)),
                    Err(SeatError::Closed)
                ));
                pauses += 1;
            })
            .unwrap_err();
            assert_eq!(pauses, 1);
            let calloop::Error::OtherError(error) = error else {
                panic!("unexpected event loop error: {error}")
            };
            assert!(
                matches!(*error.downcast::<SeatError>().unwrap(), SeatError::Session(SessionError::FailedToCloseDevice(errno)) if errno == rustix::io::Errno::ACCESS)
            );
        },
        |socket, control| {
            let mut device = open_device(socket);
            marker(control, b'B');
            close_device_request(socket, 17);
            send(
                socket,
                u16::MAX,
                &rustix::io::Errno::ACCESS.raw_os_error().to_ne_bytes(),
            );
            assert_eq!(device.read(&mut [0]).unwrap(), 0);
            close_seat(socket);
        },
    );
}

#[test]
fn service_loss_retires_graphics_without_masking_the_original_error() {
    peer(
        "service_loss_retires_graphics_without_masking_the_original_error",
        "afar-test",
        |control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let mut device = Some(seat.open_device(Path::new(DEVICE)).unwrap());
            let mut pauses = 0;
            let error = run_until_marker(source, control, |event, seat| {
                assert!(matches!(event, SeatEvent::PauseSession));
                assert!(!seat.is_active());
                drop(device.take().unwrap());
                pauses += 1;
            })
            .unwrap_err();
            assert_eq!(pauses, 1);
            assert!(matches!(
                seat.open_device(Path::new(DEVICE)),
                Err(SeatError::Closed)
            ));
            let calloop::Error::OtherError(error) = error else {
                panic!("unexpected event loop error: {error}")
            };
            assert!(
                matches!(*error.downcast::<SeatError>().unwrap(), SeatError::Session(SessionError::FailedToDispatch(errno)) if errno == rustix::io::Errno::PIPE)
            );
        },
        |socket, control| {
            let mut device = open_device(socket);
            marker(control, b'B');
            socket.shutdown(std::net::Shutdown::Both).unwrap();
            assert_eq!(device.read(&mut [0]).unwrap(), 0);
        },
    );
}

#[test]
fn hot_unplugged_device_close_retires_lease_without_closing_seat() {
    peer(
        "hot_unplugged_device_close_retires_lease_without_closing_seat",
        "afar-test",
        |_control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let first = seat.open_device(Path::new(DEVICE)).unwrap();
            let second = seat.open_device(Path::new(DEVICE)).unwrap();
            drop(first);
            drop(second);
            assert!(seat.needs_device_retirement());

            let mut event_loop = EventLoop::<usize>::try_new().unwrap();
            event_loop
                .handle()
                .insert_source(source, |_event, _seat, events| *events += 1)
                .unwrap();
            let mut events = 0usize;
            let deadline = Instant::now() + Duration::from_secs(5);
            while seat.needs_device_retirement() {
                event_loop
                    .dispatch(Duration::from_millis(50), &mut events)
                    .unwrap();
                assert!(Instant::now() < deadline, "timed out retiring removed devices");
            }
            assert_eq!(events, 0);
            assert!(seat.is_active());

            // Subsequent hot-plug open and normal close must still work on the active seat.
            let third = seat.open_device(Path::new(DEVICE)).unwrap();
            drop(third);
            while seat.needs_device_retirement() {
                event_loop
                    .dispatch(Duration::from_millis(50), &mut events)
                    .unwrap();
                assert!(Instant::now() < deadline, "timed out retiring replugged device");
            }
            assert_eq!(events, 0);
            assert!(seat.is_active());
        },
        |socket, _control| {
            let mut first = open_device_with_id(socket, 17);
            let mut second = open_device_with_id(socket, 18);
            close_device_request(socket, 17);
            send(
                socket,
                u16::MAX,
                &rustix::io::Errno::INVAL.raw_os_error().to_ne_bytes(),
            );
            assert_eq!(first.read(&mut [0]).unwrap(), 0);
            close_device_request(socket, 18);
            send(
                socket,
                u16::MAX,
                &rustix::io::Errno::NODEV.raw_os_error().to_ne_bytes(),
            );
            assert_eq!(second.read(&mut [0]).unwrap(), 0);

            let mut third = open_device_with_id(socket, 19);
            close_device_request(socket, 19);
            send(socket, SERVER | 4, &[]);
            assert_eq!(third.read(&mut [0]).unwrap(), 0);
            close_seat(socket);
        },
    );
}
