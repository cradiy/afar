use super::*;
use afar_core::{
    backend::{DirectDeviceError, DirectDeviceSource},
    composition::OutputGeometry,
    wayland::{OutputConfiguration, OutputDescription, WaylandServer},
};
use smithay::{
    backend::{drm::DrmDeviceFd, renderer::Color32F, session::Event as SeatEvent},
    utils::Transform,
};

#[path = "device/multi_output.rs"]
mod multi_output;

#[path = "device/power.rs"]
mod power;

fn open() -> DeviceFd {
    let path = std::env::var_os("AFAR_KMS_TEST_DEVICE")
        .expect("AFAR_KMS_TEST_DEVICE must name an isolated or explicitly authorized KMS node");
    DeviceFd::from(OwnedFd::from(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap(),
    ))
}

#[test]
#[ignore = "requires AFAR_KMS_TEST_DEVICE with GBM/EGL and XKB data; changes only that isolated or authorized device"]
fn device_orders_output_power_master_handoff_failed_resume_and_late_frame_retirement() {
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
    let (width, height) = mode.size();
    let geometry = OutputGeometry {
        size: (i32::from(width), i32::from(height)).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    };
    // A rejected composition target must release its CRTC reservation.
    assert!(matches!(
        source.as_source_mut().device_mut().configure_output(
            &snapshot,
            &plan,
            connector.handle,
            mode,
            OutputGeometry {
                size: (1, 1).into(),
                ..geometry
            },
        ),
        Err(DirectDeviceError::Output(_))
    ));
    let id = source
        .as_source_mut()
        .device_mut()
        .configure_output(&snapshot, &plan, connector.handle, mode, geometry)
        .unwrap();
    let crtc = source
        .as_source_ref()
        .device()
        .kms()
        .output(&id)
        .unwrap()
        .crtc;
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_power();
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: geometry.size,
        refresh_millihertz: 0,
        scale: 1.,
        location: (0, 0).into(),
    };
    server.publish_output(OutputDescription::nested(), configuration);
    let red = Color32F::new(1., 0., 0., 1.);
    let blue = Color32F::new(0., 0., 1., 1.);
    assert!(source.as_source_mut().device_mut().request_update(&id));
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            red,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    source
        .as_source_mut()
        .device_mut()
        .seat_event(SeatEvent::PauseSession)
        .unwrap();
    assert!(!source.as_source_mut().device_mut().request_update(&id));
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .render(
                &id,
                server.output_identity().as_ref(),
                &mut server,
                red,
                Default::default()
            )
            .unwrap()
            .is_none()
    );
    let contender = DrmDeviceFd::new_master(open()).expect("pause must relinquish real DRM master");
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .gpu_ready(frame)
            .unwrap()
            .redraw
    );
    assert_eq!(control.get_crtc(crtc).unwrap().framebuffer(), None);
    assert!(matches!(
        source
            .as_source_mut()
            .device_mut()
            .seat_event(SeatEvent::ActivateSession),
        Err(DirectDeviceError::Kms(_))
    ));
    assert!(!source.as_source_ref().device().kms().is_active());
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .render(
                &id,
                server.output_identity().as_ref(),
                &mut server,
                red,
                Default::default()
            )
            .unwrap()
            .is_none()
    );
    drop(contender);
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .seat_event(SeatEvent::ActivateSession)
            .unwrap()
    );
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            red,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert!(matches!(&event, KmsEvent::Presented { output, .. } if output == &id));
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, &mut server, Duration::ZERO)
        .unwrap();
    assert!(control.get_crtc(crtc).unwrap().framebuffer().is_some());

    // A frame already rendering for a retired Wayland output still completes
    // on this CRTC. It must not confirm power for a newly published instance.
    assert!(source.as_source_mut().device_mut().request_update(&id));
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            blue,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    server.remove_output(&server.output_identity().unwrap());
    server.publish_output(OutputDescription::nested(), configuration);
    let current = server.output_identity().unwrap();
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, &mut server, Duration::ZERO)
        .unwrap();
    assert!(!server.output_powered(&current));
    assert_eq!(server.output_power_request(&current), Some(true));
    assert!(source.as_source_mut().device_mut().request_update(&id));
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            red,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, &mut server, Duration::ZERO)
        .unwrap();
    assert!(server.output_powered(&current));
    assert_eq!(server.output_power_request(&current), None);

    power::cycles(
        &source,
        &mut event_loop,
        &mut observed,
        &mut server,
        &control,
        &id,
    );

    // A real flip queued before seat loss must not acknowledge a resumed frame.
    event_loop.handle().remove(registration);
    assert!(source.as_source_mut().device_mut().request_update(&id));
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            blue,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    source
        .as_source_mut()
        .device_mut()
        .seat_event(SeatEvent::PauseSession)
        .unwrap();
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .seat_event(SeatEvent::ActivateSession)
            .unwrap()
    );
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            red,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    assert_eq!(control.get_crtc(crtc).unwrap().framebuffer(), None);
    registration = event_loop
        .handle()
        .register_dispatcher(source.clone())
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert!(matches!(&event, KmsEvent::Discarded { output } if output == &id));
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, &mut server, Duration::ZERO)
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert!(matches!(&event, KmsEvent::Presented { output, .. } if output == &id));
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, &mut server, Duration::ZERO)
        .unwrap();

    assert!(source.as_source_mut().device_mut().request_update(&id));
    let late = source
        .as_source_mut()
        .device_mut()
        .render(
            &id,
            server.output_identity().as_ref(),
            &mut server,
            blue,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    source
        .as_source_mut()
        .device_mut()
        .remove_output(&id)
        .unwrap();
    let replacement = source
        .as_source_mut()
        .device_mut()
        .configure_output(&snapshot, &plan, connector.handle, mode, geometry)
        .unwrap();
    assert_ne!(id, replacement);
    let late = scene::gpu_complete(&mut event_loop, &mut observed, late);
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .gpu_ready(late)
            .unwrap()
            .redraw
    );
    assert_eq!(control.get_crtc(crtc).unwrap().framebuffer(), None);
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .request_update(&replacement)
    );
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            &replacement,
            server.output_identity().as_ref(),
            &mut server,
            blue,
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(&mut event_loop, &mut observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert!(matches!(&event, KmsEvent::Presented { output, .. } if output == &replacement));
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, &mut server, Duration::ZERO)
        .unwrap();
    probe.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !observed.stopped {
        assert!(Instant::now() < deadline, "discovery worker did not retire");
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    event_loop.handle().remove(registration);
    drop(source);
    let _new_owner =
        DrmDeviceFd::new_master(open()).expect("device teardown must release DRM master");
}
