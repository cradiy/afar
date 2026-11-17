use super::*;
use crate::{
    backend::{
        DirectDeviceSource, DrmDeviceOpenError, DrmDeviceSource, DrmOutputEvent, DrmOutputSnapshot,
    },
    composition::OutputGeometry,
    wayland::WaylandServer,
};
use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::{
        calloop::Dispatcher,
        drm::control::{ModeTypeFlags, connector},
    },
};

#[derive(Default)]
struct Live {
    graphics: Option<Dispatcher<'static, DirectDeviceSource, Live>>,
    snapshot: Option<DrmOutputSnapshot>,
    paused: bool,
    resumed: bool,
    stopped: bool,
    markers: Vec<u8>,
}

#[track_caller]
fn until(event_loop: &mut EventLoop<Live>, state: &mut Live, ready: impl Fn(&Live) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(state) {
        assert!(
            Instant::now() < deadline,
            "seat graphics transition did not finish"
        );
        event_loop
            .dispatch(Duration::from_millis(20), state)
            .unwrap();
    }
}

fn marker_servicing_seat(seat: &mut UnixStream, control: &mut UnixStream, expected: u8) {
    loop {
        let mut fds = [
            PollFd::new(&*seat, PollFlags::IN),
            PollFd::new(&*control, PollFlags::IN),
        ];
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 5,
                tv_nsec: 0,
            }),
        )
        .unwrap();
        let seat_ready = fds[0].revents().contains(PollFlags::IN);
        let control_ready = fds[1].revents().contains(PollFlags::IN);
        if seat_ready {
            // libseat sends PING to wake its connection for buffered events.
            // A real seatd services it even while the owner is still resuming.
            let mut header = [0; 4];
            seat.read_exact(&mut header).unwrap();
            assert_eq!(u16::from_ne_bytes([header[0], header[1]]), 7);
            assert_eq!(u16::from_ne_bytes([header[2], header[3]]), 0);
            send(seat, SERVER | 7, &[]);
        }
        if control_ready {
            marker(control, expected);
            return;
        }
        assert!(
            seat_ready,
            "seat owner did not reach marker {}",
            char::from(expected)
        );
    }
}

#[test]
#[ignore = "requires AFAR_KMS_TEST_DEVICE with GBM/EGL and XKB data; uses a private seatd peer and changes only the isolated or authorized KMS device"]
fn attachment_validates_device_identity_and_retires_graphics_before_returning_the_seat_lease() {
    peer(
        "graphics::kms::attachment_validates_device_identity_and_retires_graphics_before_returning_the_seat_lease",
        "seat0",
        |mut control| {
            let path = std::env::var_os("AFAR_KMS_TEST_DEVICE").unwrap();
            let node = DrmNode::from_path(&path).unwrap();
            assert_eq!(node.ty(), NodeType::Primary);
            let (mut seat, source) = SeatSession::new().unwrap();
            let mut devices = DrmDeviceSource::new(&seat.seat()).unwrap();
            let listed = devices
                .device_list()
                .find(|(id, _)| *id == node.dev_id())
                .expect("the test device must be in this seat's real udev enumeration");
            assert_eq!(listed.1, Path::new(&path));
            let mut event_loop = EventLoop::<Live>::try_new().unwrap();
            event_loop
                .handle()
                .insert_source(source, |event, seat, state| {
                    let graphics = state
                        .graphics
                        .as_ref()
                        .expect("seat transition without graphics");
                    let wake = graphics
                        .as_source_mut()
                        .device_mut()
                        .seat_event(event)
                        .unwrap();
                    match event {
                        SeatEvent::PauseSession => {
                            assert!(!seat.is_active());
                            state.paused = true;
                        }
                        SeatEvent::ActivateSession => {
                            assert!(state.paused && seat.is_active());
                            assert!(!wake, "the admitted GPU frame still owns admission");
                            state.resumed = true;
                        }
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
                        state.markers.push(marker[0]);
                        Ok(PostAction::Continue)
                    },
                )
                .unwrap();
            let mut state = Live::default();

            assert!(matches!(devices.probes_mut().open_device(
                &mut seat, node.dev_id() ^ 1, Path::new(&path),
            ), Err(DrmDeviceOpenError::UnexpectedDevice { expected, actual })
                if expected == node.dev_id() ^ 1 && actual == node));
            until(&mut event_loop, &mut state, |state| {
                state.markers.contains(&b'W')
            });

            let (probe, discovery, graphics) = devices
                .probes_mut()
                .open_device(&mut seat, node.dev_id(), Path::new(&path))
                .unwrap();
            assert!(matches!(devices.probes_mut().open_device(
                &mut seat, node.dev_id(), Path::new(&path),
            ), Err(DrmDeviceOpenError::AlreadyOpen(id)) if id == node.dev_id()));
            let graphics = Dispatcher::new(graphics, |event, _, _: &mut Live| {
                panic!("no frame should reach KMS in this retirement test: {event:?}");
            });
            let registration = event_loop
                .handle()
                .register_dispatcher(graphics.clone())
                .unwrap();
            state.graphics = Some(graphics);
            event_loop
                .handle()
                .insert_source(discovery, |event, snapshot, state| match event {
                    DrmOutputEvent::Updated(_) => state.snapshot = Some(snapshot.clone()),
                    DrmOutputEvent::Stopped => state.stopped = true,
                    event => panic!("discovery failed: {event:?}"),
                })
                .unwrap();
            until(&mut event_loop, &mut state, |state| {
                state.snapshot.is_some()
            });
            let snapshot = state.snapshot.as_ref().unwrap();
            let connector = snapshot
                .connectors()
                .iter()
                .find(|connector| {
                    connector.state == connector::State::Connected && !connector.modes.is_empty()
                })
                .unwrap();
            let mode = *connector
                .modes
                .iter()
                .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
                .unwrap_or(&connector.modes[0]);
            let plan = snapshot.plan_crtcs(&[connector.handle], None).unwrap();
            let (width, height) = mode.size();
            let geometry = OutputGeometry {
                size: (i32::from(width), i32::from(height)).into(),
                scale: 1.0.into(),
                transform: Transform::Normal,
            };
            let mut graphics = state.graphics.as_ref().unwrap().as_source_mut();
            let id = graphics
                .device_mut()
                .configure_output(snapshot, &plan, connector.handle, mode, geometry)
                .unwrap();
            let mut server = WaylandServer::new().unwrap();
            assert!(graphics.device_mut().request_update(&id));
            let frame = graphics
                .device_mut()
                .render(
                    &id,
                    server.output_identity().as_ref(),
                    &mut server,
                    Color32F::new(1., 0., 0., 1.),
                    Default::default(),
                )
                .unwrap()
                .unwrap();
            drop(graphics);
            control.write_all(b"B").unwrap();
            until(&mut event_loop, &mut state, |state| state.resumed);
            assert!(devices.probes_mut().retire(&probe));
            event_loop.handle().remove(registration);
            drop(state.graphics.take());
            until(&mut event_loop, &mut state, |state| state.stopped);
            control.write_all(b"R").unwrap();
            until(&mut event_loop, &mut state, |state| {
                state.markers.contains(&b'G')
            });
            drop(frame);
            until(&mut event_loop, &mut state, |state| {
                state.markers.contains(&b'C')
            });
        },
        |socket, control| {
            let path = std::env::var_os("AFAR_KMS_TEST_DEVICE")
                .expect("AFAR_KMS_TEST_DEVICE must name an isolated or authorized KMS device");
            let path = Path::new(&path);
            assert_eq!(DrmNode::from_path(path).unwrap().ty(), NodeType::Primary);
            let open = || {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .unwrap()
            };
            // Reject an FD for a different device before any renderer is built.
            device_request(socket, path.to_str().unwrap());
            let rejected = open();
            device_reply(socket, 17, rejected.as_fd());
            close_device_request(socket, 17);
            drop(rejected);
            send(socket, SERVER | 4, &[]);
            control.write_all(b"W").unwrap();

            device_request(socket, path.to_str().unwrap());
            let provider = open();
            device_reply(socket, 17, provider.as_fd());
            marker_servicing_seat(socket, control, b'B');
            send(socket, SERVER | 5, &[]);
            assert_eq!(receive(socket), (5, Vec::new()));
            let contender = DrmDeviceFd::new_master(DeviceFd::from(OwnedFd::from(open())))
                .expect("KMS must relinquish master before seat disable acknowledgement");
            drop(contender);
            send(socket, SERVER | 9, &[]);
            send(socket, SERVER | 6, &[]);
            marker_servicing_seat(socket, control, b'R');
            let contender = DrmDeviceFd::new_master(DeviceFd::from(OwnedFd::from(open())))
                .expect("retiring the graphics owner must release DRM master");
            drop(contender);
            let mut pending = [PollFd::new(&*socket, PollFlags::IN)];
            assert_eq!(
                poll(&mut pending, Some(&Timespec::default())).unwrap(),
                0,
                "an outstanding GPU frame must retain the original seat lease"
            );
            control.write_all(b"G").unwrap();
            close_device_request(socket, 17);
            drop(provider);
            send(socket, SERVER | 4, &[]);
            control.write_all(b"C").unwrap();
            close_seat(socket);
        },
    );
}
