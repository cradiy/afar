use super::*;
use crate::wayland::{LayoutError, OperationError, WindowPlacement};

#[test]
fn scrolling_pan_preserves_the_grab_and_sizes_and_rejects_a_previous_interaction_on_the_same_mapping()
 {
    let mut server = WaylandServer::new().unwrap();
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (80, 40).into(),
        location: (0, 0).into(),
        scale: 1.,
        refresh_millihertz: 60_000,
    };
    server.publish_output(OutputDescription::nested(), configuration);
    let first_output = server.output_identity().unwrap();
    let second_output = super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            location: (100, 0).into(),
            ..configuration
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (source, _image, id) = placed(&mut client, &mut server);
    let (other_native, _other_image, other) = placed(&mut client, &mut server);
    server.place_window(&other, (30, 10).into());
    let (_pointer, _events) = pointer::bind(&mut client, &mut server);
    let arrange = |server: &mut WaylandServer| {
        server
            .arrange_windows(|view| {
                [&id, &other]
                    .into_iter()
                    .enumerate()
                    .map(|(index, id)| WindowPlacement::Scrolling {
                        target: view.window(id).unwrap().mapping().unwrap(),
                        geometry: Rectangle::new(
                            (10 + index as i32 * 20, 10).into(),
                            (4, 4).into(),
                        ),
                        mode_origin: (10 + index as i32 * 20, 10).into(),
                    })
                    .collect()
            })
            .unwrap();
    };
    arrange(&mut server);
    server.state.outputs.focus(&second_output);
    let (remote, _remote_image, remote_id) = placed(&mut client, &mut server);
    server.place_window(&remote_id, (110, 10).into());
    let (remote_child, _child_image, child_id) = placed(&mut client, &mut server);
    remote_child.top.set_parent(Some(&remote.top));
    client.sync(&mut server);
    server.place_window(&child_id, (111, 11).into());
    server
        .arrange_output_windows(&second_output, |view| {
            vec![WindowPlacement::Scrolling {
                target: view.window(&remote_id).unwrap().mapping().unwrap(),
                geometry: Rectangle::new((110, 10).into(), (4, 4).into()),
                mode_origin: (110, 10).into(),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    let remote_ready = latest(&remote).0;
    let _remote_ready = commit_size(&remote, &mut client, &mut server, remote_ready, 4, 4);
    let remote_configures = remote.events.lock().unwrap().serials.len();
    let child_configures = remote_child.events.lock().unwrap().serials.len();
    server.state.outputs.focus(&first_output);
    client.sync(&mut server);
    let first = latest(&source).0;
    let second = latest(&other_native).0;
    let _source_ready = commit_size(&source, &mut client, &mut server, first, 4, 4);
    let _other_ready = commit_size(&other_native, &mut client, &mut server, second, 4, 4);
    server.set_keyboard_focus(Some(&id));
    motion(&mut server, 11., 11.);
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    motion(&mut server, 14., 16.);
    let sample = server.window_pointer_move().unwrap();
    let position = server.window(&id).unwrap().location();
    client.sync(&mut server);
    server.pan_scrolling_move(&sample, 3).unwrap();
    assert_eq!(server.window(&id).unwrap().location(), position);
    assert_eq!(
        server.window(&id).unwrap().tiled_geometry().unwrap().loc,
        (13, 10).into()
    );
    assert_eq!(
        server.window(&other).unwrap().location(),
        Some((33, 10).into())
    );
    client.sync(&mut server);
    assert_eq!(
        server.window(&remote_id).unwrap().location(),
        Some((110, 10).into())
    );
    assert_eq!(
        server.window(&child_id).unwrap().location(),
        Some((111, 11).into())
    );
    assert_eq!(
        remote.events.lock().unwrap().serials.len(),
        remote_configures
    );
    assert_eq!(
        remote_child.events.lock().unwrap().serials.len(),
        child_configures
    );
    remote.top.set_fullscreen(None);
    client.sync(&mut server);
    assert!(server.window(&remote_id).unwrap().is_changing_mode());
    let remote_configures = remote.events.lock().unwrap().serials.len();
    server.pan_scrolling_move(&sample, 1).unwrap();
    client.sync(&mut server);
    assert_eq!(
        remote.events.lock().unwrap().serials.len(),
        remote_configures
    );
    assert_eq!(
        server.window(&remote_id).unwrap().location(),
        Some((110, 10).into())
    );
    assert!(server.window_pending(&id).is_none());
    assert!(server.window_pending(&other).is_none());
    server.state.cancel_window_interaction(InputTime::now());
    button(&mut server, 0x110, ButtonState::Released);
    arrange(&mut server);
    motion(&mut server, 11., 11.);
    assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
    assert_ne!(server.window_pointer_move().unwrap().serial, sample.serial);
    assert_eq!(
        server.pan_scrolling_move(&sample, 3),
        Err(LayoutError::Operation(OperationError::StaleTarget)),
        "an old move sample authorized translation during a different pointer grab"
    );
    assert_eq!(
        server.window(&other).unwrap().location(),
        Some((30, 10).into())
    );
    let current = server.window_pointer_move().unwrap();
    assert!(server.remove_output(&second_output));
    assert!(server.window_interacting() && server.pointer_grabbed());
    server.pan_scrolling_move(&current, 1).unwrap();
    assert!(!server.remove_output(&second_output));
    assert!(server.window_interacting() && server.pointer_grabbed());
    server.pan_scrolling_move(&current, 2).unwrap();
    server.remove_output(&first_output);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
}
