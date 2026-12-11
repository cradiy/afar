use super::super::{layer::Shell, output};
use super::*;
use smithay::output::WeakOutput;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

fn heads(server: &mut WaylandServer) -> (WeakOutput, WeakOutput) {
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (60, 40).into(),
            location: (-60, 10).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
        },
    );
    let first = server.output_identity().unwrap();
    let second = output::additional(
        server,
        "DP-1",
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (120, 80).into(),
            location: (10, 10).into(),
            scale: 2.,
            refresh_millihertz: 144_000,
        },
    );
    (first, second)
}

fn mode(client: &mut TestClient, server: &mut WaylandServer, native: &Native, fullscreen: bool) {
    if fullscreen {
        native.top.set_fullscreen(None);
    } else {
        native.top.unset_fullscreen();
    }
    client.sync(server);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    native.surface.commit();
    client.sync(server);
}

#[test]
fn foreground_fullscreen_suppresses_always_on_top_only_on_its_output() {
    use crate::wayland::{OperationOutcome, WindowOperation};

    let mut server = WaylandServer::new().unwrap();
    let (first, second) = heads(&mut server);
    let mut client = TestClient::connect(&mut server);
    let mut fullscreen = None;
    let red = solid(&client, (10, 8), RED);
    let blue = solid(&client, (60, 40), BLUE);
    let mut pins = Vec::new();
    for (head, location) in [(&first, (-60, 10)), (&second, (10, 10))] {
        server.state.outputs.focus(head);
        let pin = Native::new(&client);
        pin.map(&mut client, &mut server, &red);
        let pin_id = pin.id(&server, &client);
        server.place_window(&pin_id, (location.0 + 4, location.1 + 4).into());
        assert_eq!(
            server.execute_window_operation(&pin_id, WindowOperation::SetAlwaysOnTop(Some(true))),
            Ok(OperationOutcome::Applied),
        );
        pins.push(pin_id);
        let cover = Native::new(&client);
        cover.map(&mut client, &mut server, &blue);
        server.place_window(&cover.id(&server, &client), location.into());
        if head == &first {
            fullscreen = Some(cover);
        }
    }
    let fullscreen = fullscreen.unwrap();
    let fullscreen_id = fullscreen.id(&server, &client);
    let mut left = Canvas::new((60, 40), (-60, 10), 1.);
    let mut right = Canvas::new((120, 80), (10, 10), 2.);
    let left_pixel = 5 * 60 + 5;
    let right_pixel = 10 * 120 + 10;
    assert_eq!(left.render_on(&server, Some(&first)).0[left_pixel], RED);
    assert_eq!(right.render_on(&server, Some(&second)).0[right_pixel], RED);

    mode(&mut client, &mut server, &fullscreen, true);
    assert_eq!(left.render_on(&server, Some(&first)).0[left_pixel], BLUE);
    assert_eq!(right.render_on(&server, Some(&second)).0[right_pixel], RED);
    assert_eq!(
        server.window_under((-55., 15.).into()).unwrap().window,
        fullscreen_id
    );
    assert_eq!(
        server.window_under((15., 15.).into()).unwrap().window,
        pins[1]
    );
    assert!(server.window_always_on_top(&pins[0]));

    mode(&mut client, &mut server, &fullscreen, false);
    assert_eq!(left.render_on(&server, Some(&first)).0[left_pixel], RED);
}

#[test]
fn per_output_fullscreen_and_layers_keep_pixels_input_and_idle_damage_independent_of_focus() {
    let mut server = WaylandServer::new().unwrap();
    let (first, second) = heads(&mut server);
    let mut client = TestClient::connect(&mut server);
    let left = Native::new(&client);
    let red = solid(&client, (60, 40), RED);
    left.map(&mut client, &mut server, &red);
    let left_id = left.id(&server, &client);
    server.place_window(&left_id, (-60, 10).into());
    server.state.outputs.focus(&second);
    let right = Native::new(&client);
    let green = solid(&client, (60, 40), GREEN);
    right.map(&mut client, &mut server, &green);
    let right_id = right.id(&server, &client);
    server.place_window(&right_id, (10, 10).into());
    let mut shell = Shell::new(&mut server);
    let anchor = Anchor::Top | Anchor::Left | Anchor::Right;
    server.state.outputs.focus(&first);
    let left_panel = shell.layer(Layer::Top, (0, 4), anchor, -1, KeyboardInteractivity::None);
    let _blue = left_panel.map(&mut shell, &mut server, (60, 4), BLUE);
    server.state.outputs.focus(&second);
    let right_panel = shell.layer(Layer::Top, (0, 4), anchor, -1, KeyboardInteractivity::None);
    let _yellow = right_panel.map(&mut shell, &mut server, (60, 4), 0xffffff00);
    mode(&mut client, &mut server, &left, true);

    let mut left_canvas = Canvas::new((60, 40), (-60, 10), 1.);
    let mut right_canvas = Canvas::new((120, 80), (10, 10), 2.);
    for focus in [&first, &second] {
        server.state.outputs.focus(focus);
        assert_eq!(left_canvas.render_on(&server, Some(&first)).0, [RED; 2400]);
        let pixels = right_canvas.render_on(&server, Some(&second)).0;
        assert_eq!(pixels[..8 * 120], [0xffffff00; 8 * 120]);
        assert_eq!(pixels[8 * 120..], [GREEN; 72 * 120]);
        assert_eq!(
            server.window_under((-59., 11.).into()).unwrap().window,
            left_id
        );
        assert_eq!(
            server
                .state
                .surface_under((11., 11.).into())
                .unwrap()
                .surface
                .id(),
            shell
                .client
                .server_surface(&server, &right_panel.surface)
                .id()
        );
    }
    mode(&mut client, &mut server, &right, true);
    assert_eq!(
        right_canvas.render_on(&server, Some(&second)).0,
        [GREEN; 9600]
    );
    mode(&mut client, &mut server, &left, false);
    let pixels = left_canvas.render_on(&server, Some(&first)).0;
    assert_eq!(pixels[..4 * 60], [BLUE; 4 * 60]);
    assert_eq!(pixels[4 * 60..], [RED; 36 * 60]);
    assert_eq!(
        right_canvas.render_on(&server, Some(&second)).0,
        [GREEN; 9600]
    );
    assert!(!left_canvas.render_on(&server, Some(&first)).1);
    assert!(!right_canvas.render_on(&server, Some(&second)).1);
}

#[test]
fn per_output_appearance_and_closing_images_survive_rendering_another_head() {
    let mut server = WaylandServer::new().unwrap();
    let (first, second) = heads(&mut server);
    server.set_appearance(Appearance {
        corner_radius: 4,
        focus_width: 2,
        focus_color: [1.; 4],
        ..Appearance::default()
    });
    let mut client = TestClient::connect(&mut server);
    let left = Native::new(&client);
    let red = solid(&client, (20, 20), RED);
    left.map(&mut client, &mut server, &red);
    let left_id = left.id(&server, &client);
    server.place_window(&left_id, (-50, 20).into());
    server
        .arrange_windows(|view| {
            vec![crate::wayland::WindowPlacement::Tiled {
                target: view.window(&left_id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((-50, 20).into(), (20, 20).into()),
            }]
        })
        .unwrap();
    server.state.outputs.focus(&second);
    let right = Native::new(&client);
    let green = solid(&client, (20, 20), GREEN);
    right.map(&mut client, &mut server, &green);
    server.place_window(&right.id(&server, &client), (20, 20).into());
    server.enable_motion();
    server.set_keyboard_focus(Some(&left_id));
    server.state.outputs.focus(&second);
    let mut left_canvas = Canvas::new((60, 40), (-60, 10), 1.);
    let mut right_canvas = Canvas::new((120, 80), (10, 10), 2.);
    let pixels = left_canvas.render_on(&server, Some(&first)).0;
    assert_eq!(pixels[8 * 60 + 20], WHITE);
    assert_eq!(pixels[8 * 60 + 8], BLACK);
    assert_eq!(pixels[20 * 60 + 20], RED);
    let pixels = right_canvas.render_on(&server, Some(&second)).0;
    assert_eq!(pixels[40 * 120 + 40], GREEN);
    assert!(!pixels.contains(&RED));
    client
        .probe
        .system_bell
        .as_ref()
        .unwrap()
        .ring(Some(&left.surface));
    client.sync(&mut server);
    let pulse = left_canvas.render_on(&server, Some(&first)).0;
    assert_ne!(pulse[20 * 60 + 11], RED);
    assert_eq!(
        right_canvas.render_on(&server, Some(&second)).0[40 * 120 + 40],
        GREEN
    );
    server.advance_motion(Instant::now() + Duration::from_secs(1));
    left_canvas.render_on(&server, Some(&first));
    assert!(server.window_under((-49.5, 20.5).into()).is_none());
    assert_eq!(
        server.window_under((-40., 30.).into()).unwrap().window,
        left_id
    );
    left.destroy();
    client.sync(&mut server);
    assert_eq!(
        left_canvas.render_on(&server, Some(&first)).0[20 * 60 + 20],
        RED
    );
    assert_eq!(
        right_canvas.render_on(&server, Some(&second)).0[40 * 120 + 40],
        GREEN
    );
    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    assert_eq!(
        left_canvas.render_on(&server, Some(&first)).0,
        [BLACK; 2400]
    );
    assert!(!left_canvas.render_on(&server, Some(&first)).1);
}

#[test]
fn retiring_one_output_restores_only_its_modes_and_preserves_other_output_visuals() {
    let mut server = WaylandServer::new().unwrap();
    let (first, second) = heads(&mut server);
    let mut client = TestClient::connect(&mut server);
    let left = Native::new(&client);
    let red = solid(&client, (20, 20), RED);
    left.map(&mut client, &mut server, &red);
    let left_id = left.id(&server, &client);
    server.place_window(&left_id, (-50, 20).into());
    server.state.outputs.focus(&second);
    let right = Native::new(&client);
    let green = solid(&client, (20, 20), GREEN);
    right.map(&mut client, &mut server, &green);
    let right_id = right.id(&server, &client);
    server.place_window(&right_id, (20, 20).into());
    mode(&mut client, &mut server, &left, true);
    mode(&mut client, &mut server, &right, true);
    assert_eq!(
        server.window(&left_id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert_eq!(
        server.window(&right_id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    server.enable_motion();
    let closing = Native::new(&client);
    closing.map(&mut client, &mut server, &green);
    let closing_id = closing.id(&server, &client);
    server.place_window(&closing_id, (20, 20).into());
    let mut canvas = Canvas::new((120, 80), (10, 10), 2.);
    canvas.render_on(&server, Some(&second));
    closing.destroy();
    client.sync(&mut server);
    assert_eq!(server.state.closing.len(), 1);
    server.set_keyboard_focus(Some(&right_id));
    client.sync(&mut server);
    let previous = canvas.render_on(&server, Some(&second)).0;
    let configures = right.events.lock().unwrap().serials.len();
    assert!(server.remove_output(&first));
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(second.clone()));
    assert_eq!(server.window(&left_id).unwrap().mode(), WindowMode::Normal);
    assert!(server.window(&left_id).unwrap().output_name().is_none());
    assert_eq!(
        server.window(&right_id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert_eq!(right.events.lock().unwrap().serials.len(), configures);
    assert_eq!(
        server.state.closing.len(),
        1,
        "another head's closing picture survives"
    );
    assert_eq!(canvas.render_on(&server, Some(&second)).0, previous);
    let restore = left.events.lock().unwrap().serials.last().copied().unwrap();
    left.xdg.ack_configure(restore);
    red.attach(&left.surface);
    left.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&left_id).unwrap().location(),
        Some((-50, 20).into())
    );
}

#[test]
fn output_changes_preserve_other_head_visuals_and_replacement_does_not_adopt_orphans() {
    let mut server = WaylandServer::new().unwrap();
    let (first, second) = heads(&mut server);
    let first_configuration = server.output_configuration().unwrap();
    let mut client = TestClient::connect(&mut server);
    let left = Native::new(&client);
    let red = solid(&client, (20, 20), RED);
    left.map(&mut client, &mut server, &red);
    let left_id = left.id(&server, &client);
    server.place_window(&left_id, (-50, 20).into());
    let closing = Native::new(&client);
    closing.map(&mut client, &mut server, &red);
    server.place_window(&closing.id(&server, &client), (-30, 25).into());
    let third = output::additional(
        &mut server,
        "DP-2",
        OutputConfiguration {
            location: (80, 10).into(),
            ..first_configuration
        },
    );
    server.state.outputs.focus(&third);
    let orphan = Native::new(&client);
    orphan.map(&mut client, &mut server, &red);
    let orphan_id = orphan.id(&server, &client);
    server.place_window(&orphan_id, (80, 10).into());
    server.remove_output(&third);
    server.state.outputs.focus(&second);
    server.set_keyboard_focus(Some(&left_id));
    client.sync(&mut server);
    server.state.outputs.focus(&second);
    server.enable_motion();
    let mut canvas = Canvas::new((60, 40), (-60, 10), 1.);
    canvas.render_on(&server, Some(&first));
    closing.destroy();
    client.sync(&mut server);
    server.place_window(&left_id, (-45, 20).into());
    client
        .probe
        .system_bell
        .as_ref()
        .unwrap()
        .ring(Some(&left.surface));
    client.sync(&mut server);
    let previous = canvas.render_on(&server, Some(&first)).0;
    let configures = left.events.lock().unwrap().serials.len();
    let changed = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (180, 120).into(),
        scale: 1.5,
        location: (10, 10).into(),
        refresh_millihertz: 120_000,
    };
    assert!(server.configure_output(&second, changed));
    client.sync(&mut server);
    assert_eq!(server.output_identity(), Some(second.clone()));
    assert_eq!(server.state.closing.len(), 1);
    assert!(server.window(&left_id).unwrap().motion.is_some());
    assert_eq!(left.events.lock().unwrap().serials.len(), configures);
    assert_eq!(canvas.render_on(&server, Some(&first)).0, previous);

    assert!(server.configure_output(
        &first,
        OutputConfiguration {
            refresh_millihertz: 120_000,
            ..first_configuration
        }
    ));
    client.sync(&mut server);
    assert!(
        server.window(&left_id).unwrap().motion.is_some(),
        "a refresh-rate change ended a geometry animation"
    );
    assert_eq!(server.state.closing.len(), 1);
    assert_eq!(canvas.render_on(&server, Some(&first)).0, previous);

    assert!(server.replace_output(&first, OutputDescription::nested(), first_configuration));
    client.sync(&mut server);
    let current = server
        .outputs()
        .find(|(output, _)| output.name() == "afar-nested-0")
        .unwrap()
        .0
        .downgrade();
    assert_ne!(first, current);
    assert_eq!(server.output_identity(), Some(second));
    assert_eq!(server.keyboard_focus(), Some(&left_id));
    assert!(server.window(&orphan_id).unwrap().output_name().is_none());
    assert_eq!(
        server.window(&left_id).unwrap().output_name().as_deref(),
        Some("afar-nested-0")
    );
    assert!(server.window(&left_id).unwrap().motion.is_some());
    assert_eq!(server.state.closing.len(), 1);
    assert_eq!(canvas.render_on(&server, Some(&current)).0, previous);
    assert!(!server.configure_output(&first, first_configuration));
    assert_eq!(canvas.render_on(&server, Some(&current)).0, previous);
}

#[test]
fn focus_output_and_move_window_to_output_route_focus_geometry_and_rendering() {
    let mut server = WaylandServer::new().unwrap();
    let (first, second) = heads(&mut server);
    assert_eq!(server.output_by_name("DP-1"), Some(second.clone()));
    assert_eq!(server.output_by_name("HDMI-9"), None);

    let mut client = TestClient::connect(&mut server);
    let left = Native::new(&client);
    let red = solid(&client, (20, 20), RED);
    left.map(&mut client, &mut server, &red);
    let left_id = left.id(&server, &client);
    server.place_window(&left_id, (-50, 20).into());
    server
        .arrange_windows(|view| {
            vec![crate::wayland::WindowPlacement::Tiled {
                target: view.window(&left_id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((-50, 20).into(), (20, 20).into()),
            }]
        })
        .unwrap();

    server.state.outputs.focus(&second);
    let right = Native::new(&client);
    let green = solid(&client, (20, 20), GREEN);
    right.map(&mut client, &mut server, &green);
    let right_id = right.id(&server, &client);
    server.place_window(&right_id, (20, 20).into());

    // Focusing each output selects it and focuses its topmost window.
    assert!(server.focus_output(&first));
    assert_eq!(server.output_identity(), Some(first.clone()));
    assert_eq!(server.keyboard_focus(), Some(&left_id));

    assert!(server.focus_output(&second));
    assert_eq!(server.output_identity(), Some(second.clone()));
    assert_eq!(server.keyboard_focus(), Some(&right_id));

    // Moving the focused window from `first` onto `second` transfers its output, clears stale tile
    // geometry, clamps its floating coordinates inside `second`'s work area, and selects `second`.
    assert!(server.focus_output(&first));
    assert!(server.move_window_to_output(&left_id, &second));
    assert!(!server.move_window_to_output(&left_id, &second));
    let moved = server.window(&left_id).unwrap();
    assert_eq!(moved.output_name().as_deref(), Some("DP-1"));
    assert!(moved.tiled_geometry().is_none());
    let moved_loc = moved.location().unwrap();
    assert!((10..=50).contains(&moved_loc.x));
    assert!((10..=30).contains(&moved_loc.y));
    assert_eq!(server.output_identity(), Some(second.clone()));

    // Rendering reflects `left` on `second` and leaves `first` empty.
    let mut left_canvas = Canvas::new((60, 40), (-60, 10), 1.);
    let mut right_canvas = Canvas::new((120, 80), (10, 10), 2.);
    assert_eq!(left_canvas.render_on(&server, Some(&first)).0, [BLACK; 2400]);
    assert!(right_canvas.render_on(&server, Some(&second)).0.contains(&RED));

    // Focusing the now-empty `first` output selects it and clears keyboard focus.
    assert!(server.focus_output(&first));
    assert_eq!(server.output_identity(), Some(first));
    assert_eq!(server.keyboard_focus(), None);
}
