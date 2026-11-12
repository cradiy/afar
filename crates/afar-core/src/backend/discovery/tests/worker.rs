use std::io::{Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::reexports::calloop::ping::make_ping;

use super::*;

fn control() -> (UnixStream, UnixStream) {
    let (first, second) = UnixStream::pair().unwrap();
    for socket in [&first, &second] {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
    }
    (first, second)
}

fn marker(socket: &mut UnixStream, expected: u8) {
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    assert_eq!(byte[0], expected);
}

fn node() -> DrmNode {
    DrmNode::from_dev_id(rustix::fs::makedev(226, 0)).unwrap()
}

#[test]
fn requests_coalesce_without_losing_refresh_and_errors_keep_the_last_snapshot() {
    let (mut parent, mut child) = control();
    let (device, _device_peer) = UnixStream::pair().unwrap();
    let device = QueryDevice(DeviceFd::from(std::os::fd::OwnedFd::from(device)));
    let mut count = 0;
    let (probe, source) = DrmOutputSource::spawn(node(), move |kind| {
        child
            .write_all(&[match kind {
                DrmProbeKind::Cached => b'C',
                DrmProbeKind::Refresh => b'R',
            }])
            .unwrap();
        marker(&mut child, b'G');
        count += 1;
        match count {
            1 => Ok(vec![connector(1)]),
            // A failing ioctl must not turn the already published connector
            // into a removal. Another scan requires an explicit request.
            2 => scan(&device, kind),
            3 => Ok(vec![connector(2)]),
            _ => panic!("unrequested probe"),
        }
    })
    .unwrap();
    let (mut event_loop, mut state) = observe(source);
    marker(&mut parent, b'C');
    for _ in 0..1000 {
        assert!(probe.request(DrmProbeKind::Cached));
    }
    assert!(probe.request(DrmProbeKind::Refresh));
    assert!(probe.request(DrmProbeKind::Cached));
    parent.write_all(b"G").unwrap();
    marker(&mut parent, b'R');
    until(&mut event_loop, &mut state, |state| state.events.len() == 1);
    parent.write_all(b"G").unwrap();
    until(&mut event_loop, &mut state, |state| state.events.len() == 2);
    assert!(matches!(
        state.events[1].0,
        DrmOutputEvent::Failed(DrmOutputError::Resources(_))
    ));
    assert_eq!(state.events[1].1.connectors(), &[connector(1)]);

    assert!(probe.request(DrmProbeKind::Cached));
    marker(&mut parent, b'C');
    parent.write_all(b"G").unwrap();
    until(&mut event_loop, &mut state, |state| state.events.len() == 3);
    assert!(
        matches!(&state.events[2].0, DrmOutputEvent::Updated(changes) if changes == &vec![
            DrmConnectorChange::Removed(connector(1).handle),
            DrmConnectorChange::Added(connector(2)),
        ])
    );
    probe.stop();
    until(&mut event_loop, &mut state, |state| state.events.len() == 4);
    assert!(matches!(state.events[3].0, DrmOutputEvent::Stopped));
}

#[test]
fn blocked_probe_allows_input_and_stop_retires_its_fd_before_notification() {
    let (mut parent, mut child) = control();
    let (device, mut observer) = UnixStream::pair().unwrap();
    // A concurrent fork can inherit this socket until exec and delay EOF.
    // Observe the worker's own lease retirement directly in its callback.
    struct Lease {
        device: Option<UnixStream>,
        retired: Arc<AtomicBool>,
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            drop(self.device.take());
            self.retired.store(true, Ordering::Release);
        }
    }
    let retired = Arc::new(AtomicBool::new(false));
    let device = DeviceFd::with_owner(
        std::os::fd::OwnedFd::from(device.try_clone().unwrap()),
        Lease {
            device: Some(device),
            retired: retired.clone(),
        },
    );
    observer.set_nonblocking(true).unwrap();
    let (probe, source) = DrmOutputSource::spawn(node(), move |_| {
        let _device = device.as_fd();
        child.write_all(b"B").unwrap();
        marker(&mut child, b'G');
        Ok(vec![connector(1)])
    })
    .unwrap();
    let mut event_loop = EventLoop::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(source, move |event, snapshot, state: &mut Observed| {
            if matches!(event, DrmOutputEvent::Stopped) {
                assert!(
                    retired.load(Ordering::Acquire),
                    "worker notified before retiring its lease"
                );
            }
            state.events.push((event, snapshot.clone()));
        })
        .unwrap();
    let mut state = Observed::default();
    marker(&mut parent, b'B');
    let (input, input_source) = make_ping().unwrap();
    event_loop
        .handle()
        .insert_source(input_source, |(), _, state| state.input += 1)
        .unwrap();
    input.ping();
    until(&mut event_loop, &mut state, |state| state.input == 1);
    assert!(
        state.events.is_empty(),
        "a blocked probe must not publish an incomplete snapshot"
    );
    assert!(probe.request(DrmProbeKind::Refresh));
    probe.stop();
    assert!(!probe.request(DrmProbeKind::Cached));
    assert_eq!(
        observer.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    parent.write_all(b"G").unwrap();
    until(&mut event_loop, &mut state, |state| {
        !state.events.is_empty()
    });
    assert_eq!(state.events.len(), 1);
    assert!(matches!(state.events[0].0, DrmOutputEvent::Stopped));
}

#[test]
fn dropping_the_source_cancels_a_pending_probe_without_waiting_for_inflight_io() {
    let (mut parent, mut child) = control();
    let (device, mut observer) = UnixStream::pair().unwrap();
    let device = DeviceFd::with_owner(
        std::os::fd::OwnedFd::from(device.try_clone().unwrap()),
        device,
    );
    observer.set_nonblocking(true).unwrap();
    let (probe, source) = DrmOutputSource::spawn(node(), move |_| {
        let _device = device.as_fd();
        child.write_all(b"B").unwrap();
        marker(&mut child, b'G');
        Ok(vec![connector(1)])
    })
    .unwrap();
    marker(&mut parent, b'B');
    probe.request(DrmProbeKind::Refresh);
    drop(source);
    assert!(!probe.request(DrmProbeKind::Cached));
    assert_eq!(
        observer.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    parent.write_all(b"G").unwrap();
    let mut ready = [PollFd::new(&observer, PollFlags::IN)];
    poll(
        &mut ready,
        Some(&Timespec {
            tv_sec: 5,
            tv_nsec: 0,
        }),
    )
    .unwrap();
    assert!(
        ready[0]
            .revents()
            .intersects(PollFlags::IN | PollFlags::HUP)
    );
    assert_eq!(observer.read(&mut [0]).unwrap(), 0);
}

#[test]
fn dropping_the_source_with_undispatched_results_releases_the_worker() {
    let (mut parent, mut child) = control();
    let mut count = b'0';
    let (probe, source) = DrmOutputSource::spawn(node(), move |_| {
        count += 1;
        child.write_all(&[count]).unwrap();
        marker(&mut child, b'G');
        Ok(vec![connector(1)])
    })
    .unwrap();
    marker(&mut parent, b'1');
    parent.write_all(b"G").unwrap();
    probe.request(DrmProbeKind::Cached);
    // Starting scan two proves the first result was queued. The source has
    // never been dispatched, so the worker cannot enqueue its second result.
    marker(&mut parent, b'2');
    probe.request(DrmProbeKind::Refresh);
    parent.write_all(b"G").unwrap();
    drop(source);
    assert!(!probe.request(DrmProbeKind::Cached));
    assert_eq!(
        parent.read(&mut [0]).unwrap(),
        0,
        "backpressure must end and pending work must be cancelled when its owner disappears"
    );
}
