use super::*;
use smithay::output::WeakOutput;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

fn heads() -> (WaylandServer, WeakOutput, WeakOutput) {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (80, 40).into(),
            scale: 1.,
            location: (-80, 10).into(),
            refresh_millihertz: 60_000,
        },
    );
    let first = server.output_identity().unwrap();
    let second = super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (120, 80).into(),
            scale: 2.,
            location: (10, 10).into(),
            refresh_millihertz: 144_000,
        },
    );
    (server, first, second)
}

#[test]
fn an_output_plan_uses_its_reserved_area_and_preserves_another_heads_window_and_focus() {
    let (mut server, first, second) = heads();
    let mut client = TestClient::connect(&mut server);
    let (left, _left_image, left_id) = app(&mut client, &mut server, -70);
    server.place_window(&left_id, (-70, 20).into());
    server.state.outputs.focus(&second);
    let (right, _right_image, right_id) = app(&mut client, &mut server, 20);
    server.place_window(&right_id, (20, 20).into());
    let mut shell = super::super::layer::Shell::new(&mut server);
    let panel = shell.layer(
        Layer::Top,
        (0, 4),
        Anchor::Top | Anchor::Left | Anchor::Right,
        4,
        KeyboardInteractivity::None,
    );
    let _panel_image = panel.map(&mut shell, &mut server, (60, 4), 0xff00ff00);
    server.state.outputs.focus(&first);
    server.set_keyboard_focus(Some(&left_id));
    client.sync(&mut server);
    let left_configures = left.events.lock().unwrap().serials.len();
    let scoped = server.layout_view();
    let scoped = scoped.for_output(&second).unwrap();
    assert!(scoped.window(&left_id).is_none());
    let planned = scoped
        .windows()
        .map(|window| window.id().clone())
        .collect::<Vec<_>>();
    assert_eq!(planned.as_slice(), std::slice::from_ref(&right_id));
    server
        .arrange_output_windows(&second, |view| {
            view.windows()
                .map(|window| WindowPlacement::Scrolling {
                    target: window.mapping().unwrap(),
                    geometry: view.work_area().unwrap(),
                    mode_origin: view.output_area().unwrap().loc,
                })
                .collect()
        })
        .unwrap();
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(first));
    assert_eq!(server.keyboard_focus(), Some(&left_id));
    assert_eq!(
        server.window(&left_id).unwrap().location(),
        Some((-70, 20).into())
    );
    assert_eq!(left.events.lock().unwrap().serials.len(), left_configures);
    assert_eq!(
        server.window(&right_id).unwrap().tiled_geometry(),
        Some(Rectangle::new((10, 14).into(), (60, 36).into()))
    );
    assert_eq!(
        server.window(&right_id).unwrap().scrolling_origin(),
        Some((10, 10).into())
    );
    assert_eq!(right.events.lock().unwrap().sizes.last(), Some(&(60, 36)));
    right
        .xdg
        .ack_configure(*right.events.lock().unwrap().serials.last().unwrap());
    let ready = super::super::scene::solid(&client, (60, 36), 0xff0000ff);
    ready.attach(&right.surface);
    right.surface.commit();
    client.sync(&mut server);
    assert!(server.window_pending(&right_id).is_none());
}

#[test]
fn output_membership_rejection_is_atomic_and_a_retired_identity_cannot_plan_its_replacement() {
    let (mut server, first, second) = heads();
    let mut client = TestClient::connect(&mut server);
    let (left, _left_image, left_id) = app(&mut client, &mut server, -70);
    server.place_window(&left_id, (-70, 20).into());
    server.state.outputs.focus(&second);
    let (right, _right_image, right_id) = app(&mut client, &mut server, 20);
    server.place_window(&right_id, (20, 20).into());
    let left_configures = left.events.lock().unwrap().serials.len();
    let right_configures = right.events.lock().unwrap().serials.len();
    let first_placement = WindowPlacement::Tiled {
        target: server.window(&left_id).unwrap().mapping().unwrap(),
        geometry: Rectangle::new((-80, 10).into(), (80, 40).into()),
    };
    let foreign = WindowPlacement::Tiled {
        target: server.window(&right_id).unwrap().mapping().unwrap(),
        geometry: Rectangle::new((-80, 10).into(), (80, 40).into()),
    };
    assert_eq!(
        server.arrange_output_windows(&first, |_| vec![first_placement, foreign]),
        Err(LayoutError::Operation(OperationError::BlockedTarget))
    );
    client.sync(&mut server);
    assert_eq!(left.events.lock().unwrap().serials.len(), left_configures);
    assert_eq!(right.events.lock().unwrap().serials.len(), right_configures);
    assert!(server.window(&left_id).unwrap().tiled_geometry().is_none());
    assert!(server.window(&right_id).unwrap().tiled_geometry().is_none());
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &first)
        .unwrap()
        .1;
    assert!(server.replace_output(&first, OutputDescription::nested(), configuration));
    client.sync(&mut server);
    let called = std::cell::Cell::new(false);
    assert_eq!(
        server.arrange_output_windows(&first, |_| {
            called.set(true);
            Vec::new()
        }),
        Err(LayoutError::Operation(OperationError::NoOutput))
    );
    assert!(!called.get());
    assert!(server.layout_view().for_output(&first).is_none());
    let current = server
        .outputs()
        .find(|(output, _)| output.name() == "afar-nested-0")
        .unwrap()
        .0
        .downgrade();
    server
        .arrange_output_windows(&current, |view| {
            vec![WindowPlacement::Tiled {
                target: view.window(&left_id).unwrap().mapping().unwrap(),
                geometry: view.work_area().unwrap(),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(second));
    assert_eq!(
        server.window(&left_id).unwrap().tiled_geometry(),
        Some(Rectangle::new((-80, 10).into(), (80, 40).into()))
    );
    assert_eq!(right.events.lock().unwrap().serials.len(), right_configures);
}

#[test]
fn an_authenticated_tile_resize_can_only_commit_the_source_outputs_members() {
    use smithay::backend::input::ButtonState;
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
    let (mut server, first, second) = heads();
    let mut client = TestClient::connect(&mut server);
    let (left, _left_image, left_id) = app(&mut client, &mut server, -70);
    server.place_window(&left_id, (-70, 20).into());
    server.state.outputs.focus(&second);
    let (right, _right_image, right_id) = app(&mut client, &mut server, 20);
    server.place_window(&right_id, (20, 20).into());
    for (output, native, id, position) in [
        (&first, &left, &left_id, (-70, 20)),
        (&second, &right, &right_id, (20, 20)),
    ] {
        server
            .arrange_output_windows(output, |view| {
                vec![WindowPlacement::Tiled {
                    target: view.window(id).unwrap().mapping().unwrap(),
                    geometry: Rectangle::new(position.into(), (3, 1).into()),
                }]
            })
            .unwrap();
        client.sync(&mut server);
        native
            .xdg
            .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
        native.surface.commit();
        client.sync(&mut server);
    }
    let (_pointer, _events) = super::super::pointer::bind(&mut client, &mut server);
    server.pointer_motion((-69.5, 20.5).into(), InputTime::now());
    assert!(server.begin_pointer_window_interaction(
        &left_id,
        272,
        InputTime::now(),
        Some(ResizeEdge::BottomRight)
    ));
    server.pointer_motion((-68.5, 21.5).into(), InputTime::now());
    client.sync(&mut server);
    let resize = server.take_window_layout_resize().unwrap();
    let count_left = left.events.lock().unwrap().serials.len();
    let count_right = right.events.lock().unwrap().serials.len();
    let foreign = server.window(&right_id).unwrap().mapping().unwrap();
    assert_eq!(
        server.arrange_layout_resize(&resize, |view| vec![
            WindowPlacement::Tiled {
                target: view.window(&left_id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((-70, 20).into(), (5, 3).into())
            },
            WindowPlacement::Tiled {
                target: foreign,
                geometry: Rectangle::new((20, 20).into(), (5, 3).into())
            },
        ]),
        Err(LayoutError::Operation(OperationError::BlockedTarget))
    );
    client.sync(&mut server);
    assert_eq!(left.events.lock().unwrap().serials.len(), count_left);
    assert_eq!(right.events.lock().unwrap().serials.len(), count_right);
    server
        .arrange_layout_resize(&resize, |view| {
            assert!(view.window(&right_id).is_none());
            vec![WindowPlacement::Tiled {
                target: view.window(&left_id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((-70, 20).into(), (5, 3).into()),
            }]
        })
        .unwrap();
    server.pointer_button(272, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    left.xdg
        .ack_configure(*left.events.lock().unwrap().serials.last().unwrap());
    let ready = super::super::scene::solid(&client, (5, 3), 0xff0000ff);
    ready.attach(&left.surface);
    left.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server
            .window(&left_id)
            .unwrap()
            .tiled_geometry()
            .unwrap()
            .size,
        (5, 3).into()
    );
    assert!(!server.window(&left_id).unwrap().is_resizing());
    assert_eq!(
        server
            .window(&right_id)
            .unwrap()
            .tiled_geometry()
            .unwrap()
            .size,
        (3, 1).into()
    );
    assert_eq!(right.events.lock().unwrap().serials.len(), count_right);
    assert_eq!(server.output_identity(), Some(second));
}
