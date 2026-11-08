use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    time::{Duration, Instant},
};

use smithay::{
    backend::drm::{DrmNode, NodeType},
    reexports::calloop::EventLoop,
    utils::DeviceFd,
};

use super::*;
use crate::backend::{DrmOutputEvent, DrmOutputSnapshot, DrmOutputSource};

fn marker(socket: &mut UnixStream, expected: u8) {
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    assert_eq!(byte[0], expected);
}

fn blocked_probe() -> (DrmProbe, DrmOutputSource, UnixStream) {
    let (parent, mut child) = UnixStream::pair().unwrap();
    for socket in [&parent, &child] {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
    }
    let node = DrmNode::from_dev_id(rustix::fs::makedev(226, 0)).unwrap();
    let (probe, source) = DrmOutputSource::spawn(node, move |kind| {
        child
            .write_all(&[match kind {
                DrmProbeKind::Cached => b'C',
                DrmProbeKind::Refresh => b'R',
            }])
            .unwrap();
        marker(&mut child, b'G');
        Ok(Vec::new())
    })
    .unwrap();
    (probe, source, parent)
}

fn dispatch_until<T>(event_loop: &mut EventLoop<T>, state: &mut T, ready: impl Fn(&T) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(state) {
        assert!(Instant::now() < deadline, "device event did not complete");
        event_loop
            .dispatch(Duration::from_millis(20), state)
            .unwrap();
    }
}

#[test]
fn device_change_refreshes_and_removal_cancels_queued_and_inflight_results() {
    let (probe, source, mut control) = blocked_probe();
    marker(&mut control, b'C');
    let mut devices = DrmDeviceProbes::default();
    devices.track(probe.clone());
    let device_id = probe.node().dev_id();
    devices.route(&DrmDeviceEvent::Changed {
        device_id,
        path: "/dev/dri/card0".into(),
    });
    control.write_all(b"G").unwrap();
    marker(&mut control, b'R');
    devices.route(&DrmDeviceEvent::Removed { device_id });
    assert!(!devices.is_current(&probe));
    assert!(!probe.request(DrmProbeKind::Cached));
    control.write_all(b"G").unwrap();
    let mut event_loop = EventLoop::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(source, |event, _, events: &mut Vec<_>| events.push(event))
        .unwrap();
    let mut events = Vec::new();
    dispatch_until(&mut event_loop, &mut events, |events| !events.is_empty());
    assert_eq!(events.len(), 1);
    assert!(
        matches!(events[0], DrmOutputEvent::Stopped),
        "an already queued snapshot must not be published after device removal"
    );
    assert_eq!(control.read(&mut [0]).unwrap(), 0);
}

#[test]
fn stale_worker_cleanup_cannot_retire_a_replacement_with_the_same_device_number() {
    let (old, _old_source, mut old_control) = blocked_probe();
    let (current, _current_source, mut current_control) = blocked_probe();
    marker(&mut old_control, b'C');
    marker(&mut current_control, b'C');
    let mut devices = DrmDeviceProbes::default();
    devices.track(old.clone());
    devices.track(old.clone());
    assert!(
        old.request(DrmProbeKind::Cached),
        "tracking the same instance twice must not stop it"
    );
    devices.track(current.clone());
    assert!(!old.request(DrmProbeKind::Cached));
    old_control.write_all(b"G").unwrap();
    assert_eq!(old_control.read(&mut [0]).unwrap(), 0);
    assert!(!devices.retire(&old));
    assert!(devices.is_current(&current));
    assert!(current.request(DrmProbeKind::Cached));
    drop(devices);
    assert!(!current.request(DrmProbeKind::Cached));
    current_control.write_all(b"G").unwrap();
    assert_eq!(current_control.read(&mut [0]).unwrap(), 0);
}

#[derive(Default)]
struct KernelEvents {
    outputs: Vec<(DrmOutputEvent, DrmOutputSnapshot)>,
    devices: Vec<DrmDeviceEvent>,
}

#[test]
#[ignore = "requires ELARA_UDEV_TEST_SEAT; reads cached GPU metadata without acquiring a seat"]
fn monitored_primary_devices_feed_async_output_discovery() {
    let seat = std::env::var("ELARA_UDEV_TEST_SEAT").expect("ELARA_UDEV_TEST_SEAT is required");
    let mut devices = DrmDeviceSource::new(&seat).unwrap();
    let initial: Vec<_> = devices
        .device_list()
        .map(|(id, path)| (id, path.to_path_buf()))
        .collect();
    assert!(!initial.is_empty(), "recorded seat must expose GPUs");
    let mut event_loop = EventLoop::try_new().unwrap();
    let mut probes = Vec::new();
    for (device_id, path) in &initial {
        let file = File::open(path).unwrap();
        let node = DrmNode::from_file(&file).unwrap();
        assert_eq!(node.ty(), NodeType::Primary);
        assert_eq!(node.dev_id(), *device_id);
        let (probe, source) = DrmOutputSource::new(DeviceFd::from(OwnedFd::from(file))).unwrap();
        devices.probes_mut().track(probe.clone());
        probes.push(probe);
        event_loop
            .handle()
            .insert_source(source, |event, snapshot, state: &mut KernelEvents| {
                state.outputs.push((event, snapshot.clone()));
            })
            .unwrap();
    }
    event_loop
        .handle()
        .insert_source(devices, |event, _, state| state.devices.push(event))
        .unwrap();
    let mut events = KernelEvents::default();
    dispatch_until(&mut event_loop, &mut events, |events| {
        events.outputs.len() == initial.len()
    });
    for (event, snapshot) in &events.outputs {
        assert!(matches!(event, DrmOutputEvent::Updated(_)), "{event:?}");
        assert!(
            initial
                .iter()
                .any(|(id, _)| *id == snapshot.node().dev_id())
        );
        println!(
            "{:?}: {} connectors",
            snapshot.node(),
            snapshot.connectors().len()
        );
    }
    for probe in &probes {
        probe.stop();
    }
    dispatch_until(&mut event_loop, &mut events, |events| {
        events.outputs.len() == initial.len() * 2
    });
    assert!(
        events.outputs[initial.len()..]
            .iter()
            .all(|(event, _)| matches!(event, DrmOutputEvent::Stopped))
    );
}
