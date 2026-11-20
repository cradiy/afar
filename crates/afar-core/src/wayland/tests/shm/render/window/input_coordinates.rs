use super::*;
use smithay::backend::input::{ButtonState, InputTime};
use wayland_client::protocol::wl_pointer;

mod desktop_pointer;
mod multi_output;

fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (12, 6).into(),
        scale: 1.5,
        location: (-16, -8).into(),
        refresh_millihertz: 60_000,
    }
}
fn app(
    server: &mut WaylandServer,
    position: (i32, i32),
) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut client, server, &buffer);
    let id = native.id(server, &client);
    server.place_window(&id, position.into());
    (client, native, buffer, id)
}
fn server(config: OutputConfiguration) -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.state.set_touch_available(true);
    server.publish_output(OutputDescription::nested(), config);
    server
}

#[test]
fn absolute_device_edges_hit_visible_surfaces_at_translated_fractional_output_bounds() {
    let config = configuration();
    let mut server = server(config);
    let (mut visible, native, _image, _) = app(&mut server, (-10, -6));
    let (mut hidden, _hidden, _hi, _) = app(&mut server, (-8, -4));
    let (_visible, touches) = touch::bind(&mut visible, &mut server);
    let (_hidden, hidden_touches) = touch::bind(&mut hidden, &mut server);
    let (_pointer, pointer_events) = pointer::bind(&mut visible, &mut server);
    let point = config.absolute_location((12., 6.).into());
    server.pointer_motion(point, InputTime::now());
    server
        .state
        .touch_down(Some(0).into(), point, InputTime::now());
    server.state.touch_frame();
    visible.sync(&mut server);
    hidden.sync(&mut server);
    assert!(
        touch::take(&hidden_touches).is_empty(),
        "physical edge input reached an invisible surface"
    );
    let id = native.surface.id().protocol_id();
    assert!(
        matches!(touch::take(&touches).as_slice(), [touch::Event::Down(s, 0, x, y, _), touch::Event::Frame] if *s == id && *x >= 0. && *x < 2. && *y >= 0. && *y < 2.)
    );
    assert!(pointer::take(&pointer_events).iter().any(|event| matches!(event, pointer::Event::Enter(s, x, y, _) if *s == id && *x >= 0. && *x < 2. && *y >= 0. && *y < 2.)));
}

#[test]
fn rotated_and_reflected_outputs_route_absolute_input_to_the_visible_window() {
    use smithay::utils::Transform;

    let mut config = configuration();
    config.transform = Transform::_90;
    let mut server = server(config);
    let (mut rotated, rotated_window, _image, _) = app(&mut server, (-14, -6));
    let (mut reflected, reflected_window, _other_image, _) = app(&mut server, (-16, -6));
    let (_pointer, rotated_events) = pointer::bind(&mut rotated, &mut server);
    let (_other_pointer, reflected_events) = pointer::bind(&mut reflected, &mut server);
    let raw = (4.5, 1.5).into();
    server.pointer_motion(config.absolute_location(raw), InputTime::now());
    rotated.sync(&mut server);
    assert!(pointer::take(&rotated_events).iter().any(|event| {
        matches!(event, pointer::Event::Enter(id, 1., 1., _) if *id == rotated_window.surface.id().protocol_id())
    }));

    config.transform = Transform::Flipped90;
    assert!(server.configure_output(&server.output_identity().unwrap(), config));
    server.pointer_motion(config.absolute_location(raw), InputTime::now());
    reflected.sync(&mut server);
    assert!(pointer::take(&reflected_events).iter().any(|event| {
        matches!(event, pointer::Event::Enter(id, 1., 1., _) if *id == reflected_window.surface.id().protocol_id())
    }));
}

#[test]
fn spatial_output_changes_cancel_touch_but_refresh_and_equivalent_replacement_keep_the_sequence() {
    for (kind, replacement) in
        (0..3).flat_map(|kind| [false, true].map(|replacement| (kind, replacement)))
    {
        let mut config = configuration();
        let mut server = server(config);
        let (mut client, native, _image, id) = app(&mut server, (-16, -8));
        let (_touch, events) = touch::bind(&mut client, &mut server);
        server
            .state
            .touch_down(Some(0).into(), (-15., -7.).into(), InputTime::now());
        server.state.touch_frame();
        client.sync(&mut server);
        touch::take(&events);
        config.refresh_millihertz = 120_000;
        server.configure_output(&server.output_identity().unwrap(), config);
        server.replace_output(
            &server.output_identity().unwrap(),
            OutputDescription::nested(),
            config,
        );
        client.sync(&mut server);
        assert!(touch::take(&events).is_empty());
        server
            .state
            .touch_motion(Some(0).into(), (-15.5, -7.5).into(), InputTime::now());
        server.state.touch_frame();
        client.sync(&mut server);
        assert_eq!(
            touch::take(&events),
            [touch::Event::Motion(0, 0.5, 0.5), touch::Event::Frame]
        );
        match kind {
            0 => config.size = (24, 12).into(),
            1 => config.scale = 3.,
            2 => config.location = (10, 20).into(),
            _ => unreachable!(),
        }
        if replacement {
            server.replace_output(
                &server.output_identity().unwrap(),
                OutputDescription::nested(),
                config,
            );
        } else {
            server.configure_output(&server.output_identity().unwrap(), config);
        }
        client.sync(&mut server);
        assert_eq!(touch::take(&events), [touch::Event::Cancel]);
        server
            .state
            .touch_motion(Some(0).into(), (11., 21.).into(), InputTime::now());
        touch::up(&mut server, 0);
        server.state.touch_frame();
        client.sync(&mut server);
        assert!(touch::take(&events).is_empty());
        server.place_window(&id, config.location);
        let point = server
            .output_configuration()
            .unwrap()
            .absolute_location((config.scale, config.scale).into());
        server
            .state
            .touch_down(Some(1).into(), point, InputTime::now());
        server.state.touch_frame();
        client.sync(&mut server);
        assert!(
            matches!(touch::take(&events).as_slice(), [touch::Event::Down(surface, 1, 1., 1., _), touch::Event::Frame] if *surface == native.surface.id().protocol_id())
        );
    }
}

#[test]
fn a_changed_output_clamps_idle_pointer_focus_but_preserves_a_held_clients_release() {
    for held in [false, true] {
        let mut config = configuration();
        let mut server = server(config);
        let (mut old, _native, _image, _) = app(&mut server, (-10, -6));
        let (mut next, next_native, _image2, _) = app(&mut server, (100, 200));
        let (_old_pointer, old_events) = pointer::bind(&mut old, &mut server);
        let (_next_pointer, next_events) = pointer::bind(&mut next, &mut server);
        server.physical_pointer_motion((-9., -5.).into(), InputTime::now());
        if held {
            server.pointer_button(272, ButtonState::Pressed, InputTime::now());
        }
        old.sync(&mut server);
        pointer::take(&old_events);
        let mut idle = crate::wayland::tests::idle::Observer::new(&mut server);
        let _watch = idle.watch(0, true, 0, 0);
        idle.sync(&mut server);
        idle.take();
        config.location = (100, 200).into();
        server.configure_output(&server.output_identity().unwrap(), config);
        idle.sync(&mut server);
        assert!(
            idle.take().is_empty(),
            "output mapping must not reset physical input-idle"
        );
        if held {
            assert_eq!(server.cursor_position(), Some((-9., -5.).into()));
            server.pointer_button(272, ButtonState::Released, InputTime::now());
        }
        old.sync(&mut server);
        next.sync(&mut server);
        assert_eq!(server.cursor_position(), Some((100., 200.).into()));
        assert_eq!(
            server.pointer_focus(),
            Some(next.server_surface(&server, &next_native.surface).id())
        );
        if held {
            let events = pointer::take(&old_events);
            let release = events
                .iter()
                .position(|event| {
                    matches!(
                        event,
                        pointer::Event::Button(_, wl_pointer::ButtonState::Released, _)
                    )
                })
                .unwrap();
            let leave = events
                .iter()
                .position(|event| matches!(event, pointer::Event::Leave(_)))
                .unwrap();
            assert!(release < leave);
        }
        assert!(
            pointer::take(&next_events)
                .iter()
                .all(|event| !matches!(event, pointer::Event::Button(..)))
        );
    }
}

#[test]
fn spatial_output_changes_finish_touch_window_capture_without_reusing_its_geometry() {
    for resize in [false, true] {
        let mut config = configuration();
        let mut server = server(config);
        let (mut client, native, _image, id) = app(&mut server, (-16, -8));
        let (_touch, events) = touch::bind(&mut client, &mut server);
        server
            .state
            .touch_down(Some(0).into(), (-15., -7.).into(), InputTime::now());
        server.state.touch_frame();
        client.sync(&mut server);
        let serial = touch::take(&events)
            .into_iter()
            .find_map(|event| match event {
                touch::Event::Down(_, _, _, _, serial) => Some(serial),
                _ => None,
            })
            .unwrap();
        if resize {
            native.top.resize(
                client.probe.seat.as_ref().unwrap(),
                serial,
                xdg_toplevel::ResizeEdge::BottomRight,
            );
        } else {
            native
                .top
                ._move(client.probe.seat.as_ref().unwrap(), serial);
        }
        client.sync(&mut server);
        assert!(server.window_interacting());
        touch::take(&events);
        config.scale = 2.;
        server.configure_output(&server.output_identity().unwrap(), config);
        client.sync(&mut server);
        assert!(!server.window_interacting());
        if resize {
            let serial = *native.events.lock().unwrap().serials.last().unwrap();
            native.xdg.ack_configure(serial);
            native.surface.commit();
            client.sync(&mut server);
            assert!(!server.window(&id).unwrap().is_resizing());
        }
        let position = server.window(&id).unwrap().location();
        server
            .state
            .touch_motion(Some(0).into(), (-12., -4.).into(), InputTime::now());
        touch::up(&mut server, 0);
        server.state.touch_frame();
        client.sync(&mut server);
        assert_eq!(server.window(&id).unwrap().location(), position);
        assert!(touch::take(&events).is_empty());
        assert_eq!(server.cursor_position(), None);
    }
}

#[test]
fn nonintegral_output_edges_agree_with_the_last_rendered_pixel_and_client_coordinates() {
    let mut config = configuration();
    config.size = (13, 7).into();
    let mut server = server(config);
    let (mut visible, native, image, _) = app(&mut server, (-9, -5));
    write_pixels(&image.file, 0, &[0xffff0000; 4]);
    image.attach(&native.surface);
    native.surface.commit();
    visible.sync(&mut server);
    let (mut hidden, _other, _image2, _) = app(&mut server, (-7, -3));
    let (_touch, events) = touch::bind(&mut visible, &mut server);
    let (_hidden_touch, hidden_events) = touch::bind(&mut hidden, &mut server);
    let point = config.absolute_location((13., 7.).into());
    server
        .state
        .touch_down(Some(0).into(), point, InputTime::now());
    server.state.touch_frame();
    visible.sync(&mut server);
    hidden.sync(&mut server);
    assert!(touch::take(&hidden_events).is_empty());
    assert!(
        matches!(touch::take(&events).as_slice(), [touch::Event::Down(surface, 0, x, y, _), touch::Event::Frame] if *surface == native.surface.id().protocol_id() && *x >= 0. && *x < 5. / 3. && *y >= 0. && *y < 5. / 3.)
    );
    assert!(config.bounds().contains(point));
    let mut canvas = scene::Canvas::new((13, 7), (-16, -8), 1.5);
    let (actual, _) = canvas.draw(&server);
    assert_eq!(*actual.last().unwrap(), 0xffff0000);
}
