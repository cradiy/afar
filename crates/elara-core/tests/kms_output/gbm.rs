use super::*;
use std::collections::HashSet;

use elara_core::{
    backend::{DeviceRenderer, FrameCompletion, GbmOutput, GbmOutputError},
    composition::OutputGeometry,
};
use smithay::{
    backend::{
        allocator::dmabuf::AsDmabuf,
        renderer::{
            Bind, Color32F, ExportMem,
            element::{Id, Kind, solid::SolidColorRenderElement},
        },
    },
    utils::{Rectangle, Transform},
};

fn gpu_complete(
    event_loop: &mut EventLoop<Observed>,
    observed: &mut Observed,
    frame: GbmFrame,
    sync: SyncPoint,
) -> GbmFrame {
    event_loop
        .handle()
        .insert_source(
            FrameCompletion::new(sync, frame).unwrap(),
            |frame, _, observed| observed.ready = Some(frame),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while observed.ready.is_none() {
        assert!(Instant::now() < deadline, "GPU frame did not complete");
        event_loop
            .dispatch(Duration::from_millis(20), observed)
            .unwrap();
    }
    observed.ready.take().unwrap()
}

fn assert_pixels(
    graphics: &mut DeviceRenderer,
    frame: &GbmFrame,
    size: (u16, u16),
    blue_on_right: bool,
) {
    let (width, height) = (usize::from(size.0), usize::from(size.1));
    let mut dmabuf = frame.buffer().export().unwrap();
    let renderer = graphics.renderer();
    let target = renderer.bind(&mut dmabuf).unwrap();
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size((i32::from(size.0), i32::from(size.1)).into()),
            Fourcc::Abgr8888,
        )
        .unwrap();
    let bytes = renderer.map_texture(&mapping).unwrap();
    assert_eq!(bytes.len(), width * height * 4);
    for (index, pixel) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % width, index / width);
        let blue = y < height / 2 && (x >= width / 2) == blue_on_right;
        let green = y >= height / 2 && x >= width / 2;
        assert_eq!(
            pixel,
            if blue {
                &[0, 0, 255, 255]
            } else if green {
                &[0, 255, 0, 255]
            } else {
                &[255, 0, 0, 255]
            },
            "pixel at ({x}, {y})"
        );
    }
}

#[test]
#[ignore = "requires ELARA_KMS_TEST_DEVICE with GBM/EGL; renders and commits only to that isolated or explicitly authorized device"]
fn gbm_composition_reuses_buffers_and_retires_cached_framebuffers_without_master_ownership() {
    let _device = KMS_DEVICE.lock().unwrap();
    let path = std::env::var_os("ELARA_KMS_TEST_DEVICE")
        .expect("ELARA_KMS_TEST_DEVICE must name an isolated or explicitly authorized KMS node");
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
    assert_eq!(
        DrmNode::from_file(&control).unwrap().ty(),
        NodeType::Primary
    );
    let (probe, discovery) = DrmOutputSource::new(control.0.clone()).unwrap();
    let kms = KmsSource::<GbmFrame>::new(control.0.clone(), probe.clone()).unwrap();
    let kms = Dispatcher::new(kms, |event, _, observed: &mut Observed| {
        observed.events.push_back(event)
    });
    let mut event_loop = EventLoop::<Observed>::try_new().unwrap();
    let registration = event_loop
        .handle()
        .register_dispatcher(kms.clone())
        .unwrap();
    event_loop
        .handle()
        .insert_source(discovery, |event, snapshot, observed| match event {
            DrmOutputEvent::Updated(_) => observed.snapshots.push(snapshot.clone()),
            DrmOutputEvent::Stopped => observed.stopped = true,
            event => panic!("discovery failed: {event:?}"),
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
            "test device has no connected mode"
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
    let info = kms.as_source_ref().device().output(&id).unwrap();
    let mut graphics = DeviceRenderer::new(control.0.clone()).unwrap();
    eprintln!(
        "KMS renderer: {:?}, software={}",
        graphics.node(),
        graphics.renderer().is_software()
    );
    let (width, height) = mode.size();
    let geometry = OutputGeometry {
        size: (i32::from(width), i32::from(height)).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    };
    let before = control.get_crtc(info.crtc).unwrap();
    let mut other_graphics = DeviceRenderer::new(open()).unwrap();
    assert!(
        matches!(
            GbmOutput::new(
                kms.as_source_ref().device(),
                &id,
                &mut other_graphics,
                geometry
            ),
            Err(GbmOutputError::DeviceMismatch)
        ),
        "GEM handle numbers must not cross separately opened DRM files"
    );
    drop(other_graphics);
    let mut output =
        GbmOutput::new(kms.as_source_ref().device(), &id, &mut graphics, geometry).unwrap();
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        before.framebuffer(),
        "swapchain validation must not modeset"
    );
    let blue_id = Id::new();
    let blue = |right: bool| {
        SolidColorRenderElement::new(
            blue_id.clone(),
            Rectangle::new(
                (if right { i32::from(width / 2) } else { 0 }, 0).into(),
                (
                    i32::from(if right { width - width / 2 } else { width / 2 }),
                    i32::from(height / 2),
                )
                    .into(),
            ),
            usize::from(right),
            Color32F::new(0., 0., 1., 1.),
            Kind::Unspecified,
        )
    };
    let green = SolidColorRenderElement::new(
        Id::new(),
        Rectangle::new(
            (i32::from(width / 2), i32::from(height / 2)).into(),
            (i32::from(width - width / 2), i32::from(height - height / 2)).into(),
        ),
        0,
        Color32F::new(0., 1., 0., 1.),
        Kind::Unspecified,
    );
    let scene = [blue(false), green.clone()];
    let clear = Color32F::new(1., 0., 0., 1.);
    let mut framebuffers = HashSet::new();
    let mut skipped = 0;
    for _ in 0..8 {
        let mut frame = output.acquire(kms.as_source_ref().device()).unwrap();
        assert!(
            matches!(
                output.acquire(kms.as_source_ref().device()),
                Err(GbmOutputError::BuffersBusy)
            ),
            "a second unsubmitted frame could invalidate damage ordering"
        );
        framebuffers.insert(*frame.as_ref());
        let rendered = output
            .render(&mut graphics, &mut frame, &scene, clear)
            .unwrap();
        if rendered.damaged {
            assert!(
                matches!(
                    output.render(&mut graphics, &mut frame, &scene, clear),
                    Err(GbmOutputError::FrameAlreadyRendered)
                ),
                "damage history must advance once per submitted frame"
            );
        }
        let frame = gpu_complete(&mut event_loop, &mut observed, frame, rendered.sync.clone());
        assert_pixels(&mut graphics, &frame, mode.size(), false);
        if rendered.damaged {
            let fb = *frame.as_ref();
            output
                .submit(kms.as_source_mut().device_mut(), frame)
                .unwrap();
            assert!(
                matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == id)
            );
            assert_eq!(control.get_crtc(info.crtc).unwrap().framebuffer(), Some(fb));
        } else {
            skipped += 1;
            drop(frame);
        }
    }
    assert!(
        skipped >= 2,
        "an unchanged scene must remain idle across repeated acquisitions"
    );
    assert_eq!(
        framebuffers.len(),
        2,
        "steady composition should reuse its two framebuffer exports"
    );

    let changed = [blue(true), green];
    let mut stale = output.acquire(kms.as_source_ref().device()).unwrap();
    let rendered = output
        .render(&mut graphics, &mut stale, &changed, clear)
        .unwrap();
    let stale = gpu_complete(&mut event_loop, &mut observed, stale, rendered.sync);
    kms.as_source_mut().device_mut().pause();
    kms.as_source_mut().device_mut().activate().unwrap();
    let rejected = output
        .submit(kms.as_source_mut().device_mut(), stale)
        .unwrap_err();
    assert!(matches!(rejected.error, KmsError::StaleFrame));
    drop(rejected.frame);

    let mut discarded = output.acquire(kms.as_source_ref().device()).unwrap();
    let rendered = output
        .render(&mut graphics, &mut discarded, &changed, clear)
        .unwrap();
    assert!(rendered.damaged);
    drop(gpu_complete(
        &mut event_loop,
        &mut observed,
        discarded,
        rendered.sync,
    ));
    let mut frame = output.acquire(kms.as_source_ref().device()).unwrap();
    let rendered = output
        .render(&mut graphics, &mut frame, &changed, clear)
        .unwrap();
    assert!(
        rendered.damaged,
        "discarded rendering must not become accepted damage history"
    );
    let frame = gpu_complete(&mut event_loop, &mut observed, frame, rendered.sync.clone());
    assert_pixels(&mut graphics, &frame, mode.size(), true);
    output
        .submit(kms.as_source_mut().device_mut(), frame)
        .unwrap();
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == id)
    );

    // Successful reset leaves scanout disabled even when the scene is unchanged.
    // The existing pool must repaint and submit rather than remain falsely idle.
    kms.as_source_mut().device_mut().pause();
    kms.as_source_mut().device_mut().activate().unwrap();
    let mut frame = output.acquire(kms.as_source_ref().device()).unwrap();
    let rendered = output
        .render(&mut graphics, &mut frame, &changed, clear)
        .unwrap();
    assert!(
        rendered.damaged,
        "device reactivation must invalidate output history"
    );
    let frame = gpu_complete(&mut event_loop, &mut observed, frame, rendered.sync);
    assert_pixels(&mut graphics, &frame, mode.size(), true);
    output
        .submit(kms.as_source_mut().device_mut(), frame)
        .unwrap();
    assert!(
        matches!(next_event(&mut event_loop, &mut observed), KmsEvent::Presented { output, .. } if output == id)
    );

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
    let fresh_fd = open();
    let (fresh_probe, fresh_discovery) = DrmOutputSource::new(fresh_fd.clone()).unwrap();
    let fresh = KmsSource::<GbmFrame>::new(fresh_fd, fresh_probe.clone())
        .expect("cached GBM framebuffers must not retain DRM master after the source retires");
    drop(output);
    drop(graphics);
    let contender_fd = open();
    let (contender_probe, contender_discovery) =
        DrmOutputSource::new(contender_fd.clone()).unwrap();
    assert!(
        matches!(
            KmsSource::<GbmFrame>::new(contender_fd, contender_probe.clone()),
            Err(KmsError::Master(_))
        ),
        "old cache destruction must not drop the new owner's master"
    );
    contender_probe.stop();
    drop(contender_discovery);
    fresh_probe.stop();
    drop(fresh_discovery);
    drop(fresh);
}
