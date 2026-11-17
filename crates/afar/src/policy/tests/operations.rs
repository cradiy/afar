use super::*;
use afar_core::wayland::{
    OperationError as Error, OperationOutcome as Outcome, WindowModeAction, WindowOperation as Op,
};

#[test]
fn owner_operations_preserve_the_dragged_window_while_operating_on_another_window() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let dragged = client.window(&mut server, (100, 80));
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&dragged.id, (20, 20).into());
    server.place_window(&other.id, (300, 200).into());
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((40., 40.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    assert_eq!(
        server.execute_window_operation(&dragged.id, Op::Move((20, 20).into())),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(
        server.execute_window_operation(&dragged.id, Op::Resize((0, 0).into())),
        Ok(Outcome::Unchanged)
    );
    for operation in [
        Op::Move((50, 50).into()),
        Op::Resize((10, 10).into()),
        Op::SetMode(WindowModeAction::ToggleMaximize),
        Op::SetMinimized(true),
    ] {
        assert_eq!(
            server.execute_window_operation(&dragged.id, operation),
            Err(Error::Busy)
        );
    }
    assert_eq!(
        server.execute_window_operation(&other.id, Op::Focus),
        Err(Error::Busy)
    );
    assert_eq!(
        server.execute_window_operation(&other.id, Op::Move((320, 220).into())),
        Ok(Outcome::Applied)
    );
    assert_eq!(
        server.execute_window_operation(&other.id, Op::Resize((20, 10).into())),
        Ok(Outcome::Accepted)
    );
    client.sync(&mut server);
    client.commit(&mut server, &other.surface, (120, 90));
    assert_eq!(
        server
            .execute_window_operation(&other.id, Op::SetMode(WindowModeAction::SetMaximized(true))),
        Ok(Outcome::Accepted)
    );
    client.sync(&mut server);
    client.commit(&mut server, &other.surface, (800, 600));
    assert_eq!(
        server.window(&other.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(server.keyboard_focus(), Some(&dragged.id));
    server.pointer_motion((60., 50.).into(), InputTime::now());
    assert_eq!(
        server.window(&dragged.id).unwrap().location(),
        Some((40, 30).into())
    );
    assert!(server.window_interacting());
    assert_eq!(
        server.execute_window_operation(&other.id, Op::Close),
        Ok(Outcome::Accepted)
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    client.sync(&mut server);
    assert!(!server.window_interacting());
    assert_eq!(client.probe.closed, 1);
    assert!(
        client.probe.buttons.is_empty(),
        "owner drag leaked a button edge"
    );
}

#[test]
fn operation_outcomes_distinguish_committed_changes_coalesced_requests_and_stale_targets() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Focus),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Move((20, 30).into())),
        Ok(Outcome::Applied)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Move((20, 30).into())),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Resize((0, 0).into())),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Resize((10, 10).into())),
        Ok(Outcome::Accepted)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Resize((20, 10).into())),
        Ok(Outcome::Accepted)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Move((30, 40).into())),
        Err(Error::Busy)
    );
    assert_eq!(
        server.window(&window.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (110, 90));
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (130, 100));
    assert_eq!(
        server.execute_window_operation(&window.id, Op::SetMode(WindowModeAction::ToggleMaximize)),
        Ok(Outcome::Accepted)
    );
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (800, 600));
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Move((0, 0).into())),
        Err(Error::Unsupported)
    );
    assert_eq!(
        server.execute_window_operation(
            &window.id,
            Op::SetMode(WindowModeAction::SetMaximized(true))
        ),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::SetMinimized(true)),
        Ok(Outcome::Applied)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::SetMinimized(true)),
        Ok(Outcome::Unchanged)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Focus),
        Ok(Outcome::Applied)
    );
    assert!(!server.window(&window.id).unwrap().is_minimized());
    window.surface.attach(None, 0, 0);
    window.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Close),
        Err(Error::StaleTarget)
    );
}

#[test]
fn seat_inactivity_does_not_block_operations_that_do_not_require_input_authority() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.set_input_active(false);
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Focus),
        Err(Error::Inactive)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::SetMinimized(true)),
        Err(Error::Inactive)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Move((20, 30).into())),
        Ok(Outcome::Applied)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Resize((20, 10).into())),
        Ok(Outcome::Accepted)
    );
    assert_eq!(
        server.execute_window_operation(&window.id, Op::Close),
        Ok(Outcome::Accepted)
    );
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 1);
    assert_eq!(client.probe.sizes.last(), Some(&(120, 90)));
    assert!(!server.input_active());
    server.remove_output(&server.output_identity().unwrap());
    assert_eq!(
        server
            .execute_window_operation(&window.id, Op::SetMode(WindowModeAction::ToggleFullscreen)),
        Err(Error::NoOutput)
    );
}

#[test]
fn an_implicit_client_pointer_grab_blocks_its_window_without_blocking_another_window() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let grabbed = client.window(&mut server, (100, 80));
    let other = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&grabbed.id, (20, 20).into());
    server.place_window(&other.id, (300, 200).into());
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((40., 40.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    assert!(server.pointer_grabbed());
    assert!(!server.window_interacting());
    assert_eq!(
        server.execute_window_operation(&grabbed.id, Op::Resize((10, 10).into())),
        Err(Error::Busy)
    );
    assert_eq!(
        server.execute_window_operation(&grabbed.id, Op::Move((30, 30).into())),
        Err(Error::Busy)
    );
    assert_eq!(
        server.execute_window_operation(&other.id, Op::Move((330, 230).into())),
        Ok(Outcome::Applied)
    );
    assert_eq!(
        server.execute_window_operation(&other.id, Op::Resize((10, 10).into())),
        Ok(Outcome::Accepted)
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert_eq!(
        client.probe.buttons,
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released),
        ]
    );
    assert_eq!(
        server.execute_window_operation(&grabbed.id, Op::Resize((10, 10).into())),
        Ok(Outcome::Accepted)
    );
}
