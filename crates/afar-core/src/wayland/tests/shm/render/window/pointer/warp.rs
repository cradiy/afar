use super::*;
use wayland_protocols::wp::{
    pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime,
    pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1,
};

type Manager = WpPointerWarpV1;
type Managers = Arc<Mutex<Option<Manager>>>;
impl Dispatch<wl_registry::WlRegistry, Managers> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        manager: &Managers,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wp_pointer_warp_v1"
        {
            assert_eq!(version, 1);
            *manager.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);

fn bind_manager(client: &mut TestClient, server: &mut WaylandServer) -> Manager {
    let managers = Managers::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), managers.clone());
    client.sync(server);
    managers.lock().unwrap().clone().unwrap()
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_pointer_warp();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (120, 60).into(),
            scale: 1.5,
            location: (-10, -5).into(),
            refresh_millihertz: 0,
        },
    );
    server
}
fn app(
    client: &mut TestClient,
    server: &mut WaylandServer,
    x: i32,
) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let image = client.buffer(12, 10, wl_shm::Format::Xrgb8888);
    native.map(client, server, &image);
    let id = native.id(server, client);
    server.place_window(&id, (x, 0).into());
    (native, image, id)
}

#[test]
fn warp_uses_surface_coordinates_and_serials_across_same_client_windows_without_changing_keyboard_focus()
 {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let manager = bind_manager(&mut client, &mut server);
    let (first, _first_image, first_id) = app(&mut client, &mut server, -8);
    let (second, _second_image, _) = app(&mut client, &mut server, 20);
    let (pointer, events) = bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&first_id));
    motion(&mut server, -6., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    take(&events);
    server.take_output_update();

    let mut idle = crate::wayland::tests::idle::Observer::new(&mut server);
    let _watch = idle.watch(0, true, 0, 0);
    idle.sync(&mut server);
    idle.take();
    manager.warp_pointer(&first.surface, &pointer, 4.5, 3.25, serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((-3.5, 3.25).into()));
    assert_eq!(take(&events), [Event::Motion(4.5, 3.25), Event::Frame]);
    assert!(
        server.take_output_update(),
        "a named cursor warp must schedule a redraw"
    );
    idle.sync(&mut server);
    assert!(
        idle.take().is_empty(),
        "client warps must not count as physical idle activity"
    );

    // The enter serial authorizes another visible surface of the same client.
    manager.warp_pointer(&second.surface, &pointer, 2., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((22., 4.).into()));
    assert!(matches!(
        take(&events).as_slice(),
        [
            Event::Leave(_),
            Event::Frame,
            Event::Enter(_, 2., 4., _),
            Event::Frame
        ]
    ));
    assert_eq!(server.keyboard_focus(), Some(&first_id));
}

#[test]
fn warp_rejects_wrong_serial_outside_input_regions_occlusion_and_unfocused_clients() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let manager = bind_manager(&mut client, &mut server);
    let (native, _image, id) = app(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    let mut other = TestClient::connect(&mut server);
    let other_manager = bind_manager(&mut other, &mut server);
    let (other_native, _other_image, _) = app(&mut other, &mut server, 8);
    let (other_pointer, other_events) = bind(&mut other, &mut server);
    motion(&mut server, 2., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    take(&events);
    for (x, y, serial) in [
        (3., 3., serial.wrapping_add(1)),
        (-0.25, 3., serial),
        (12., 3., serial),
        (3., 10., serial),
        (9., 3., serial), // Covered by another client's window.
    ] {
        manager.warp_pointer(&native.surface, &pointer, x, y, serial);
        client.sync(&mut server);
        assert_eq!(server.cursor_position(), Some((2., 2.).into()));
        assert!(take(&events).is_empty());
    }
    other_manager.warp_pointer(&other_native.surface, &other_pointer, 2., 2., serial);
    other.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    assert!(take(&other_events).is_empty());

    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(0, 0, 4, 4);
    native.surface.set_input_region(Some(&region));
    native.surface.commit();
    manager.warp_pointer(&native.surface, &pointer, 6., 2., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    assert!(take(&events).is_empty());
    manager.warp_pointer(&native.surface, &pointer, 3., 3., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((3., 3.).into()));
    assert_eq!(take(&events), [Event::Motion(3., 3.), Event::Frame]);

    native.surface.set_input_region(None);
    native.surface.commit();
    client.sync(&mut server);
    server.place_window(&id, (-14, 0).into());
    motion(&mut server, -9., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    take(&events);
    manager.warp_pointer(&native.surface, &pointer, 2., 2., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((-9., 2.).into()));
    assert!(
        take(&events).is_empty(),
        "a surface cannot warp beyond the output edge"
    );
    manager.warp_pointer(&native.surface, &pointer, 4., 2., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((-10., 2.).into()));
    assert_eq!(take(&events), [Event::Motion(4., 2.), Event::Frame]);
}

#[test]
fn warp_preserves_implicit_button_grabs_but_cannot_move_a_compositor_window_grab() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let manager = bind_manager(&mut client, &mut server);
    let (native, _image, id) = app(&mut client, &mut server, 0);
    let (other, _other_image, _) = app(&mut client, &mut server, 20);
    let (pointer, events) = bind(&mut client, &mut server);
    motion(&mut server, 2., 2.);
    server.pointer_button(0x110, ButtonState::Pressed, time());
    client.sync(&mut server);
    let serial = enter(&events);
    let button_serial = take(&events)
        .into_iter()
        .find_map(|event| match event {
            Event::Button(_, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((4., 4.).into()));
    assert_eq!(take(&events), [Event::Motion(4., 4.), Event::Frame]);
    assert!(server.pointer_grabbed());
    manager.warp_pointer(&other.surface, &pointer, 2., 2., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((4., 4.).into()));

    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), button_serial);
    client.sync(&mut server);
    assert!(server.window_interacting());
    let location = server.window(&id).unwrap().location();
    manager.warp_pointer(&native.surface, &pointer, 6., 6., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((4., 4.).into()));
    assert_eq!(server.window(&id).unwrap().location(), location);
    server.pointer_button(0x110, ButtonState::Released, time());
    client.sync(&mut server);
    assert!(!server.pointer_grabbed());
}

#[test]
fn warp_respects_confinement_and_lock_without_synthesizing_relative_motion() {
    let mut server = server();
    server.enable_relative_pointer();
    server.enable_pointer_constraints();
    let mut client = TestClient::connect(&mut server);
    let manager = bind_manager(&mut client, &mut server);
    let (native, _image, id) = app(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    motion(&mut server, 2., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    take(&events);
    let managers = relative::Managers::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), managers.clone());
    client.sync(&mut server);
    let raw = relative::Log::default();
    let _relative = managers
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_relative_pointer(&pointer, &client.queue.handle(), raw.clone());
    let constraints = constraints::manager(&mut client, &mut server);
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(1, 1, 5, 5);
    let confined = constraints.confine_pointer(
        &native.surface,
        &pointer,
        Some(&region),
        Lifetime::Persistent,
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    manager.warp_pointer(&native.surface, &pointer, 8., 2., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    assert!(take(&events).is_empty());
    manager.warp_pointer(&native.surface, &pointer, 3., 3., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((3., 3.).into()));
    assert_eq!(take(&events), [Event::Motion(3., 3.), Event::Frame]);
    assert!(raw.lock().unwrap().is_empty());
    confined.destroy();
    let locked = constraints.lock_pointer(
        &native.surface,
        &pointer,
        None,
        Lifetime::Persistent,
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((3., 3.).into()));
    assert!(take(&events).is_empty());
    assert!(raw.lock().unwrap().is_empty());
    locked.destroy();
    manager.destroy();
    client.sync(&mut server);
    motion(&mut server, 4., 4.);
    client.sync(&mut server);
    assert_eq!(take(&events), [Event::Motion(4., 4.), Event::Frame]);
}

#[test]
fn warp_uses_viewport_subsurface_and_animated_coordinates() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let manager = bind_manager(&mut client, &mut server);
    let (native, _image, id) = app(&mut client, &mut server, -8);
    let child = client.create_surface();
    let sub = client.subsurface(&child, &native.surface);
    sub.set_position(2, 1);
    let image = client.buffer(8, 8, wl_shm::Format::Xrgb8888);
    let viewport =
        client
            .probe
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&child, &client.queue.handle(), ());
    viewport.set_destination(4, 4);
    image.attach(&child);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    // Place well inside the output vertically so the swap arc stays in-bounds,
    // then drive a real non-unit content_scale() via swap micro-scale.
    server.place_window(&id, (0, 20).into());
    server.enable_motion();
    server.place_window(&id, (10, 20).into());
    server.animate_window_swap(std::slice::from_ref(&id), &[], (1, 0).into());
    server.advance_motion(Instant::now() + Duration::from_millis(55));
    let origin = server.window(&id).unwrap().surface_origin();
    let scale = server.window(&id).unwrap().content_scale();
    assert!(scale.x > 1.0 && scale.y > 1.0);
    let (pointer, events) = bind(&mut client, &mut server);
    motion(&mut server, origin.x + 3. * scale.x, origin.y + 2. * scale.y);
    client.sync(&mut server);
    let serial = enter(&events);
    take(&events);
    manager.warp_pointer(&child, &pointer, 2.5, 2., serial);
    client.sync(&mut server);
    let position = server.cursor_position().unwrap();
    assert!((position.x - (origin.x + 4.5 * scale.x)).abs() < 0.001);
    assert!((position.y - (origin.y + 3. * scale.y)).abs() < 0.001);
    let received = take(&events);
    let [Event::Motion(x, y), Event::Frame] = received.as_slice() else {
        panic!("expected one framed motion, received {received:?}");
    };
    // The animated transform round trip can cross one 24.8 fixed-point step.
    assert!((*x - 2.5).abs() <= 1. / 256.);
    assert_eq!(*y, 2.);
    manager.warp_pointer(&child, &pointer, 4., 2., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some(position));
    assert!(
        take(&events).is_empty(),
        "viewport destination bounds define the surface extent"
    );
}

#[test]
fn warp_cannot_reuse_focus_after_pause_unmap_output_removal_or_session_lock() {
    let mut server = server();
    server.enable_session_lock();
    let mut client = TestClient::connect(&mut server);
    let manager = bind_manager(&mut client, &mut server);
    let (native, image, _) = app(&mut client, &mut server, 0);
    let (pointer, events) = bind(&mut client, &mut server);
    motion(&mut server, 2., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    server.set_input_active(false);
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.state.pointer.current_location(), (2., 2.).into());
    server.set_input_active(true);
    motion(&mut server, 2., 2.);
    client.sync(&mut server);
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));

    let serial = enter(&events);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    native.map(&mut client, &mut server, &image);
    motion(&mut server, 2., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    let mut locker = session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.state.pointer.current_location(), (2., 2.).into());
    locker.confirm(&mut server);
    let lock_manager = bind_manager(&mut locker.client, &mut server);
    let (lock_pointer, lock_events) = bind(&mut locker.client, &mut server);
    motion(&mut server, 2., 2.);
    locker.client.sync(&mut server);
    let lock_serial = enter(&lock_events);
    lock_manager.warp_pointer(&locker.surface, &lock_pointer, 4., 4., lock_serial);
    locker.client.sync(&mut server);
    assert_eq!(server.cursor_position(), Some((2., 2.).into()));
    locker.unlock(&mut server);
    motion(&mut server, 2., 2.);
    client.sync(&mut server);
    let serial = enter(&events);
    server.remove_output(&server.output_identity().unwrap());
    manager.warp_pointer(&native.surface, &pointer, 4., 4., serial);
    client.sync(&mut server);
    assert_eq!(server.state.pointer.current_location(), (2., 2.).into());
}
