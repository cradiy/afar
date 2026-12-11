use std::collections::BTreeMap;

use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1, wp_tearing_control_v1,
};

use super::*;

#[test]
fn tearing_control_global_follows_backend_enablement_and_double_buffers_fullscreen_hint() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            location: (0, 0).into(),
            size: (800, 600).into(),
            refresh_millihertz: 144_000,
            scale: 1.0,
            transform: Transform::Normal,
        },
    );
    let output = server.output_identity().unwrap();
    let output_name = output.upgrade().unwrap().name();

    // Not advertised until backend confirms async page flip support.
    let early = TestClient::connect(&mut server);
    assert!(early.probe.tearing.is_none());
    drop(early);

    server.enable_tearing_control();
    let mut client = TestClient::connect(&mut server);
    let manager = client
        .probe
        .tearing
        .clone()
        .expect("wp_tearing_control_manager_v1 must be advertised after enable_tearing_control");

    let native = Native::new(&client);
    let buffer = scene::solid(&client, (800, 600), 0xff224466);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());

    // Default VRR policy is Off; non-fullscreen windows do not request tearing or on-demand VRR.
    assert_eq!(server.output_vrr_policy(&output), OutputVrr::Off);
    assert!(!server.output_has_foreground_fullscreen(&output));
    assert!(!server.output_wants_tearing(&output));

    // Configure VRR on-demand via ConfiguredOutput.
    server
        .configure_outputs(&BTreeMap::from([(
            output_name.clone(),
            ConfiguredOutput {
                vrr: Some(OutputVrr::OnDemand),
                allow_tearing: Some(true),
                ..ConfiguredOutput::default()
            },
        )]))
        .unwrap();
    assert_eq!(server.output_vrr_policy(&output), OutputVrr::OnDemand);

    // Request async presentation hint on the surface before fullscreen + before commit.
    let control = manager.get_tearing_control(&native.surface, &client.queue.handle(), ());
    control.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    client.sync(&mut server);
    assert!(
        !server.output_wants_tearing(&output),
        "non-fullscreen and uncommitted hint must not request tearing"
    );

    // Make the window fullscreen and acknowledge configure, without committing the new hint yet?
    // Fullscreen ack commits the surface, which atomically applies the double-buffered Async hint.
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let serial = *native.events.lock().unwrap().serials.last().unwrap();
    native.xdg.ack_configure(serial);
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.output_has_foreground_fullscreen(&output));
    assert!(server.output_wants_tearing(&output));

    // Disabling allow_tearing via output config suppresses tearing immediately.
    server
        .configure_outputs(&BTreeMap::from([(
            output_name.clone(),
            ConfiguredOutput {
                vrr: Some(OutputVrr::OnDemand),
                allow_tearing: Some(false),
                ..ConfiguredOutput::default()
            },
        )]))
        .unwrap();
    assert!(!server.output_wants_tearing(&output));

    // Re-enable allow_tearing: committed Async hint still active.
    server
        .configure_outputs(&BTreeMap::from([(
            output_name.clone(),
            ConfiguredOutput {
                vrr: Some(OutputVrr::OnDemand),
                allow_tearing: Some(true),
                ..ConfiguredOutput::default()
            },
        )]))
        .unwrap();
    assert!(server.output_wants_tearing(&output));

    // Destroying wp_tearing_control_v1 reverts to vsync ONLY on the next wl_surface.commit.
    control.destroy();
    client.sync(&mut server);
    assert!(
        server.output_wants_tearing(&output),
        "destroy must be double-buffered until next wl_surface.commit"
    );
    native.surface.commit();
    client.sync(&mut server);
    assert!(!server.output_wants_tearing(&output));

    // After destroy, creating a fresh tearing control on the same surface is allowed again.
    let replacement = manager.get_tearing_control(&native.surface, &client.queue.handle(), ());
    replacement.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.output_wants_tearing(&output));
    replacement.destroy();

    // Withdrawing the global stops advertising it to new clients.
    server.disable_tearing_control();
    let late = TestClient::connect(&mut server);
    assert!(late.probe.tearing.is_none());
}

#[test]
fn duplicate_tearing_control_on_same_surface_raises_protocol_error() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_tearing_control();
    let client = TestClient::connect(&mut server);
    let manager = client.probe.tearing.clone().unwrap();
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let _first = manager.get_tearing_control(&surface, &client.queue.handle(), ());
    let _second = manager.get_tearing_control(&surface, &client.queue.handle(), ());
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = client.queue.prepare_read().unwrap();
    assert!(read.read().is_err());
    let protocol = client
        .connection
        .protocol_error()
        .expect("duplicate wp_tearing_control_v1 must trigger protocol error");
    assert_eq!(protocol.object_interface, "wp_tearing_control_manager_v1");
    assert_eq!(
        protocol.code,
        wp_tearing_control_manager_v1::Error::TearingControlExists as u32
    );
}
