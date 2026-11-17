use super::*;
use afar_core::backend::{DirectFrame, KmsOutputId};

fn render(
    source: &Dispatcher<'static, DirectDeviceSource, Observed>,
    id: &KmsOutputId,
    server: &mut WaylandServer,
    color: Color32F,
) -> DirectFrame {
    let mut source = source.as_source_mut();
    let device = source.device_mut();
    let _ = device.request_update(id);
    device
        .render(id, None, server, color, Default::default())
        .unwrap()
        .expect("this output must independently admit a frame")
}

fn flips(
    source: &Dispatcher<'static, DirectDeviceSource, Observed>,
    event_loop: &mut EventLoop<Observed>,
    observed: &mut Observed,
    server: &mut WaylandServer,
    control: &Control,
    mut expected: Vec<(KmsOutputId, control::framebuffer::Handle)>,
) {
    while !expected.is_empty() {
        let event = next_event(event_loop, observed);
        let KmsEvent::Presented { output, .. } = &event else {
            panic!("expected a displayed frame, got {event:?}");
        };
        let index = expected.iter().position(|(id, _)| id == output).unwrap();
        let (id, framebuffer) = expected.swap_remove(index);
        let mut source = source.as_source_mut();
        let device = source.device_mut();
        device.kms_event(event, server, Duration::ZERO).unwrap();
        let crtc = device.kms().output(&id).unwrap().crtc;
        assert_eq!(
            control.get_crtc(crtc).unwrap().framebuffer(),
            Some(framebuffer)
        );
    }
}

#[test]
#[ignore = "requires AFAR_KMS_TEST_DEVICE with two connected CRTCs and GBM/EGL; changes only that isolated or authorized device"]
fn two_outputs_route_concurrent_frames_and_retire_independently_across_replacement_and_suspend() {
    let _device = KMS_DEVICE.lock().unwrap();
    let control = Control(open());
    let (probe, discovery) = DrmOutputSource::new(control.0.clone()).unwrap();
    let source = Dispatcher::new(
        DirectDeviceSource::new(control.0.clone(), probe.clone()).unwrap(),
        |event, _, observed: &mut Observed| observed.events.push_back(event),
    );
    let mut event_loop = EventLoop::<Observed>::try_new().unwrap();
    let mut registration = event_loop
        .handle()
        .register_dispatcher(source.clone())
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
    while observed.snapshots.is_empty() {
        assert!(Instant::now() < deadline, "output discovery timed out");
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    let snapshot = observed.snapshots.last().unwrap().clone();
    let connectors: Vec<_> = snapshot
        .connectors()
        .iter()
        .filter(|connector| {
            connector.state == connector::State::Connected && !connector.modes.is_empty()
        })
        .take(2)
        .collect();
    assert_eq!(
        connectors.len(),
        2,
        "this regression needs two connected heads"
    );
    let plan = snapshot
        .plan_crtcs(
            &connectors.iter().map(|c| c.handle).collect::<Vec<_>>(),
            None,
        )
        .unwrap();
    let modes: Vec<_> = connectors
        .iter()
        .map(|connector| {
            *connector
                .modes
                .iter()
                .min_by_key(|mode| u32::from(mode.size().0) * u32::from(mode.size().1))
                .unwrap()
        })
        .collect();
    let geometries: Vec<_> = modes
        .iter()
        .map(|mode| OutputGeometry {
            size: (i32::from(mode.size().0), i32::from(mode.size().1)).into(),
            scale: 1.0.into(),
            transform: Transform::Normal,
        })
        .collect();
    let mut ids: Vec<_> = (0..2)
        .map(|i| {
            source
                .as_source_mut()
                .device_mut()
                .configure_output(
                    &snapshot,
                    &plan,
                    connectors[i].handle,
                    modes[i],
                    geometries[i],
                )
                .unwrap()
        })
        .collect();
    let crtcs: Vec<_> = ids
        .iter()
        .map(|id| {
            source
                .as_source_ref()
                .device()
                .kms()
                .output(id)
                .unwrap()
                .crtc
        })
        .collect();
    assert_ne!(crtcs[0], crtcs[1]);
    let mut server = WaylandServer::new().unwrap();
    let red = Color32F::new(1., 0., 0., 1.);
    let blue = Color32F::new(0., 0., 1., 1.);

    // Both outputs render concurrently. Deliver GPU completions in reverse order.
    let first = render(&source, &ids[0], &mut server, red);
    let second = render(&source, &ids[1], &mut server, blue);
    let first_fb = *first.target().as_ref();
    let second_fb = *second.target().as_ref();
    for frame in [second, first] {
        let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
        source
            .as_source_mut()
            .device_mut()
            .gpu_ready(frame)
            .unwrap();
    }
    flips(
        &source,
        &mut event_loop,
        &mut observed,
        &mut server,
        &control,
        vec![(ids[0].clone(), first_fb), (ids[1].clone(), second_fb)],
    );

    // Power changes on one head must preserve the other's scanout and admission.
    source
        .as_source_mut()
        .device_mut()
        .set_output_enabled(&ids[0], false)
        .unwrap();
    assert_eq!(control.get_crtc(crtcs[0]).unwrap().framebuffer(), None);
    assert_eq!(
        control.get_crtc(crtcs[1]).unwrap().framebuffer(),
        Some(second_fb)
    );
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .render(&ids[0], None, &mut server, red, Default::default())
            .unwrap()
            .is_none()
    );
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(&ids[0], true)
            .unwrap()
    );

    source
        .as_source_mut()
        .device_mut()
        .seat_event(SeatEvent::PauseSession)
        .unwrap();
    for id in &ids {
        assert!(!source.as_source_mut().device_mut().request_update(id));
    }
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .seat_event(SeatEvent::ActivateSession)
            .unwrap()
    );
    event_loop.handle().remove(registration);
    let first = render(&source, &ids[0], &mut server, blue);
    let second = render(&source, &ids[1], &mut server, red);
    let second_fb = *second.target().as_ref();
    for frame in [first, second] {
        let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
        source
            .as_source_mut()
            .device_mut()
            .gpu_ready(frame)
            .unwrap();
    }

    // Remove a head with an unread page flip. Its replacement must be unblocked
    // by that retired instance's event, while the other CRTC still presents.
    let retired = ids[0].clone();
    source
        .as_source_mut()
        .device_mut()
        .remove_output(&retired)
        .unwrap();
    ids[0] = source
        .as_source_mut()
        .device_mut()
        .configure_output(
            &snapshot,
            &plan,
            connectors[0].handle,
            modes[0],
            geometries[0],
        )
        .unwrap();
    let replacement = render(&source, &ids[0], &mut server, red);
    let replacement_fb = *replacement.target().as_ref();
    let replacement = scene::gpu_complete(&mut event_loop, &mut observed, replacement);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(replacement)
        .unwrap();
    registration = event_loop
        .handle()
        .register_dispatcher(source.clone())
        .unwrap();
    let old = next_event(&mut event_loop, &mut observed);
    // The event queue may already contain the unaffected head's completion.
    if matches!(&old, KmsEvent::Presented { output, .. } if output == &ids[1]) {
        source
            .as_source_mut()
            .device_mut()
            .kms_event(old, &mut server, Duration::ZERO)
            .unwrap();
        let old = next_event(&mut event_loop, &mut observed);
        assert!(matches!(&old, KmsEvent::Discarded { output } if output == &retired));
        source
            .as_source_mut()
            .device_mut()
            .kms_event(old, &mut server, Duration::ZERO)
            .unwrap();
        flips(
            &source,
            &mut event_loop,
            &mut observed,
            &mut server,
            &control,
            vec![(ids[0].clone(), replacement_fb)],
        );
    } else {
        assert!(matches!(&old, KmsEvent::Discarded { output } if output == &retired));
        source
            .as_source_mut()
            .device_mut()
            .kms_event(old, &mut server, Duration::ZERO)
            .unwrap();
        flips(
            &source,
            &mut event_loop,
            &mut observed,
            &mut server,
            &control,
            vec![
                (ids[0].clone(), replacement_fb),
                (ids[1].clone(), second_fb),
            ],
        );
    }
    assert_eq!(
        control.get_crtc(crtcs[1]).unwrap().framebuffer(),
        Some(second_fb)
    );

    // An old GPU completion must not finish the replacement's rendering phase.
    let old_gpu = render(&source, &ids[0], &mut server, blue);
    source
        .as_source_mut()
        .device_mut()
        .remove_output(&ids[0])
        .unwrap();
    ids[0] = source
        .as_source_mut()
        .device_mut()
        .configure_output(
            &snapshot,
            &plan,
            connectors[0].handle,
            modes[0],
            geometries[0],
        )
        .unwrap();
    let replacement = render(&source, &ids[0], &mut server, blue);
    let replacement_fb = *replacement.target().as_ref();
    let old_gpu = scene::gpu_complete(&mut event_loop, &mut observed, old_gpu);
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .gpu_ready(old_gpu)
            .unwrap()
            .redraw
    );
    assert_eq!(control.get_crtc(crtcs[0]).unwrap().framebuffer(), None);
    let replacement = scene::gpu_complete(&mut event_loop, &mut observed, replacement);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(replacement)
        .unwrap();
    flips(
        &source,
        &mut event_loop,
        &mut observed,
        &mut server,
        &control,
        vec![(ids[0].clone(), replacement_fb)],
    );
    assert_eq!(
        control.get_crtc(crtcs[1]).unwrap().framebuffer(),
        Some(second_fb)
    );

    source.as_source_mut().device_mut().unplug();
    for id in &ids {
        assert!(!source.as_source_mut().device_mut().request_update(id));
        assert!(
            source
                .as_source_mut()
                .device_mut()
                .render(id, None, &mut server, red, Default::default())
                .unwrap()
                .is_none()
        );
    }
    probe.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !observed.stopped {
        assert!(Instant::now() < deadline, "discovery did not retire");
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    event_loop.handle().remove(registration);
}
