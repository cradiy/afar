use std::{
    fs::OpenOptions,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    time::{Duration, Instant},
};

use elara_core::backend::{
    DrmOutputEvent, DrmOutputSnapshot, DrmOutputSource, DrmProbeKind, KmsError, KmsSource,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        drm::{DrmNode, NodeType},
    },
    reexports::{
        calloop::{Dispatcher, EventLoop},
        drm::{
            self,
            control::{self, Device as _, ModeTypeFlags, connector},
        },
    },
    utils::DeviceFd,
};

struct Control(DeviceFd);
impl AsFd for Control {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Control {}
impl control::Device for Control {}

#[derive(Default)]
struct Observed {
    snapshots: Vec<DrmOutputSnapshot>,
    stopped: bool,
}

#[test]
#[ignore = "requires ELARA_KMS_TEST_DEVICE; acquires master and resets only that isolated or explicitly authorized device"]
fn atomic_output_tests_pause_resume_retirement_and_device_instance_isolation() {
    let path = std::env::var_os("ELARA_KMS_TEST_DEVICE")
        .expect("ELARA_KMS_TEST_DEVICE must name an isolated or explicitly authorized KMS node");
    assert_eq!(DrmNode::from_path(&path).unwrap().ty(), NodeType::Primary);
    let open = || {
        DeviceFd::from(OwnedFd::from(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap(),
        ))
    };
    let control = Control(open());
    let (probe, discovery) = DrmOutputSource::new(control.0.clone()).unwrap();
    let kms = KmsSource::new(control.0.clone(), probe.clone()).unwrap();
    let mut event_loop = EventLoop::<Observed>::try_new().unwrap();
    let kms = Dispatcher::new(kms, |event, _, _| {
        panic!("TEST_ONLY generated an unexpected KMS event: {event:?}")
    });
    let registration = event_loop
        .handle()
        .register_dispatcher(kms.clone())
        .unwrap();
    event_loop
        .handle()
        .insert_source(discovery, |event, snapshot, state| match event {
            DrmOutputEvent::Updated(_) => state.snapshots.push(snapshot.clone()),
            DrmOutputEvent::Stopped => state.stopped = true,
            event => panic!("output discovery failed: {event:?}"),
        })
        .unwrap();
    probe.request(DrmProbeKind::Refresh);
    let mut observed = Observed::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !observed.snapshots.last().is_some_and(|snapshot| {
        snapshot.connectors().iter().any(|connector| {
            connector.state == connector::State::Connected && !connector.modes.is_empty()
        })
    }) {
        assert!(
            Instant::now() < deadline,
            "test device did not expose a connected mode"
        );
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    let snapshot = observed.snapshots.last().unwrap().clone();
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
    let id = kms
        .as_source_mut()
        .device_mut()
        .create_output(&snapshot, &plan, connector.handle, mode)
        .unwrap();
    assert!(matches!(
        kms.as_source_mut()
            .device_mut()
            .create_output(&snapshot, &plan, connector.handle, mode),
        Err(KmsError::OutputInUse { .. })
    ));
    let info = kms.as_source_ref().device().output(&id).unwrap();
    let before = control.get_crtc(info.crtc).unwrap();
    let (width, height) = mode.size();
    let buffer = control
        .create_dumb_buffer((u32::from(width), u32::from(height)), Fourcc::Xrgb8888, 32)
        .unwrap();
    let framebuffer = control.add_framebuffer(&buffer, 24, 32).unwrap();
    kms.as_source_ref()
        .device()
        .test_output(&id, framebuffer)
        .unwrap();
    let after = control.get_crtc(info.crtc).unwrap();
    assert_eq!(after.mode(), before.mode(), "TEST_ONLY changed the mode");
    assert_eq!(
        after.framebuffer(),
        before.framebuffer(),
        "TEST_ONLY changed the scanout framebuffer"
    );
    let invalid = control::from_u32(u32::MAX).unwrap();
    assert!(matches!(
        kms.as_source_ref().device().test_output(&id, invalid),
        Err(KmsError::Drm(_))
    ));
    kms.as_source_ref()
        .device()
        .test_output(&id, framebuffer)
        .unwrap();
    kms.as_source_mut().device_mut().remove_output(&id).unwrap();
    let replacement = kms
        .as_source_mut()
        .device_mut()
        .create_output(&snapshot, &plan, connector.handle, mode)
        .unwrap();
    assert!(matches!(
        kms.as_source_mut().device_mut().remove_output(&id),
        Err(KmsError::UnknownOutput)
    ));
    kms.as_source_ref()
        .device()
        .test_output(&replacement, framebuffer)
        .unwrap();
    kms.as_source_mut().device_mut().pause();
    kms.as_source_mut().device_mut().pause();
    assert!(matches!(
        kms.as_source_ref()
            .device()
            .test_output(&replacement, framebuffer),
        Err(KmsError::Inactive)
    ));
    assert!(matches!(
        kms.as_source_mut()
            .device_mut()
            .create_output(&snapshot, &plan, connector.handle, mode),
        Err(KmsError::Inactive)
    ));
    let competitor_fd = open();
    let (competitor_probe, competitor_discovery) =
        DrmOutputSource::new(competitor_fd.clone()).unwrap();
    let competitor = KmsSource::new(competitor_fd, competitor_probe.clone()).unwrap();
    assert!(kms.as_source_mut().device_mut().activate().is_err());
    assert!(!kms.as_source_ref().device().is_active());
    drop(competitor);
    competitor_probe.stop();
    drop(competitor_discovery);
    kms.as_source_mut().device_mut().activate().unwrap();
    kms.as_source_ref()
        .device()
        .test_output(&replacement, framebuffer)
        .unwrap();
    kms.as_source_mut()
        .device_mut()
        .remove_output(&replacement)
        .unwrap();
    probe.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !observed.stopped {
        assert!(Instant::now() < deadline);
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    event_loop.handle().remove(registration);
    drop(kms);

    // Retain the old framebuffer and its raw device reference while a fresh
    // source owns master. They must not control the new owner's master lifetime.
    let fresh_fd = open();
    let (fresh_probe, fresh_discovery) = DrmOutputSource::new(fresh_fd.clone()).unwrap();
    let mut fresh = KmsSource::new(fresh_fd, fresh_probe.clone()).unwrap();
    assert!(matches!(
        fresh
            .device_mut()
            .create_output(&snapshot, &plan, connector.handle, mode),
        Err(KmsError::DeviceInstance)
    ));
    control.destroy_framebuffer(framebuffer).unwrap();
    control.destroy_dumb_buffer(buffer).unwrap();
    drop(control);
    let contender_fd = open();
    let (contender_probe, contender_discovery) =
        DrmOutputSource::new(contender_fd.clone()).unwrap();
    assert!(matches!(
        KmsSource::new(contender_fd, contender_probe.clone()),
        Err(KmsError::Master(_))
    ));
    contender_probe.stop();
    drop(contender_discovery);
    fresh_probe.stop();
    drop(fresh_discovery);
    drop(fresh);
}
