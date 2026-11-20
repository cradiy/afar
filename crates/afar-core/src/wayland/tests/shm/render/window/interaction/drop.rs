use super::*;

#[test]
fn unconsumed_move_drops_cannot_override_new_geometry_or_a_remapped_window() {
    for case in 0..5 {
        let mut server = WaylandServer::new().unwrap();
        let configuration = OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (80, 60).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        };
        server.publish_output(OutputDescription::nested(), configuration);
        let mut client = TestClient::connect(&mut server);
        let (native, buffer, id) = placed(&mut client, &mut server);
        motion(&mut server, 11., 11.);
        assert!(server.begin_pointer_window_interaction(&id, 0x110, InputTime::now(), None));
        motion(&mut server, 25., 1.);
        button(&mut server, 0x110, ButtonState::Released);
        assert!(server.state.move_drop.is_some());
        match case {
            0 => {
                server.place_window(&id, (20, 20).into());
            }
            1 => {
                server.configure_output(
                    &server.output_identity().unwrap(),
                    OutputConfiguration {
                        scale: 1.5,
                        ..configuration
                    },
                );
            }
            2 => {
                server.set_input_active(false);
                server.set_input_active(true);
            }
            3 => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
                native.map(&mut client, &mut server, &buffer);
            }
            4 => {
                server
                    .change_window_mode(&id, crate::wayland::WindowModeAction::SetMaximized(true));
            }
            _ => unreachable!(),
        }
        assert!(server.take_window_move_drop().is_none(), "case {case}");
    }
}
