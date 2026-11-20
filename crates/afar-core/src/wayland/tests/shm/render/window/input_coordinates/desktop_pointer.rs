use super::*;
use smithay::output::WeakOutput;

fn head(server: &mut WaylandServer, name: &str, location: (i32, i32), scale: f64) -> WeakOutput {
    server.publish_output(
        OutputDescription {
            name: name.into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: ((8. * scale) as i32, (4. * scale) as i32).into(),
            location: location.into(),
            scale,
            refresh_millihertz: 60_000,
        },
    );
    server
        .outputs()
        .find(|(output, _)| output.name() == name)
        .unwrap()
        .0
        .downgrade()
}

fn full_window(
    server: &mut WaylandServer,
    location: (i32, i32),
) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let image = client.buffer(8, 4, wl_shm::Format::Xrgb8888);
    native.map(&mut client, server, &image);
    let id = native.id(server, &client);
    assert!(server.place_window(&id, location.into()));
    (client, native, image, id)
}

#[test]
fn physical_motion_crosses_translated_scaled_heads_without_changing_keyboard_or_operation_focus() {
    let mut server = WaylandServer::new().unwrap();
    let first = head(&mut server, "DP-1", (-8, -4), 1.5);
    let (mut left, left_native, _left_image, left_id) = full_window(&mut server, (-8, -4));
    let second = head(&mut server, "DP-2", (0, -4), 2.);
    server.select_output(&second);
    let (mut right, right_native, _right_image, right_id) = full_window(&mut server, (0, -4));
    let (_left_pointer, left_events) = pointer::bind(&mut left, &mut server);
    let (_right_pointer, right_events) = pointer::bind(&mut right, &mut server);
    server.set_keyboard_focus(Some(&left_id));
    server.physical_pointer_motion((-0.5, -3.).into(), InputTime::now());
    server.physical_pointer_motion((0.5, -3.).into(), InputTime::now());
    left.sync(&mut server);
    right.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((0.5, -3.).into()));
    assert_eq!(
        server.pointer_focus(),
        Some(right.server_surface(&server, &right_native.surface).id())
    );
    assert!(
        pointer::take(&left_events)
            .iter()
            .any(|event| matches!(event, pointer::Event::Leave(_)))
    );
    assert!(
        pointer::take(&right_events).iter().any(
            |event| matches!(event, pointer::Event::Enter(_, x, y, _) if *x == 0.5 && *y == 1.)
        )
    );
    assert_eq!(server.keyboard_focus(), Some(&left_id));
    assert_eq!(server.output_identity(), Some(first));
    server.set_keyboard_focus(Some(&right_id));
    server.physical_pointer_motion((-0.5, -3.).into(), InputTime::now());
    assert_eq!(
        server.pointer_focus(),
        Some(left.server_surface(&server, &left_native.surface).id())
    );
    assert_eq!(server.output_identity(), Some(second));
    server.refresh_physical_pointer(InputTime::now());
    assert_eq!(server.cursor_position(), Some((-0.5, -3.).into()));
}

#[test]
fn physical_motion_projects_holes_and_outer_edges_onto_visible_client_coordinates() {
    let mut server = WaylandServer::new().unwrap();
    let first = head(&mut server, "DP-1", (0, 0), 1.5);
    let (mut left, left_native, _left_image, left_id) = full_window(&mut server, (0, 0));
    let second = head(&mut server, "DP-2", (12, 6), 2.);
    server.select_output(&second);
    let (mut right, right_native, _right_image, _) = full_window(&mut server, (12, 6));
    let (_left_pointer, left_events) = pointer::bind(&mut left, &mut server);
    let (_right_pointer, right_events) = pointer::bind(&mut right, &mut server);
    server.set_keyboard_focus(Some(&left_id));
    for (request, expected, on_right) in [
        ((11., 5.), (12., 6.), true),
        ((9., 3.), (8. - 1. / 256., 3.), false),
        ((1000., 1000.), (20. - 1. / 256., 10. - 1. / 256.), true),
        ((-1000., -1000.), (0., 0.), false),
    ] {
        server.physical_pointer_motion(request.into(), InputTime::now());
        left.sync(&mut server);
        right.sync(&mut server);
        assert_eq!(server.cursor_position(), Some(expected.into()));
        let expected_surface = if on_right {
            right.server_surface(&server, &right_native.surface)
        } else {
            left.server_surface(&server, &left_native.surface)
        };
        assert_eq!(server.pointer_focus(), Some(expected_surface.id()));
        let delivered = if on_right {
            pointer::take(&right_events)
        } else {
            pointer::take(&left_events)
        };
        assert!(delivered.iter().any(|event| matches!(event, pointer::Event::Enter(_, x, y, _) | pointer::Event::Motion(x, y) if *x >= 0. && *x < 8. && *y >= 0. && *y < 4.)));
        assert_eq!(server.output_identity(), Some(first.clone()));
    }
}

#[test]
fn retiring_the_pointer_head_recovers_an_idle_cursor_and_preserves_another_heads_held_release() {
    for held in [false, true] {
        let mut server = WaylandServer::new().unwrap();
        let first = head(&mut server, "DP-1", (0, 0), 1.);
        let (mut left, _left_native, _left_image, left_id) = full_window(&mut server, (0, 0));
        let second = head(&mut server, "DP-2", (8, 0), 1.);
        server.select_output(&second);
        let (mut right, _right_native, _right_image, _) = full_window(&mut server, (8, 0));
        let (_left_pointer, left_events) = pointer::bind(&mut left, &mut server);
        let (_right_pointer, right_events) = pointer::bind(&mut right, &mut server);
        server.set_keyboard_focus(Some(&left_id));
        server.physical_pointer_motion((2., 1.).into(), InputTime::now());
        if held {
            server.pointer_button(272, ButtonState::Pressed, InputTime::now());
        }
        server.physical_pointer_motion((10., 1.).into(), InputTime::now());
        assert!(server.remove_output(&second));
        if held {
            assert_eq!(server.cursor_position(), Some((10., 1.).into()));
            server.pointer_button(272, ButtonState::Released, InputTime::now());
        }
        left.sync(&mut server);
        right.sync(&mut server);
        assert_eq!(server.cursor_position(), Some((8. - 1. / 256., 1.).into()));
        assert_eq!(server.output_identity(), Some(first));
        let events = pointer::take(&left_events);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    pointer::Event::Button(272, wl_pointer::ButtonState::Released, _)
                ))
                .count(),
            usize::from(held)
        );
        assert!(
            pointer::take(&right_events)
                .iter()
                .all(|event| !matches!(event, pointer::Event::Button(..)))
        );
        assert!(!server.pointer_grabbed());
    }
}

#[test]
fn pending_geometry_correction_does_not_pull_a_released_cursor_back_from_another_live_head() {
    let mut server = WaylandServer::new().unwrap();
    let first = head(&mut server, "DP-1", (0, 0), 1.);
    let (mut left, _left_native, _left_image, left_id) = full_window(&mut server, (0, 0));
    let second = head(&mut server, "DP-2", (8, 0), 1.);
    server.select_output(&second);
    let (mut right, right_native, _right_image, _) = full_window(&mut server, (8, 0));
    let (_left_pointer, left_events) = pointer::bind(&mut left, &mut server);
    let (_right_pointer, right_events) = pointer::bind(&mut right, &mut server);
    server.set_keyboard_focus(Some(&left_id));
    server.physical_pointer_motion((2., 1.).into(), InputTime::now());
    server.pointer_button(272, ButtonState::Pressed, InputTime::now());
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &first)
        .unwrap()
        .1;
    server.configure_output(
        &first,
        OutputConfiguration {
            location: (100, 0).into(),
            ..configuration
        },
    );
    server.physical_pointer_motion((10., 1.).into(), InputTime::now());
    server.pointer_button(272, ButtonState::Released, InputTime::now());
    left.sync(&mut server);
    right.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((10., 1.).into()));
    assert_eq!(
        server.pointer_focus(),
        Some(right.server_surface(&server, &right_native.surface).id())
    );
    let delivered = pointer::take(&left_events);
    let release = delivered
        .iter()
        .position(|event| {
            matches!(
                event,
                pointer::Event::Button(272, wl_pointer::ButtonState::Released, _)
            )
        })
        .unwrap();
    let leave = delivered
        .iter()
        .position(|event| matches!(event, pointer::Event::Leave(_)))
        .unwrap();
    assert!(release < leave);
    assert!(
        pointer::take(&right_events)
            .iter()
            .any(|event| matches!(event, pointer::Event::Enter(..)))
    );
    assert_eq!(server.output_identity(), Some(first));
}
