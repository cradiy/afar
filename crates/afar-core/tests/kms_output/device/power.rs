use super::*;

fn present(
    source: &Dispatcher<'static, DirectDeviceSource, Observed>,
    event_loop: &mut EventLoop<Observed>,
    observed: &mut Observed,
    server: &mut WaylandServer,
    id: &afar_core::backend::KmsOutputId,
) {
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            id,
            server.output_identity().as_ref(),
            server,
            Color32F::new(1., 0., 0., 1.),
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(event_loop, observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    let event = next_event(event_loop, observed);
    assert!(matches!(event, KmsEvent::Presented { .. }));
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, server, Duration::ZERO)
        .unwrap();
}

pub(super) fn cycles(
    source: &Dispatcher<'static, DirectDeviceSource, Observed>,
    event_loop: &mut EventLoop<Observed>,
    observed: &mut Observed,
    server: &mut WaylandServer,
    control: &Control,
    id: &afar_core::backend::KmsOutputId,
) {
    let info = source.as_source_ref().device().kms().output(id).unwrap();
    // A kernel completion can be readable before dispatch. Keep its original
    // ownership instead of clearing scanout under an unacknowledged flip.
    assert!(source.as_source_mut().device_mut().request_update(id));
    let frame = source
        .as_source_mut()
        .device_mut()
        .render(
            id,
            server.output_identity().as_ref(),
            server,
            Color32F::new(0., 0., 1., 1.),
            Default::default(),
        )
        .unwrap()
        .unwrap();
    let frame = scene::gpu_complete(event_loop, observed, frame);
    source
        .as_source_mut()
        .device_mut()
        .gpu_ready(frame)
        .unwrap();
    assert!(matches!(
        source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, false),
        Err(DirectDeviceError::Kms(KmsError::FramePending))
    ));
    assert!(control.get_crtc(info.crtc).unwrap().framebuffer().is_some());
    let event = next_event(event_loop, observed);
    assert!(matches!(&event, KmsEvent::Presented { output, .. } if output == id));
    source
        .as_source_mut()
        .device_mut()
        .kms_event(event, server, Duration::ZERO)
        .unwrap();
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, false)
            .unwrap()
    );
    assert_eq!(control.get_crtc(info.crtc).unwrap().framebuffer(), None);
    let retained = source.as_source_ref().device().kms().output(id).unwrap();
    assert_eq!(retained.connector, info.connector);
    assert_eq!(retained.crtc, info.crtc);
    assert_eq!(retained.pending_mode, info.pending_mode);
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, false)
            .unwrap()
    );
    assert!(!source.as_source_mut().device_mut().request_update(id));
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .render(
                id,
                server.output_identity().as_ref(),
                server,
                Color32F::new(1., 0., 0., 1.),
                Default::default()
            )
            .unwrap()
            .is_none()
    );

    source
        .as_source_mut()
        .device_mut()
        .seat_event(SeatEvent::PauseSession)
        .unwrap();
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .seat_event(SeatEvent::ActivateSession)
            .unwrap()
    );
    assert_eq!(control.get_crtc(info.crtc).unwrap().framebuffer(), None);
    assert!(!source.as_source_mut().device_mut().request_update(id));
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, true)
            .unwrap()
    );
    present(source, event_loop, observed, server, id);
    assert!(control.get_crtc(info.crtc).unwrap().framebuffer().is_some());

    // An admitted GPU frame belongs to the old enabled interval, even if power
    // has already been restored by the time its completion is dispatched.
    assert!(source.as_source_mut().device_mut().request_update(id));
    let stale = source
        .as_source_mut()
        .device_mut()
        .render(
            id,
            server.output_identity().as_ref(),
            server,
            Color32F::new(0., 0., 1., 1.),
            Default::default(),
        )
        .unwrap()
        .unwrap();
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, false)
            .unwrap()
    );
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, true)
            .unwrap()
    );
    let stale = scene::gpu_complete(event_loop, observed, stale);
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .gpu_ready(stale)
            .unwrap()
            .redraw
    );
    assert_eq!(control.get_crtc(info.crtc).unwrap().framebuffer(), None);
    assert!(
        observed.events.is_empty(),
        "a stale frame must not submit a KMS flip"
    );
    present(source, event_loop, observed, server, id);
    assert!(control.get_crtc(info.crtc).unwrap().framebuffer().is_some());

    // Enabling while the seat is inactive records intent; only activation can
    // regain rendering admission, and the clear output stays dark until then.
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, false)
            .unwrap()
    );
    source
        .as_source_mut()
        .device_mut()
        .seat_event(SeatEvent::PauseSession)
        .unwrap();
    assert!(
        !source
            .as_source_mut()
            .device_mut()
            .set_output_enabled(id, true)
            .unwrap()
    );
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .render(
                id,
                server.output_identity().as_ref(),
                server,
                Color32F::new(1., 0., 0., 1.),
                Default::default()
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(control.get_crtc(info.crtc).unwrap().framebuffer(), None);
    assert!(
        source
            .as_source_mut()
            .device_mut()
            .seat_event(SeatEvent::ActivateSession)
            .unwrap()
    );
    present(source, event_loop, observed, server, id);
    assert!(control.get_crtc(info.crtc).unwrap().framebuffer().is_some());
}
