use std::{
    cell::Cell,
    collections::VecDeque,
    fs::OpenOptions,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use elara_core::backend::{
    DrmOutputEvent, DrmOutputSnapshot, DrmOutputSource, DrmProbe, DrmProbeKind, GbmFrame, KmsError,
    KmsEvent, KmsFramebuffer, KmsSource,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        drm::{DrmNode, NodeType},
        renderer::sync::{Fence, Interrupted, SyncPoint},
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

#[path = "kms_output/device.rs"]
mod device;
#[path = "kms_output/fixture.rs"]
mod fixture;
#[path = "kms_output/gbm.rs"]
mod gbm;
#[path = "kms_output/scene.rs"]
mod scene;

static KMS_DEVICE: Mutex<()> = Mutex::new(());

#[derive(Debug)]
struct Control(DeviceFd);
impl AsFd for Control {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Control {}
impl control::Device for Control {}

#[derive(Debug)]
struct Frame {
    framebuffer: control::framebuffer::Handle,
    buffer: control::dumbbuffer::DumbBuffer,
    control: Control,
    drops: Rc<Cell<usize>>,
    probe: DrmProbe,
}

impl Frame {
    fn new(control: &Control, probe: &DrmProbe, size: (u16, u16), drops: &Rc<Cell<usize>>) -> Self {
        let buffer = control
            .create_dumb_buffer((u32::from(size.0), u32::from(size.1)), Fourcc::Xrgb8888, 32)
            .unwrap();
        Self {
            framebuffer: control.add_framebuffer(&buffer, 24, 32).unwrap(),
            buffer,
            control: Control(control.0.clone()),
            drops: drops.clone(),
            probe: probe.clone(),
        }
    }
}

impl KmsFramebuffer for Frame {
    fn probe(&self) -> &DrmProbe {
        &self.probe
    }
}

impl AsRef<control::framebuffer::Handle> for Frame {
    fn as_ref(&self) -> &control::framebuffer::Handle {
        &self.framebuffer
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.control.destroy_framebuffer(self.framebuffer).unwrap();
        self.control.destroy_dumb_buffer(self.buffer).unwrap();
        self.drops.set(self.drops.get() + 1);
    }
}

#[derive(Debug)]
struct RenderFence(Arc<AtomicBool>);

impl Fence for RenderFence {
    fn completion_result(&self, _: Option<BorrowedFd<'_>>) -> std::io::Result<()> {
        Ok(())
    }

    fn is_signaled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    fn wait(&self) -> Result<(), Interrupted> {
        panic!("KMS admission must not wait for rendering")
    }
    fn is_exportable(&self) -> bool {
        false
    }
    fn export(&self) -> Option<OwnedFd> {
        None
    }
}

#[derive(Default)]
struct Observed {
    snapshots: Vec<DrmOutputSnapshot>,
    stopped: bool,
    events: VecDeque<KmsEvent>,
    ready: Option<GbmFrame>,
    direct_ready: Option<elara_core::backend::DirectFrame>,
}

fn next_event(event_loop: &mut EventLoop<Observed>, observed: &mut Observed) -> KmsEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(event) = observed.events.pop_front() {
            return event;
        }
        assert!(Instant::now() < deadline, "page flip did not complete");
        event_loop
            .dispatch(Duration::from_millis(20), observed)
            .unwrap();
    }
}

#[test]
#[ignore = "requires ELARA_KMS_TEST_DEVICE; acquires master and resets only that isolated or explicitly authorized device"]
fn atomic_output_tests_pause_resume_retirement_and_device_instance_isolation() {
    let _device = KMS_DEVICE.lock().unwrap();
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
    let kms = KmsSource::<Frame>::new(control.0.clone(), probe.clone()).unwrap();
    let mut event_loop = EventLoop::<Observed>::try_new().unwrap();
    let kms = Dispatcher::new(kms, |event, _, observed: &mut Observed| {
        observed.events.push_back(event);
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

    let drops = Rc::new(Cell::new(0));
    let ready = SyncPoint::signaled();
    let (unrelated_probe, unrelated_discovery) = DrmOutputSource::new(control.0.clone()).unwrap();
    let foreign = Frame::new(
        &control,
        &unrelated_probe,
        mode.size(),
        &Rc::new(Cell::new(0)),
    );
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&id, foreign, &ready)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::DeviceInstance));
    drop(rejected.frame);
    unrelated_probe.stop();
    drop(unrelated_discovery);
    let first = Frame::new(&control, &probe, mode.size(), &drops);
    let first_fb = first.framebuffer;
    kms.as_source_mut()
        .device_mut()
        .submit_output(&id, first, &ready)
        .unwrap();
    assert!(observed.events.is_empty(), "submission is not presentation");
    let second = Frame::new(&control, &probe, mode.size(), &drops);
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&id, second, &ready)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::FramePending));
    assert_eq!(
        drops.get(),
        0,
        "in-flight and rejected frames must remain owned"
    );
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == id)
    );
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        Some(first_fb)
    );
    assert_eq!(drops.get(), 0, "page flip must retain the displayed frame");
    kms.as_source_mut().device_mut().activate().unwrap();
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        Some(first_fb),
        "activating an active device must not reset scanout"
    );

    let signal = Arc::new(AtomicBool::new(false));
    let rendering = SyncPoint::from(RenderFence(signal.clone()));
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&id, rejected.frame, &rendering)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::RenderingPending));
    assert_eq!(drops.get(), 0);
    signal.store(true, Ordering::SeqCst);
    let second_fb = rejected.frame.framebuffer;
    kms.as_source_mut()
        .device_mut()
        .submit_output(&id, rejected.frame, &rendering)
        .unwrap();
    assert_eq!(
        drops.get(),
        0,
        "the old frame remains owned until completion"
    );
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == id)
    );
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        Some(second_fb)
    );
    assert_eq!(drops.get(), 1);

    let small = Frame::new(&control, &probe, (width / 2, height / 2), &drops);
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&id, small, &ready)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::Drm(_)));
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        Some(second_fb)
    );
    assert_eq!(
        drops.get(),
        1,
        "submission failure must return the rejected owner"
    );
    drop(rejected.frame);
    assert_eq!(drops.get(), 2);

    // Remove/recreate before reading the old completion. Its CRTC cannot accept
    // a new frame until that old event has been consumed for the original ID.
    let third = Frame::new(&control, &probe, mode.size(), &drops);
    kms.as_source_mut()
        .device_mut()
        .submit_output(&id, third, &ready)
        .unwrap();
    kms.as_source_mut().device_mut().remove_output(&id).unwrap();
    assert_eq!(
        drops.get(),
        4,
        "clear retires both displayed and pending owners"
    );
    let replacement = kms
        .as_source_mut()
        .device_mut()
        .create_output(&snapshot, &plan, connector.handle, mode)
        .unwrap();
    assert!(matches!(
        kms.as_source_mut().device_mut().remove_output(&id),
        Err(KmsError::UnknownOutput)
    ));
    let fourth = Frame::new(&control, &probe, mode.size(), &drops);
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&replacement, fourth, &ready)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::FramePending));
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Discarded { output } if output == id)
    );
    kms.as_source_mut()
        .device_mut()
        .submit_output(&replacement, rejected.frame, &ready)
        .unwrap();
    kms.as_source_ref()
        .device()
        .test_output(&replacement, framebuffer)
        .unwrap();
    kms.as_source_mut().device_mut().pause();
    kms.as_source_mut().device_mut().pause();
    assert_eq!(drops.get(), 4, "pause does not prove scanout has stopped");
    let inactive = Frame::new(&control, &probe, mode.size(), &Rc::new(Cell::new(0)));
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&replacement, inactive, &ready)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::Inactive));
    drop(rejected.frame);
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
    let competitor = KmsSource::<Frame>::new(competitor_fd, competitor_probe.clone()).unwrap();
    assert!(kms.as_source_mut().device_mut().activate().is_err());
    assert!(!kms.as_source_ref().device().is_active());
    assert_eq!(
        drops.get(),
        4,
        "failed activation must retain the old frame"
    );
    drop(competitor);
    competitor_probe.stop();
    drop(competitor_discovery);
    kms.as_source_mut().device_mut().activate().unwrap();
    assert_eq!(
        drops.get(),
        5,
        "successful reset retires the cancelled frame"
    );
    let fifth = Frame::new(&control, &probe, mode.size(), &drops);
    let rejected = kms
        .as_source_mut()
        .device_mut()
        .submit_output(&replacement, fifth, &ready)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::FramePending));
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Discarded { output } if output == replacement)
    );
    kms.as_source_mut()
        .device_mut()
        .submit_output(&replacement, rejected.frame, &ready)
        .unwrap();
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == replacement)
    );
    let sixth = Frame::new(&control, &probe, mode.size(), &drops);
    kms.as_source_mut()
        .device_mut()
        .submit_output(&replacement, sixth, &ready)
        .unwrap();
    kms.as_source_mut().device_mut().pause();
    kms.as_source_mut()
        .device_mut()
        .remove_output(&replacement)
        .unwrap();
    assert_eq!(
        drops.get(),
        5,
        "inactive removal must keep both scanout owners"
    );
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Discarded { output } if output == replacement)
    );
    assert_eq!(
        drops.get(),
        5,
        "an event does not release a cancelled current buffer"
    );
    kms.as_source_mut().device_mut().activate().unwrap();
    assert_eq!(drops.get(), 7);
    let replacement = kms
        .as_source_mut()
        .device_mut()
        .create_output(&snapshot, &plan, connector.handle, mode)
        .unwrap();
    kms.as_source_ref()
        .device()
        .test_output(&replacement, framebuffer)
        .unwrap();
    probe.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !observed.stopped {
        assert!(Instant::now() < deadline);
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    assert!(
        observed.events.is_empty(),
        "TEST_ONLY must not generate completion events"
    );
    let seventh = Frame::new(&control, &probe, mode.size(), &drops);
    kms.as_source_mut()
        .device_mut()
        .submit_output(&replacement, seventh, &ready)
        .unwrap();
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == replacement)
    );
    let eighth = Frame::new(&control, &probe, mode.size(), &drops);
    kms.as_source_mut()
        .device_mut()
        .submit_output(&replacement, eighth, &ready)
        .unwrap();
    event_loop.handle().remove(registration);
    drop(kms);
    assert_eq!(
        drops.get(),
        9,
        "source teardown retires displayed and pending frames without dispatching another event"
    );

    // Retain the old framebuffer and its raw device reference while a fresh
    // source owns master. They must not control the new owner's master lifetime.
    let fresh_fd = open();
    let (fresh_probe, fresh_discovery) = DrmOutputSource::new(fresh_fd.clone()).unwrap();
    let mut fresh = KmsSource::<Frame>::new(fresh_fd, fresh_probe.clone()).unwrap();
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
        KmsSource::<Frame>::new(contender_fd, contender_probe.clone()),
        Err(KmsError::Master(_))
    ));
    contender_probe.stop();
    drop(contender_discovery);
    fresh_probe.stop();
    drop(fresh_discovery);
    drop(fresh);
}
