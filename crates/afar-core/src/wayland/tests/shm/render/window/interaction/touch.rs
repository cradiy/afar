use super::super::touch as input;
use super::*;

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.state.set_touch_available(true);
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (64, 64).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}
fn press_touch(
    client: &mut TestClient,
    server: &mut WaylandServer,
    events: &input::Log,
    slot: u32,
) -> u32 {
    input::down(server, slot, 11., 11.);
    server.state.touch_frame();
    client.sync(server);
    input::take(events)
        .into_iter()
        .find_map(|event| match event {
            input::Event::Down(_, id, _, _, serial) if id == slot as i32 => Some(serial),
            _ => None,
        })
        .unwrap()
}
fn move_touch(server: &mut WaylandServer, slot: u32, x: f64, y: f64) {
    server
        .state
        .touch_motion(Some(slot).into(), (x, y).into(), InputTime::now());
    server.state.touch_frame();
}

#[test]
fn touch_move_uses_current_position_ignores_other_contacts_and_leaves_pointer_input_independent() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (native, _image, id) = placed(&mut a, &mut server);
    let (_other, _bi, bid) = placed(&mut b, &mut server);
    server.place_window(&bid, (40, 10).into());
    let (_touch, events) = input::bind(&mut a, &mut server);
    let serial = press_touch(&mut a, &mut server, &events, 0);
    move_touch(&mut server, 0, 12., 11.);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(server.window_interacting());
    assert_eq!(
        server.cursor_position(),
        None,
        "touch must not invent a pointer"
    );
    assert_eq!(input::take(&events).last(), Some(&input::Event::Cancel));
    let (_pointer, mouse) = pointer::bind(&mut b, &mut server);
    motion(&mut server, 41., 11.);
    button(&mut server, 272, ButtonState::Pressed);
    button(&mut server, 272, ButtonState::Released);
    b.sync(&mut server);
    assert!(pointer::take(&mouse).iter().any(|event| matches!(
        event,
        pointer::Event::Button(_, wl_pointer::ButtonState::Pressed, _)
    )));
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    input::down(&mut server, 1, 30., 30.);
    move_touch(&mut server, 1, 60., 60.);
    input::up(&mut server, 1);
    assert!(server.window_interacting());
    move_touch(&mut server, 0, 22., 13.);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 12).into())
    );
    input::down(&mut server, 2, 30., 30.);
    input::up(&mut server, 0);
    assert!(!server.window_interacting());
    input::down(&mut server, 3, 21., 13.);
    move_touch(&mut server, 2, 60., 60.);
    input::up(&mut server, 2);
    input::up(&mut server, 3);
    server.state.touch_frame();
    a.sync(&mut server);
    assert!(
        input::take(&events).is_empty(),
        "consumed contacts must not resume client delivery"
    );
    input::down(&mut server, 4, 21., 13.);
    server.state.touch_frame();
    a.sync(&mut server);
    assert!(matches!(
        input::take(&events).as_slice(),
        [input::Event::Down(_, 4, 1., 1., _), input::Event::Frame]
    ));
}

#[test]
fn escape_restores_a_touch_move_and_suppresses_the_remaining_contacts() {
    use smithay::backend::input::KeyState;
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (native, _image, id) = placed(&mut client, &mut server);
    let (_touch, events) = input::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    let serial = press_touch(&mut client, &mut server, &events, 0);
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert_eq!(input::take(&events), [input::Event::Cancel]);
    move_touch(&mut server, 0, 20., 25.);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((19, 24).into())
    );
    input::down(&mut server, 1, 21., 25.);
    keyboard::key(&mut server, 1, KeyState::Pressed, 10);
    keyboard::key(&mut server, 1, KeyState::Released, 11);
    assert!(!server.window_interacting());
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    move_touch(&mut server, 0, 35., 40.);
    input::up(&mut server, 0);
    input::down(&mut server, 2, 11., 11.);
    input::up(&mut server, 1);
    input::up(&mut server, 2);
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(input::take(&events).is_empty());
    assert!(
        !keyboard::take(&keys)
            .iter()
            .any(|event| matches!(event, keyboard::Event::Key(..)))
    );
    input::down(&mut server, 3, 11., 11.);
    server.state.touch_frame();
    client.sync(&mut server);
    assert!(matches!(
        input::take(&events).as_slice(),
        [input::Event::Down(_, 3, 1., 1., _), input::Event::Frame]
    ));
}

#[test]
fn touch_requests_require_the_original_surface_tree_a_live_contact_and_the_correct_seat() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (native, _image, _) = placed(&mut a, &mut server);
    let (sibling, _si, sid) = placed(&mut a, &mut server);
    let (other, _bi, bid) = placed(&mut b, &mut server);
    server.place_window(&sid, (30, 10).into());
    server.place_window(&bid, (40, 10).into());
    let (_touch, events) = input::bind(&mut a, &mut server);
    let serial = press_touch(&mut a, &mut server, &events, 0);
    other.top._move(b.probe.seat.as_ref().unwrap(), serial);
    b.sync(&mut server);
    sibling.top._move(a.probe.seat.as_ref().unwrap(), serial);
    native
        .top
        ._move(a.probe.seat.as_ref().unwrap(), serial.wrapping_add(100));
    a.sync(&mut server);
    assert!(!server.window_interacting());
    let original = a.probe.seat.clone().unwrap();
    let _foreign = server
        .state
        .seats
        .new_wl_seat(&server.display.handle(), "test-other-seat");
    a.sync(&mut server);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(!server.window_interacting());
    a.probe.seat = Some(original);
    input::up(&mut server, 0);
    native.top._move(a.probe.seat.as_ref().unwrap(), serial);
    a.sync(&mut server);
    assert!(!server.window_interacting());
}

#[test]
fn touch_resize_preserves_constraints_anchoring_and_final_ack_commit_ownership() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (native, _image, id) = placed(&mut client, &mut server);
    let (_touch, events) = input::bind(&mut client, &mut server);
    native.top.set_min_size(3, 2);
    native.top.set_max_size(8, 7);
    native.surface.commit();
    client.sync(&mut server);
    let serial = press_touch(&mut client, &mut server, &events, 0);
    resize(
        &native,
        &mut client,
        &mut server,
        serial,
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    assert_eq!(input::take(&events), [input::Event::Cancel]);
    assert!(!server.resize_window(&id, (1, 1).into()));
    assert!(!server.change_window_mode(&id, WindowModeAction::ToggleMaximize));
    move_touch(&mut server, 0, -100., -100.);
    client.sync(&mut server);
    let older = latest(&native);
    assert_eq!((older.1, older.2), ((8, 7), true));
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 4).into()
    );
    input::up(&mut server, 0);
    client.sync(&mut server);
    let final_configure = latest(&native);
    assert_eq!((final_configure.1, final_configure.2), ((8, 7), false));
    let _old = commit_size(&native, &mut client, &mut server, older.0, 6, 5);
    assert_eq!(server.window(&id).unwrap().location(), Some((8, 9).into()));
    assert!(server.window(&id).unwrap().is_resizing());
    let _final = commit_size(&native, &mut client, &mut server, final_configure.0, 7, 6);
    assert_eq!(server.window(&id).unwrap().location(), Some((7, 8).into()));
    assert!(!server.window(&id).unwrap().is_resizing());
}

#[test]
fn touch_operation_lifecycle_ends_without_replaying_consumed_contacts_or_retaining_geometry() {
    for case in 0..8 {
        let mut server = server();
        if case == 6 {
            server.enable_session_lock();
        }
        let mut client = TestClient::connect(&mut server);
        let (native, _image, id) = placed(&mut client, &mut server);
        let (_touch, events) = input::bind(&mut client, &mut server);
        let serial = press_touch(&mut client, &mut server, &events, 0);
        resize(
            &native,
            &mut client,
            &mut server,
            serial,
            xdg_toplevel::ResizeEdge::BottomRight,
        );
        assert!(server.window_interacting());
        input::take(&events);
        match case {
            0 => server.state.cancel_touch(),
            1 => server.set_input_active(false),
            2 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            3 => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
            }
            4 => native.top.destroy(),
            5 => {
                server.place_window(&id, (20, 20).into());
            }
            6 => {
                let _locker = super::super::session_lock::Locker::new(&mut server);
            }
            7 => native.top.set_maximized(),
            _ => unreachable!(),
        }
        client.sync(&mut server);
        assert!(!server.window_interacting(), "case {case}");
        let position = server.window(&id).and_then(|window| window.location());
        server.set_input_active(true);
        move_touch(&mut server, 0, 50., 50.);
        input::up(&mut server, 0);
        server.state.touch_frame();
        client.sync(&mut server);
        assert_eq!(
            server.window(&id).and_then(|window| window.location()),
            position,
            "case {case}"
        );
        assert!(input::take(&events).is_empty(), "case {case}");
    }
}
