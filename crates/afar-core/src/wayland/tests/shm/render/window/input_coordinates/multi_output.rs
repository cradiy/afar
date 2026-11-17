use super::*;

#[test]
fn configuring_or_replacing_another_output_preserves_touch_delivery_and_window_grabs() {
    for replacement in [false, true] {
        for operation in [false, true] {
            let mut server = server(configuration());
            let first = server.output_identity().unwrap();
            let (mut client, native, _image, id) = app(&mut server, (-16, -8));
            let second_configuration = OutputConfiguration {
                location: (10, 20).into(),
                ..configuration()
            };
            let second =
                super::super::output::additional(&mut server, "DP-1", second_configuration);
            let (_touch, events) = touch::bind(&mut client, &mut server);
            touch::down(&mut server, 0, -15., -7.);
            server.state.touch_frame();
            client.sync(&mut server);
            if operation {
                let serial = touch::take(&events)
                    .into_iter()
                    .find_map(|event| match event {
                        touch::Event::Down(_, _, _, _, serial) => Some(serial),
                        _ => None,
                    })
                    .unwrap();
                native
                    .top
                    ._move(client.probe.seat.as_ref().unwrap(), serial);
                client.sync(&mut server);
                assert!(server.window_interacting());
            }
            touch::take(&events);
            let changed = OutputConfiguration {
                scale: 2.,
                size: (24, 12).into(),
                ..second_configuration
            };
            if replacement {
                assert!(server.replace_output(
                    &second,
                    OutputDescription {
                        name: "DP-1".into(),
                        ..OutputDescription::nested()
                    },
                    changed
                ));
            } else {
                assert!(server.configure_output(&second, changed));
            }
            client.sync(&mut server);
            assert_eq!(server.output_identity(), Some(first));
            assert!(touch::take(&events).is_empty());
            server
                .state
                .touch_motion(Some(0).into(), (-15.5, -7.5).into(), InputTime::now());
            server.state.touch_frame();
            client.sync(&mut server);
            if operation {
                assert!(server.window_interacting());
                assert_ne!(
                    server.window(&id).unwrap().location(),
                    Some((-16, -8).into())
                );
            } else {
                assert_eq!(
                    touch::take(&events),
                    [touch::Event::Motion(0, 0.5, 0.5), touch::Event::Frame]
                );
            }
            touch::up(&mut server, 0);
            client.sync(&mut server);
            assert!(!server.window_interacting());
        }
    }
}

#[test]
fn changed_pointer_bounds_follow_the_target_output_across_focus_and_instance_changes() {
    for replacement in [false, true] {
        for held in [false, true] {
            let mut server = server(configuration());
            let first = server.output_identity().unwrap();
            let second_configuration = OutputConfiguration {
                location: (10, 20).into(),
                ..configuration()
            };
            let second =
                super::super::output::additional(&mut server, "DP-1", second_configuration);
            server.state.outputs.focus(&second);
            let (mut old, _old_native, _old_image, _) = app(&mut server, (10, 20));
            let (mut next, next_native, _next_image, _) = app(&mut server, (100, 200));
            let (_old_pointer, old_events) = pointer::bind(&mut old, &mut server);
            let (_next_pointer, next_events) = pointer::bind(&mut next, &mut server);
            server.physical_pointer_motion((11., 21.).into(), InputTime::now());
            if held {
                server.pointer_button(272, ButtonState::Pressed, InputTime::now());
            }
            old.sync(&mut server);
            pointer::take(&old_events);
            server.state.outputs.focus(&first);
            let changed = OutputConfiguration {
                location: (100, 200).into(),
                ..second_configuration
            };
            if replacement {
                server.replace_output(
                    &second,
                    OutputDescription {
                        name: "DP-1".into(),
                        ..OutputDescription::nested()
                    },
                    changed,
                );
            } else {
                server.configure_output(&second, changed);
            }
            if held {
                assert_eq!(server.cursor_position(), Some((11., 21.).into()));
                server.pointer_button(272, ButtonState::Released, InputTime::now());
            }
            old.sync(&mut server);
            next.sync(&mut server);
            assert_eq!(server.output_identity(), Some(first));
            assert_eq!(server.cursor_position(), Some((100., 200.).into()));
            assert_eq!(
                server.pointer_focus(),
                Some(next.server_surface(&server, &next_native.surface).id())
            );
            let departed = pointer::take(&old_events);
            if held {
                let release = departed
                    .iter()
                    .position(|event| {
                        matches!(
                            event,
                            pointer::Event::Button(_, wl_pointer::ButtonState::Released, _)
                        )
                    })
                    .unwrap();
                let leave = departed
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
            if replacement {
                assert!(!server.configure_output(&second, second_configuration));
                assert!(!server.replace_output(
                    &second,
                    OutputDescription::nested(),
                    second_configuration
                ));
                assert_eq!(server.cursor_position(), Some((100., 200.).into()));
            }
        }
    }
}

#[test]
fn another_heads_layer_reservation_and_geometry_changes_do_not_discard_a_completed_move() {
    use super::super::layer::Shell;
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };
    let mut server = server(configuration());
    let first = server.output_identity().unwrap();
    let (mut client, _native, _image, id) = app(&mut server, (-16, -8));
    let second_configuration = OutputConfiguration {
        location: (10, 20).into(),
        ..configuration()
    };
    let second = super::super::output::additional(&mut server, "DP-1", second_configuration);
    server.state.outputs.focus(&second);
    let mut shell = Shell::new(&mut server);
    let panel = shell.layer(
        Layer::Top,
        (0, 1),
        Anchor::Top | Anchor::Left | Anchor::Right,
        1,
        KeyboardInteractivity::None,
    );
    let _panel_image = panel.map(&mut shell, &mut server, (8, 1), 0xff00ff00);
    server.state.outputs.focus(&first);
    server.physical_pointer_motion((-15., -7.).into(), InputTime::now());
    assert!(server.begin_pointer_window_interaction(&id, 272, InputTime::now(), None));
    server.physical_pointer_motion((-14.5, -6.5).into(), InputTime::now());
    server.pointer_button(272, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    panel.role.set_exclusive_zone(2);
    panel.surface.commit();
    shell.client.sync(&mut server);
    let changed = OutputConfiguration {
        size: (24, 12).into(),
        scale: 2.,
        ..second_configuration
    };
    server.configure_output(&second, changed);
    server.replace_output(
        &second,
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        changed,
    );
    let drop = server
        .take_window_move_drop()
        .expect("another output discarded the policy's pending move result");
    assert_eq!(drop.window, id);
    assert_eq!(drop.location, (-14.5, -6.5).into());
    assert_eq!(server.output_identity(), Some(first));
}
