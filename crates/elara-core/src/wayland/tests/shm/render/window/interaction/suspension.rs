use super::*;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;

#[test]
fn seat_suspension_cancels_pointer_moves_and_resizes_instead_of_completing_them() {
    for edges in [None, Some(ResizeEdge::TopLeft)] {
        let mut server = WaylandServer::new().unwrap();
        let mut client = TestClient::connect(&mut server);
        let (native, _image, id) = placed(&mut client, &mut server);
        let (_pointer, events) = pointer::bind(&mut client, &mut server);
        server.set_keyboard_focus(Some(&id));
        motion(&mut server, 11., 11.);
        assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), edges));
        client.sync(&mut server);
        if edges.is_some() {
            native.xdg.ack_configure(latest(&native).0);
            client.sync(&mut server);
        }
        motion(&mut server, 8., 9.);
        client.sync(&mut server);
        let pending = latest(&native).0;
        server.set_input_active(false);
        client.sync(&mut server);
        assert!(!server.window_interacting());
        assert!(!server.pointer_grabbed());
        assert!(server.take_window_move_drop().is_none());
        assert!(server.keyboard_focus().is_none());
        assert!(server.pointer_focus().is_none());
        let _late;
        let _restored;
        if edges.is_some() {
            let (final_serial, size, resizing) = latest(&native);
            assert_eq!(size, (4, 4));
            assert!(!resizing);
            _late = commit_size(&native, &mut client, &mut server, pending, 7, 6);
            assert!(server.window(&id).unwrap().is_resizing());
            _restored = commit_size(&native, &mut client, &mut server, final_serial, 4, 4);
            assert!(!server.window(&id).unwrap().is_resizing());
        }
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((10, 10).into())
        );
        server.set_input_active(true);
        server.set_keyboard_focus(Some(&id));
        motion(&mut server, 11., 11.);
        client.sync(&mut server);
        pointer::take(&events);
        button(&mut server, 0x110, ButtonState::Released);
        client.sync(&mut server);
        assert!(pointer::buttons(&pointer::take(&events)).is_empty());
        assert!(server.take_window_move_drop().is_none());
        assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
        motion(&mut server, 15., 16.);
        button(&mut server, 0x110, ButtonState::Released);
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((14, 15).into())
        );
        assert_eq!(server.take_window_move_drop().unwrap().window, id);
    }
}
