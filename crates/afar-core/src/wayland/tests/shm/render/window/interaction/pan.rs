use super::*;
use crate::wayland::{LayoutError, OperationError, WindowPlacement};

#[test]
fn scrolling_pan_preserves_the_grab_and_sizes_and_rejects_a_previous_interaction_on_the_same_mapping()
 {
    let mut server = WaylandServer::new().unwrap();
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
    server.remove_output();
    assert!(!server.window_interacting() && !server.pointer_grabbed());
}
