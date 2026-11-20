use super::*;
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 as Manager,
    zwlr_virtual_pointer_v1::{Request, ZwlrVirtualPointerV1 as Pointer},
};
use wayland_client::protocol::wl_output;

#[derive(Default)]
struct Globals {
    manager: Option<Manager>,
    output: Option<wl_output::WlOutput>,
}
type Managers = Arc<Mutex<Globals>>;
impl Dispatch<wl_registry::WlRegistry, Managers> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &Managers,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "zwlr_virtual_pointer_manager_v1" => {
                    assert_eq!(version, 2);
                    globals.lock().unwrap().manager = Some(registry.bind(name, 2, qh, ()));
                }
                "wl_output" => {
                    globals.lock().unwrap().output = Some(registry.bind(name, 4, qh, ()))
                }
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: Manager);
delegate_noop!(Probe: Pointer);
struct Controller {
    client: TestClient,
    manager: Manager,
    output: wl_output::WlOutput,
    pointer: Pointer,
}
impl Controller {
    fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = Managers::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        let globals = globals.lock().unwrap();
        let manager = globals.manager.clone().unwrap();
        let output = globals.output.clone().unwrap();
        let pointer = manager.create_virtual_pointer_with_output(
            client.probe.seat.as_ref(),
            Some(&output),
            &client.queue.handle(),
            (),
        );
        client.sync(server);
        Self {
            client,
            manager,
            output,
            pointer,
        }
    }
    fn absolute(&mut self, server: &mut WaylandServer, x: u32, y: u32) {
        self.pointer.motion_absolute(7, x, y, 32, 8);
        self.pointer.frame();
        self.client.sync(server);
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (16, 4).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 60_000,
        },
    );
    server.enable_virtual_pointer(|server, _, _| {
        if let Some(hit) = server
            .cursor_position()
            .and_then(|point| server.window_under(point))
        {
            let _ = server
                .execute_window_operation(&hit.window, crate::wayland::WindowOperation::Focus);
        }
        false
    });
    server
}
fn buttons(events: &Events) -> Vec<(u32, wl_pointer::ButtonState)> {
    take(events)
        .into_iter()
        .filter_map(|event| match event {
            Event::Button(button, state, _) => Some((button, state)),
            _ => None,
        })
        .collect()
}

#[test]
fn mapped_devices_keep_their_head_and_unmapped_relative_motion_crosses_heads_without_losing_click_releases()
 {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let mut left = TestClient::connect(&mut server);
    let (_left_native, _left_image, left_id) = placed(&mut left, &mut server, 0);
    let (_left_pointer, left_events) = bind(&mut left, &mut server);
    let mut controller = Controller::new(&mut server);
    server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (32, 8).into(),
            scale: 2.,
            location: (16, 0).into(),
            refresh_millihertz: 144_000,
        },
    );
    let second = server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .0
        .downgrade();
    server.select_output(&second);
    let mut right = TestClient::connect(&mut server);
    let (_right_native, _right_image, right_id) = placed(&mut right, &mut server, 16);
    let (_right_pointer, right_events) = bind(&mut right, &mut server);
    server.set_keyboard_focus(Some(&right_id));
    server.physical_pointer_motion((16.5, 0.5).into(), time());
    controller.absolute(&mut server, 1, 1);
    assert_eq!(server.cursor_position(), Some((0.5, 0.5).into()));
    assert_eq!(server.keyboard_focus(), Some(&right_id));
    assert_eq!(server.output_identity(), Some(second.clone()));
    controller.pointer.motion(8, 100., 0.);
    controller.client.sync(&mut server);
    assert_eq!(
        server.cursor_position(),
        Some((16. - 1. / 256., 0.5).into())
    );
    let unbound =
        controller
            .manager
            .create_virtual_pointer(None, &controller.client.queue.handle(), ());
    unbound.motion_absolute(9, 1, 1, 32, 8);
    controller.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((16.5, 0.5).into()));
    unbound.motion(10, -16., 0.);
    controller.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((0.5, 0.5).into()));
    assert_eq!(server.output_identity(), Some(second));
    unbound.button(11, 272, wl_pointer::ButtonState::Pressed);
    unbound.button(12, 272, wl_pointer::ButtonState::Released);
    controller.client.sync(&mut server);
    left.sync(&mut server);
    right.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&left_id));
    assert_eq!(server.output_identity(), Some(first.clone()));
    assert_eq!(
        buttons(&left_events),
        [
            (272, wl_pointer::ButtonState::Pressed),
            (272, wl_pointer::ButtonState::Released)
        ]
    );
    assert!(buttons(&right_events).is_empty());
    assert!(!server.pointer_grabbed());
    unbound.motion_absolute(13, 32, 8, 32, 8);
    controller.client.sync(&mut server);
    assert_eq!(
        server.cursor_position(),
        Some((16. - 1. / 256., 4. - 1. / 256.).into())
    );
    server.remove_output(&first);
    let recovered = server.cursor_position();
    controller.absolute(&mut server, 1, 1);
    assert_eq!(
        server.cursor_position(),
        recovered,
        "a retired explicit mapping must not target a surviving output"
    );
}

#[test]
fn virtual_pointer_routes_motion_clicks_scroll_and_grabs_to_real_clients() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let (native_a, _image_a, id_a) = placed(&mut a, &mut server, 0);
    let (_p, events_a) = bind(&mut a, &mut server);
    let mut b = TestClient::connect(&mut server);
    let (_native_b, _image_b, id_b) = placed(&mut b, &mut server, 8);
    let (_p, events_b) = bind(&mut b, &mut server);
    let mut controller = Controller::new(&mut server);
    controller.manager.destroy();
    controller.absolute(&mut server, 1, 1);
    a.sync(&mut server);
    assert!(take(&events_a).iter().any(
        |e| matches!(e, Event::Enter(id, 0.5, 0.5, _) if *id == native_a.surface.id().protocol_id())
    ));
    controller
        .pointer
        .button(8, 0x110, wl_pointer::ButtonState::Pressed);
    controller.client.sync(&mut server);
    a.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&id_a));
    assert_eq!(
        buttons(&events_a),
        [(0x110, wl_pointer::ButtonState::Pressed)]
    );
    controller.pointer.motion(9, 8., 0.);
    controller.client.sync(&mut server);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(server.pointer_focus(), Some(id_a.surface.clone()));
    assert!(take(&events_a).contains(&Event::Motion(8.5, 0.5)));
    assert!(take(&events_b).is_empty());
    controller
        .pointer
        .button(10, 0x110, wl_pointer::ButtonState::Released);
    controller.client.sync(&mut server);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(buttons(&events_a).contains(&(0x110, wl_pointer::ButtonState::Released)));
    assert!(
        take(&events_b)
            .iter()
            .any(|event| matches!(event, Event::Enter(_, 0.5, 0.5, _)))
    );
    controller
        .pointer
        .axis_source(wl_pointer::AxisSource::Wheel);
    controller
        .pointer
        .axis_discrete(11, wl_pointer::Axis::VerticalScroll, 15., 1);
    controller.client.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&events_b).is_empty(), "scroll must wait for its frame");
    controller.pointer.frame();
    controller.client.sync(&mut server);
    b.sync(&mut server);
    let events = take(&events_b);
    assert!(events.contains(&Event::Axis(wl_pointer::Axis::VerticalScroll, 15.)));
    assert!(events.contains(&Event::V120(wl_pointer::Axis::VerticalScroll, 120)));
    controller
        .pointer
        .axis_source(wl_pointer::AxisSource::Continuous);
    controller
        .pointer
        .axis_stop(12, wl_pointer::Axis::HorizontalScroll);
    controller.pointer.frame();
    controller.client.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&events_b).contains(&Event::Stop(wl_pointer::Axis::HorizontalScroll)));
    controller
        .pointer
        .axis_source(wl_pointer::AxisSource::Finger);
    controller
        .pointer
        .axis_stop(12, wl_pointer::Axis::VerticalScroll);
    controller.pointer.frame();
    controller.client.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&events_b).contains(&Event::Stop(wl_pointer::Axis::VerticalScroll)));
    controller
        .pointer
        .button(13, 0x110, wl_pointer::ButtonState::Pressed);
    controller.client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&id_b));
    controller.client.disconnect(&mut server);
    b.sync(&mut server);
    assert_eq!(
        buttons(&events_b),
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released)
        ]
    );
    assert!(!server.pointer_grabbed());
}

#[test]
fn virtual_devices_and_physical_pointer_keep_independent_button_ownership() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let (_native, _buffer, _) = placed(&mut app, &mut server, 0);
    let (_pointer, events) = bind(&mut app, &mut server);
    let mut a = Controller::new(&mut server);
    let mut b = Controller::new(&mut server);
    a.absolute(&mut server, 1, 1);
    app.sync(&mut server);
    take(&events);
    a.pointer.button(1, 0x110, wl_pointer::ButtonState::Pressed);
    a.client.sync(&mut server);
    server.pointer_button(0x110, ButtonState::Pressed, time());
    b.pointer.button(2, 0x110, wl_pointer::ButtonState::Pressed);
    b.client.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        buttons(&events),
        [(0x110, wl_pointer::ButtonState::Pressed)]
    );
    a.pointer.destroy();
    a.client.sync(&mut server);
    app.sync(&mut server);
    assert!(buttons(&events).is_empty());
    b.client.disconnect(&mut server);
    app.sync(&mut server);
    assert!(buttons(&events).is_empty());
    server.pointer_button(0x110, ButtonState::Released, time());
    app.sync(&mut server);
    assert_eq!(
        buttons(&events),
        [(0x110, wl_pointer::ButtonState::Released)]
    );
    let pointer = a
        .manager
        .create_virtual_pointer(None, &a.client.queue.handle(), ());
    pointer.motion_absolute(3, 1, 1, 32, 8);
    pointer.button(4, 0x110, wl_pointer::ButtonState::Pressed);
    a.client.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        buttons(&events),
        [(0x110, wl_pointer::ButtonState::Pressed)]
    );
    server.set_input_active(false);
    app.sync(&mut server);
    assert_eq!(
        buttons(&events),
        [(0x110, wl_pointer::ButtonState::Released)]
    );
    pointer.button(5, 0x110, wl_pointer::ButtonState::Released);
    pointer.motion(5, 1., 0.);
    a.client.sync(&mut server);
    app.sync(&mut server);
    assert!(take(&events).is_empty());
    server.set_input_active(true);
    pointer.button(6, 0x110, wl_pointer::ButtonState::Released);
    a.client.sync(&mut server);
    app.sync(&mut server);
    assert!(
        buttons(&events).is_empty(),
        "old releases must not reappear after resume"
    );
}

#[test]
fn absolute_virtual_input_tracks_output_scale_and_does_not_follow_a_replacement_output() {
    let mut server = server();
    server.configure_output(
        &server.output_identity().unwrap(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (24, 6).into(),
            scale: 1.5,
            location: (10, 20).into(),
            refresh_millihertz: 60_000,
        },
    );
    let mut app = TestClient::connect(&mut server);
    let (native, _buffer, id) = placed(&mut app, &mut server, 10);
    server.place_window(&id, (10, 20).into());
    let (_pointer, events) = bind(&mut app, &mut server);
    let mut controller = Controller::new(&mut server);
    controller.absolute(&mut server, 1, 1);
    app.sync(&mut server);
    assert!(take(&events).iter().any(
        |e| matches!(e,Event::Enter(id,0.5,0.5,_) if *id == native.surface.id().protocol_id())
    ));
    controller.pointer.motion_absolute(8, 32, 8, 32, 8);
    controller.client.sync(&mut server);
    assert_eq!(
        server.cursor_position(),
        Some((26. - 1. / 256., 24. - 1. / 256.).into())
    );
    controller.pointer.motion_absolute(9, 1, 1, 0, 8);
    controller.client.sync(&mut server);
    assert_eq!(
        server.cursor_position(),
        Some((26. - 1. / 256., 24. - 1. / 256.).into())
    );
    server.remove_output(&server.output_identity().unwrap());
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (16, 4).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 60_000,
        },
    );
    let previous = server.cursor_position();
    controller.absolute(&mut server, 1, 1);
    assert_eq!(server.cursor_position(), previous);
    let fresh =
        controller
            .manager
            .create_virtual_pointer(None, &controller.client.queue.handle(), ());
    fresh.motion_absolute(10, 1, 1, 32, 8);
    controller.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((0.5, 0.5).into()));
    controller.output.release();
}

#[test]
fn virtual_owner_drag_uses_the_pointer_policy_and_destruction_finishes_the_grab() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (16, 4).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 60_000,
        },
    );
    server.enable_virtual_pointer(|server, button, time| {
        let hit = server
            .window_under(server.cursor_position().unwrap())
            .unwrap();
        server.begin_pointer_window_interaction(&hit.window, button, time, None)
    });
    let mut app = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut app, &mut server, 0);
    let (_pointer, events) = bind(&mut app, &mut server);
    let mut controller = Controller::new(&mut server);
    controller.absolute(&mut server, 1, 1);
    controller
        .pointer
        .button(1, 0x110, wl_pointer::ButtonState::Pressed);
    controller.client.sync(&mut server);
    app.sync(&mut server);
    assert!(server.window_interacting());
    assert!(
        buttons(&events).is_empty(),
        "an owner-consumed move must not press the application"
    );
    controller.pointer.motion(2, 2., 0.);
    controller.client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().location(), Some((2, 0).into()));
    controller.pointer.destroy();
    controller.client.sync(&mut server);
    app.sync(&mut server);
    assert!(!server.window_interacting());
    assert!(!server.pointer_grabbed());
    assert!(buttons(&events).is_empty());
}

#[test]
fn a_virtual_frame_groups_motion_and_button_events_and_locking_blocks_injection() {
    let mut server = server();
    server.enable_session_lock();
    let mut app = TestClient::connect(&mut server);
    let (_native, _buffer, _) = placed(&mut app, &mut server, 0);
    let (_pointer, events) = bind(&mut app, &mut server);
    let mut controller = Controller::new(&mut server);
    controller.absolute(&mut server, 1, 1);
    app.sync(&mut server);
    take(&events);
    controller.pointer.motion(1, 0.25, 0.);
    controller
        .pointer
        .button(2, 0x110, wl_pointer::ButtonState::Pressed);
    controller.client.sync(&mut server);
    app.sync(&mut server);
    let before = take(&events);
    assert!(before.contains(&Event::Motion(0.75, 0.5)));
    assert!(before.iter().any(|event| matches!(
        event,
        Event::Button(0x110, wl_pointer::ButtonState::Pressed, _)
    )));
    assert!(
        !before.contains(&Event::Frame),
        "virtual batches must keep their original frame boundary"
    );
    controller.pointer.frame();
    controller.client.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(take(&events), [Event::Frame]);
    let mut locker = super::super::session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    app.sync(&mut server);
    take(&events);
    controller.pointer.motion_absolute(3, 1, 1, 32, 8);
    controller
        .pointer
        .button(4, 0x110, wl_pointer::ButtonState::Released);
    controller
        .pointer
        .button(5, 0x111, wl_pointer::ButtonState::Pressed);
    controller
        .pointer
        .axis(6, wl_pointer::Axis::VerticalScroll, 15.);
    controller.pointer.frame();
    controller.client.sync(&mut server);
    app.sync(&mut server);
    assert!(take(&events).is_empty());
    assert_eq!(server.pointer_focus(), None);
    locker.unlock(&mut server);
    controller.absolute(&mut server, 1, 1);
    controller
        .pointer
        .button(7, 0x111, wl_pointer::ButtonState::Released);
    controller.client.sync(&mut server);
    app.sync(&mut server);
    assert!(
        buttons(&events).is_empty(),
        "suppressed lock-screen presses must not become releases on the desktop"
    );
}

#[test]
fn malformed_virtual_input_and_resource_exhaustion_disconnect_only_the_sender() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let (_native, _buffer, _) = placed(&mut app, &mut server, 0);
    let (_pointer, events) = bind(&mut app, &mut server);
    let mut good = Controller::new(&mut server);
    good.absolute(&mut server, 1, 1);
    app.sync(&mut server);
    take(&events);
    let bad = Controller::new(&mut server);
    bad.pointer
        .send_request(Request::Axis {
            time: 1,
            axis: wayland_client::WEnum::Unknown(42),
            value: 1.,
        })
        .unwrap();
    bad.client.connection.flush().unwrap();
    app.sync(&mut server);
    assert!(!server.pointer_grabbed());
    assert!(bad.client.data.upgrade().is_none());
    let excessive = Controller::new(&mut server);
    for _ in 0..128 {
        let _ =
            excessive
                .manager
                .create_virtual_pointer(None, &excessive.client.queue.handle(), ());
    }
    excessive.client.connection.flush().unwrap();
    app.sync(&mut server);
    assert!(excessive.client.data.upgrade().is_none());
    let too_many_buttons = Controller::new(&mut server);
    for button in 0..513 {
        too_many_buttons
            .pointer
            .button(1, 0x100 + button, wl_pointer::ButtonState::Pressed);
    }
    too_many_buttons.client.connection.flush().unwrap();
    app.sync(&mut server);
    assert!(too_many_buttons.client.data.upgrade().is_none());
    assert!(
        buttons(&events).is_empty(),
        "rejected input must not leak queued presses into another client"
    );
    good.pointer
        .button(1, 0x110, wl_pointer::ButtonState::Pressed);
    good.pointer.frame();
    good.client.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        buttons(&events),
        [(0x110, wl_pointer::ButtonState::Pressed)]
    );
    server.shutdown().unwrap();
    assert!(good.client.data.upgrade().is_none());
    good.client.assert_server_socket_closed();
}
