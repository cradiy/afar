use super::super::relative;
use super::*;
use smithay::input::pointer::RelativeMotionEvent;

#[derive(Debug, PartialEq, Eq)]
enum Transition {
    Locked,
    Unlocked,
    Confined,
    Unconfined,
}
type Transitions = Arc<Mutex<Vec<Transition>>>;
impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, Transitions> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        log: &Transitions,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            zwp_locked_pointer_v1::Event::Locked => Transition::Locked,
            zwp_locked_pointer_v1::Event::Unlocked => Transition::Unlocked,
            _ => unreachable!(),
        });
    }
}
impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, Transitions> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        log: &Transitions,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            zwp_confined_pointer_v1::Event::Confined => Transition::Confined,
            zwp_confined_pointer_v1::Event::Unconfined => Transition::Unconfined,
            _ => unreachable!(),
        });
    }
}
struct App {
    client: TestClient,
    native: Native,
    _image: TestBuffer,
    id: WindowId,
    pointer: wl_pointer::WlPointer,
    events: Events,
}
impl App {
    fn new(server: &mut WaylandServer, x: i32) -> Self {
        let mut client = TestClient::connect(server);
        let native = Native::new(&client);
        let image = client.buffer(12, 10, wl_shm::Format::Xrgb8888);
        native.map(&mut client, server, &image);
        let id = native.id(server, &client);
        server.place_window(&id, (x, 0).into());
        let (pointer, events) = bind(&mut client, server);
        Self {
            client,
            native,
            _image: image,
            id,
            pointer,
            events,
        }
    }
    fn lock(
        &mut self,
        server: &mut WaylandServer,
        lifetime: zwp_pointer_constraints_v1::Lifetime,
    ) -> (zwp_locked_pointer_v1::ZwpLockedPointerV1, Transitions) {
        let log = Transitions::default();
        let locked = manager(&mut self.client, server).lock_pointer(
            &self.native.surface,
            &self.pointer,
            None,
            lifetime,
            &self.client.queue.handle(),
            log.clone(),
        );
        self.client.sync(server);
        (locked, log)
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_relative_pointer();
    server.enable_pointer_constraints();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (80, 40).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}

#[test]
fn confinement_lock_hints_and_output_removal_follow_the_constrained_window_instead_of_the_operation_head()
 {
    let mut server = server();
    let first = server.output_identity().unwrap();
    server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (120, 60).into(),
            scale: 1.5,
            location: (80, 0).into(),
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
    let mut app = App::new(&mut server, 80);
    server.set_keyboard_focus(Some(&app.id));
    server.physical_pointer_motion((82., 2.).into(), time());
    server.select_output(&first);
    let transitions = Transitions::default();
    let confined = manager(&mut app.client, &mut server).confine_pointer(
        &app.native.surface,
        &app.pointer,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &app.client.queue.handle(),
        transitions.clone(),
    );
    app.client.sync(&mut server);
    assert_eq!(*transitions.lock().unwrap(), [Transition::Confined]);
    server.physical_pointer_motion((4., 2.).into(), time());
    let confined_position = server.cursor_position().unwrap();
    assert!(confined_position.x >= 80. && confined_position.x < 92.);
    assert_eq!(server.output_identity(), Some(first.clone()));
    confined.destroy();
    app.client.sync(&mut server);
    let (locked, locked_events) = app.lock(
        &mut server,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    );
    assert_eq!(*locked_events.lock().unwrap(), [Transition::Locked]);
    locked.set_cursor_position_hint(3.5, 4.5);
    app.native.surface.commit();
    app.client.sync(&mut server);
    server.physical_pointer_motion((4., 2.).into(), time());
    assert_eq!(server.cursor_position(), Some(confined_position));
    locked.destroy();
    app.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((83.5, 4.5).into()));
    assert!(take(&app.events).contains(&Event::Motion(3.5, 4.5)));
    assert_eq!(server.output_identity(), Some(first.clone()));
    let (locked, _) = app.lock(
        &mut server,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    );
    locked.set_cursor_position_hint(-78., 2.);
    app.native.surface.commit();
    app.client.sync(&mut server);
    locked.destroy();
    app.client.sync(&mut server);
    assert_eq!(
        server.cursor_position(),
        Some((83.5, 4.5).into()),
        "a hint on a different head must not move the cursor out of its owner surface"
    );
    let (locked, ended) = app.lock(
        &mut server,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    );
    assert!(server.remove_output(&second));
    app.client.sync(&mut server);
    assert_eq!(
        *ended.lock().unwrap(),
        [Transition::Locked, Transition::Unlocked]
    );
    assert_eq!(
        server.cursor_position(),
        Some((80. - 1. / 256., 4.5).into())
    );
    assert_eq!(server.output_identity(), Some(first));
    locked.destroy();
    app.client.sync(&mut server);
}

#[test]
fn confinement_uses_client_coordinates_inside_a_resizing_scene() {
    let mut server = server();
    let mut app = App::new(&mut server, 0);
    server.set_keyboard_focus(Some(&app.id));
    // Place well inside the output vertically so the swap arc stays in-bounds,
    // then drive a real non-unit content_scale() via swap micro-scale.
    server.place_window(&app.id, (10, 22).into());
    server.enable_motion();
    server.place_window(&app.id, (20, 22).into());
    server.animate_window_swap(std::slice::from_ref(&app.id), &[], (1, 0).into());
    server.advance_motion(Instant::now() + Duration::from_millis(55));
    let origin = server.window(&app.id).unwrap().surface_origin();
    let scale = server.window(&app.id).unwrap().content_scale();
    assert!(scale.x > 1.0 && scale.y > 1.0);
    motion(&mut server, origin.x + 2. * scale.x, origin.y + 2. * scale.y);
    let region = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&app.client.queue.handle(), ());
    region.add(1, 1, 6, 6);
    let log = Transitions::default();
    let _constraint = manager(&mut app.client, &mut server).confine_pointer(
        &app.native.surface,
        &app.pointer,
        Some(&region),
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &app.client.queue.handle(),
        log.clone(),
    );
    app.client.sync(&mut server);
    assert_eq!(*log.lock().unwrap(), [Transition::Confined]);
    motion(&mut server, origin.x + 70., origin.y + 2. * scale.y);
    let cursor = server.cursor_position().unwrap();
    assert!(cursor.x > origin.x + 7. && cursor.x < origin.x + 7. * scale.x);
    let hit = server.window_under(cursor).unwrap();
    assert!(hit.position.x >= 1. && hit.position.x < 7.);
    app.client.sync(&mut server);
    assert_eq!(
        *log.lock().unwrap(),
        [Transition::Confined],
        "moving within a scaled surface repeatedly replaced its constraint"
    );
}

#[test]
fn locked_pointer_requires_active_window_keeps_relative_motion_and_warps_only_a_committed_hint_on_destroy()
 {
    let mut server = server();
    let mut a = App::new(&mut server, 0);
    let b = App::new(&mut server, 20);
    let managers = relative::Managers::default();
    a.client
        .connection
        .display()
        .get_registry(&a.client.queue.handle(), managers.clone());
    a.client.sync(&mut server);
    let raw = relative::Log::default();
    let _relative = managers
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_relative_pointer(&a.pointer, &a.client.queue.handle(), raw.clone());
    server.set_keyboard_focus(Some(&b.id));
    motion(&mut server, 2., 2.);
    let (locked, log) = a.lock(
        &mut server,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    );
    assert!(log.lock().unwrap().is_empty());
    server.set_keyboard_focus(Some(&a.id));
    a.client.sync(&mut server);
    assert_eq!(*log.lock().unwrap(), [Transition::Locked]);
    assert!(!server.begin_pointer_window_interaction(&a.id, 0x110, InputTime::now(), None));
    take(&a.events);
    motion(&mut server, 25., 5.);
    server.pointer_relative_motion(RelativeMotionEvent {
        delta: (23., 3.).into(),
        delta_unaccel: (11., 1.5).into(),
        time: time(),
    });
    a.client.sync(&mut server);
    assert!(take(&a.events).is_empty());
    assert_eq!(raw.lock().unwrap().len(), 1);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    assert!(!server.release_pointer_constraint(&b.id));
    server.set_keyboard_focus(Some(&b.id));
    a.client.sync(&mut server);
    assert_eq!(
        *log.lock().unwrap(),
        [Transition::Locked, Transition::Unlocked]
    );
    server.set_keyboard_focus(Some(&a.id));
    a.client.sync(&mut server);
    assert!(server.release_pointer_constraint(&a.id));
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert_eq!(
        *log.lock().unwrap(),
        [
            Transition::Locked,
            Transition::Unlocked,
            Transition::Locked,
            Transition::Unlocked
        ]
    );
    motion(&mut server, 25., 2.);
    motion(&mut server, 2., 2.);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().last(), Some(&Transition::Locked));
    locked.set_cursor_position_hint(3.5, 4.5);
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    locked.set_cursor_position_hint(9., 9.);
    locked.destroy();
    a.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((3.5, 4.5).into()));
    assert!(take(&a.events).contains(&Event::Motion(3.5, 4.5)));
    assert_eq!(raw.lock().unwrap().len(), 1);
}

#[test]
fn confinement_intersects_input_region_preserves_holes_and_applies_region_changes_on_commit() {
    let mut server = server();
    let mut app = App::new(&mut server, 0);
    server.set_keyboard_focus(Some(&app.id));
    let input = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&app.client.queue.handle(), ());
    input.add(0, 0, 12, 10);
    input.subtract(0, 6, 12, 1);
    app.native.surface.set_input_region(Some(&input));
    app.native.surface.commit();
    app.client.sync(&mut server);
    motion(&mut server, 2., 2.);
    let region = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&app.client.queue.handle(), ());
    region.add(1, 1, 10, 8);
    region.subtract(4, 1, 2, 8);
    let log = Transitions::default();
    let confined = manager(&mut app.client, &mut server).confine_pointer(
        &app.native.surface,
        &app.pointer,
        Some(&region),
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &app.client.queue.handle(),
        log.clone(),
    );
    app.client.sync(&mut server);
    assert_eq!(*log.lock().unwrap(), [Transition::Confined]);
    take(&app.events);
    motion(&mut server, 10., 9.);
    app.client.sync(&mut server);
    let point = server.cursor_position().unwrap();
    assert!(point.x < 4. && point.x >= 1. && point.y < 6. && point.y >= 1.);
    assert!(
        take(&app.events)
            .iter()
            .any(|event| matches!(event, Event::Motion(x, y) if *x < 4. && *y < 6.))
    );
    let changed = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&app.client.queue.handle(), ());
    changed.add(6, 1, 5, 8);
    confined.set_region(Some(&changed));
    app.client.sync(&mut server);
    motion(&mut server, 10., 2.);
    app.client.sync(&mut server);
    assert!(server.cursor_position().unwrap().x < 4.);
    app.native.surface.commit();
    app.client.sync(&mut server);
    assert_eq!(
        *log.lock().unwrap(),
        [Transition::Confined, Transition::Unconfined]
    );
    confined.set_region(Some(&region));
    app.native.surface.commit();
    app.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().last(), Some(&Transition::Confined));
    confined.set_region(Some(&changed));
    app.native.surface.commit();
    app.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().last(), Some(&Transition::Unconfined));
    motion(&mut server, 8., 2.);
    app.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().last(), Some(&Transition::Confined));
    confined.set_region(None);
    app.native.surface.commit();
    app.client.sync(&mut server);
    motion(&mut server, 2., 9.);
    app.client.sync(&mut server);
    let point = server.cursor_position().unwrap();
    assert!(point.x < 4. && point.y < 6.);
    let empty = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&app.client.queue.handle(), ());
    app.native.surface.set_input_region(Some(&empty));
    app.native.surface.commit();
    app.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().last(), Some(&Transition::Unconfined));
    assert!(server.pointer_focus().is_none());
}

#[test]
fn confined_half_open_edges_survive_desktop_translation_and_wire_encoding() {
    let mut server = server();
    let mut app = App::new(&mut server, 40);
    server.place_window(&app.id, (40, 20).into());
    server.set_keyboard_focus(Some(&app.id));
    motion(&mut server, 42., 22.);
    let region = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&app.client.queue.handle(), ());
    region.add(1, 1, 8, 8);
    let log = Transitions::default();
    let confined = manager(&mut app.client, &mut server).confine_pointer(
        &app.native.surface,
        &app.pointer,
        Some(&region),
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &app.client.queue.handle(),
        log.clone(),
    );
    app.client.sync(&mut server);
    assert_eq!(*log.lock().unwrap(), [Transition::Confined]);
    take(&app.events);
    motion(&mut server, 70., 35.);
    app.client.sync(&mut server);
    assert!(take(&app.events).iter().any(|event| {
        matches!(event, Event::Motion(x, y) if (1.0..9.0).contains(x) && (1.0..9.0).contains(y))
    }));
    let large = app.client.buffer(600, 500, wl_shm::Format::Xrgb8888);
    large.attach(&app.native.surface);
    confined.set_region(None);
    app.native.surface.commit();
    app.client.sync(&mut server);
    server.place_window(&app.id, (-400, -300).into());
    app.client.sync(&mut server);
    let notifications = log.lock().unwrap().len();
    motion(&mut server, 100., 100.);
    motion(&mut server, 100., 100.);
    app.client.sync(&mut server);
    let position = server.cursor_position().unwrap();
    assert!(position.x < 80. && position.y < 40.);
    assert_eq!(log.lock().unwrap().len(), notifications);
}

#[test]
fn captured_client_disconnect_does_not_retain_a_lock_or_transfer_its_held_button() {
    let mut server = server();
    let mut captured = App::new(&mut server, 0);
    let mut healthy = App::new(&mut server, 20);
    server.set_keyboard_focus(Some(&captured.id));
    motion(&mut server, 2., 2.);
    let (_lock, _log) = captured.lock(
        &mut server,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    );
    server.pointer_button(0x110, ButtonState::Pressed, time());
    captured.client.sync(&mut server);
    captured.client.disconnect(&mut server);
    wait_for_pool_cleanup(&captured._image.file);
    server.set_keyboard_focus(Some(&healthy.id));
    motion(&mut server, 22., 2.);
    motion(&mut server, 23., 3.);
    server.pointer_button(0x110, ButtonState::Released, time());
    healthy.client.sync(&mut server);
    let events = take(&healthy.events);
    assert!(events.contains(&Event::Motion(3., 3.)));
    assert!(buttons(&events).is_empty());
    server.pointer_button(0x110, ButtonState::Pressed, time());
    server.pointer_button(0x110, ButtonState::Released, time());
    healthy.client.sync(&mut server);
    assert_eq!(
        buttons(&take(&healthy.events)),
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released),
        ]
    );
}

#[test]
fn oneshot_and_persistent_constraints_follow_seat_pause_replacement_and_unmap() {
    for lifetime in [
        zwp_pointer_constraints_v1::Lifetime::Oneshot,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    ] {
        let mut server = server();
        let mut app = App::new(&mut server, 0);
        server.set_keyboard_focus(Some(&app.id));
        motion(&mut server, 2., 2.);
        let (old, log) = app.lock(&mut server, lifetime);
        server.set_input_active(false);
        app.client.sync(&mut server);
        assert_eq!(
            *log.lock().unwrap(),
            [Transition::Locked, Transition::Unlocked]
        );
        server.set_input_active(true);
        server.set_keyboard_focus(Some(&app.id));
        motion(&mut server, 2., 2.);
        app.client.sync(&mut server);
        let _new = if lifetime == zwp_pointer_constraints_v1::Lifetime::Oneshot {
            assert_eq!(log.lock().unwrap().len(), 2);
            let (replacement, new_log) = app.lock(
                &mut server,
                zwp_pointer_constraints_v1::Lifetime::Persistent,
            );
            assert_eq!(*new_log.lock().unwrap(), [Transition::Locked]);
            old.destroy();
            app.client.sync(&mut server);
            Some(replacement)
        } else {
            assert_eq!(log.lock().unwrap().last(), Some(&Transition::Locked));
            None
        };
        motion(&mut server, 30., 2.);
        app.client.sync(&mut server);
        assert_eq!(server.cursor_position(), Some((2., 2.).into()));
        app.native.surface.attach(None, 0, 0);
        app.native.surface.commit();
        app.client.sync(&mut server);
        motion(&mut server, 30., 2.);
        app.client.sync(&mut server);
        assert_eq!(server.cursor_position(), Some((30., 2.).into()));
        assert!(take(&app.events).contains(&Event::Leave(app.native.surface.id().protocol_id())));
    }
}

#[test]
fn moving_another_window_by_touch_does_not_release_a_focused_clients_pointer_lock() {
    use super::super::super::touch as input;
    let mut server = server();
    server.state.set_touch_available(true);
    let mut mouse = App::new(&mut server, 0);
    let mut touchscreen = App::new(&mut server, 40);
    server.set_keyboard_focus(Some(&mouse.id));
    server.pointer_motion((1., 1.).into(), InputTime::now());
    let (_lock, transitions) = mouse.lock(
        &mut server,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
    );
    assert_eq!(
        std::mem::take(&mut *transitions.lock().unwrap()),
        [Transition::Locked]
    );
    let (_touch, events) = input::bind(&mut touchscreen.client, &mut server);
    input::down(&mut server, 0, 41., 1.);
    server.state.touch_frame();
    touchscreen.client.sync(&mut server);
    let serial = input::take(&events)
        .into_iter()
        .find_map(|event| match event {
            input::Event::Down(_, _, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    touchscreen
        .native
        .top
        ._move(touchscreen.client.probe.seat.as_ref().unwrap(), serial);
    touchscreen.client.sync(&mut server);
    server
        .state
        .touch_motion(Some(0).into(), (51., 5.).into(), InputTime::now());
    mouse.client.sync(&mut server);
    assert_eq!(
        server.window(&touchscreen.id).unwrap().location(),
        Some((50, 4).into())
    );
    assert!(transitions.lock().unwrap().is_empty());
    server.pointer_motion((7., 5.).into(), InputTime::now());
    assert_eq!(server.cursor_position(), Some((1., 1.).into()));
    input::up(&mut server, 0);
    server.state.touch_frame();
    server.set_keyboard_focus(Some(&touchscreen.id));
    mouse.client.sync(&mut server);
    assert_eq!(*transitions.lock().unwrap(), [Transition::Unlocked]);
}

#[test]
fn a_client_cannot_lock_the_pointer_until_an_admitted_keyboard_move_finishes() {
    use crate::wayland::KeyboardWindowOperation;

    let mut server = server();
    let mut app = App::new(&mut server, 0);
    server.set_keyboard_focus(Some(&app.id));
    server.pointer_motion((3., 3.).into(), InputTime::now());
    assert!(server.begin_keyboard_window_interaction(&app.id, KeyboardWindowOperation::Move));
    let (_lock, transitions) = app.lock(&mut server, zwp_pointer_constraints_v1::Lifetime::Oneshot);
    assert!(
        transitions.lock().unwrap().is_empty(),
        "a client acquired pointer ownership during an admitted keyboard operation"
    );
    server.pointer_motion((4., 3.).into(), InputTime::now());
    assert_eq!(server.cursor_position(), Some((4., 3.).into()));
    assert!(server.step_keyboard_window_interaction(&app.id, (1, 0).into()));
    app.client.sync(&mut server);
    assert!(transitions.lock().unwrap().is_empty());
    assert!(server.finish_keyboard_window_interaction(&app.id));
    app.client.sync(&mut server);
    assert_eq!(*transitions.lock().unwrap(), [Transition::Locked]);
    server.pointer_motion((5., 3.).into(), InputTime::now());
    assert_eq!(server.cursor_position(), Some((4., 3.).into()));
    assert!(!server.begin_keyboard_window_interaction(&app.id, KeyboardWindowOperation::Resize));
    assert!(server.release_pointer_constraint(&app.id));
    app.client.sync(&mut server);
    assert_eq!(
        *transitions.lock().unwrap(),
        [Transition::Locked, Transition::Unlocked]
    );
    assert!(server.begin_keyboard_window_interaction(&app.id, KeyboardWindowOperation::Resize));
    assert!(server.finish_keyboard_window_interaction(&app.id));
}
