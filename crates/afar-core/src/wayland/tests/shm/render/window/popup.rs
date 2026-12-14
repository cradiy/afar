use super::*;
use smithay::backend::input::InputTime;
use wayland_client::protocol::wl_output;

mod grab;
mod tablet;

#[test]
fn a_popup_keeps_its_offscreen_scrolling_owner_awake_until_dismissal() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, id) = make_parent(&mut client, &mut server, &log, (0, 0));
    let positioner = positioner(&client, (2, 1), (8, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &positioner, &log);
    let image = solid(&client, (2, 1), 0xffffffff);
    popup.map(&mut client, &mut server, &image);
    let mapping = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: mapping,
                geometry: Rectangle::new((-8, 0).into(), (6, 3).into()),
                mode_origin: (-8, 0).into(),
            }]
        })
        .unwrap();
    client.sync(&mut server);
    let suspended = |native: &Native| {
        mode::latest(native)
            .2
            .contains(&(xdg_toplevel::State::Suspended as u32))
    };
    assert!(!suspended(&parent));
    let mut canvas = scene::Canvas::new((12, 6), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[13], 0xffffffff);
    popup.role.destroy();
    client.sync(&mut server);
    assert!(suspended(&parent));
    assert_eq!(canvas.draw(&server).0, [0xff000000; 72]);

    let replacement = Pop::new(&client, &parent.xdg, &positioner, &log);
    replacement.map(&mut client, &mut server, &image);
    assert!(!suspended(&parent));
    replacement.surface.attach(None, 0, 0);
    replacement.surface.commit();
    client.sync(&mut server);
    assert!(suspended(&parent));
}

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Configure(u32, i32, i32, i32, i32),
    Surface(u32, u32),
    Token(u32, u32),
    Done(u32),
    Enter(u32),
    Leave(u32),
}
pub(super) type Log = Arc<Mutex<Vec<Event>>>;
impl Dispatch<xdg_popup::XdgPopup, Log> for Probe {
    fn event(
        _: &mut Self,
        popup: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = popup.id().protocol_id();
        log.lock().unwrap().push(match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => Event::Configure(id, x, y, width, height),
            xdg_popup::Event::Repositioned { token } => Event::Token(id, token),
            xdg_popup::Event::PopupDone => Event::Done(id),
            _ => panic!("unexpected popup event"),
        });
    }
}
impl Dispatch<xdg_surface::XdgSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            log.lock()
                .unwrap()
                .push(Event::Surface(surface.id().protocol_id(), serial));
        }
    }
}
impl Dispatch<wl_surface::WlSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            wl_surface::Event::Enter { .. } => Event::Enter(surface.id().protocol_id()),
            wl_surface::Event::Leave { .. } => Event::Leave(surface.id().protocol_id()),
            _ => panic!("unexpected surface event"),
        });
    }
}
impl Dispatch<wl_registry::WlRegistry, Log> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Log,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "wl_output"
        {
            let _: wl_output::WlOutput = registry.bind(name, 4, qh, log.clone());
        }
    }
}
impl Dispatch<wl_output::WlOutput, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
fn take(log: &Log) -> Vec<Event> {
    std::mem::take(&mut *log.lock().unwrap())
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (12, 6).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
}
fn surface(client: &TestClient, log: &Log) -> wl_surface::WlSurface {
    client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), log.clone())
}
fn solid(client: &TestClient, size: (i32, i32), color: u32) -> TestBuffer {
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![color; (size.0 * size.1) as usize]);
    buffer
}
fn make_parent(
    client: &mut TestClient,
    server: &mut WaylandServer,
    log: &Log,
    location: (i32, i32),
) -> (Native, TestBuffer, WindowId) {
    let native = Native::on_surface(client, surface(client, log));
    let buffer = solid(client, (6, 3), 0xff0000ff);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, location.into());
    client.sync(server);
    (native, buffer, id)
}
fn positioner(
    client: &TestClient,
    size: (i32, i32),
    offset: (i32, i32),
    reactive: bool,
) -> xdg_positioner::XdgPositioner {
    let positioner = client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&client.queue.handle(), ());
    positioner.set_size(size.0, size.1);
    positioner.set_anchor_rect(0, 0, 1, 1);
    positioner.set_anchor(xdg_positioner::Anchor::BottomRight);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    positioner.set_offset(offset.0, offset.1);
    if reactive {
        positioner.set_reactive();
    }
    positioner
}
struct Pop {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    role: xdg_popup::XdgPopup,
    log: Log,
}
impl Pop {
    fn new(
        client: &TestClient,
        parent: &xdg_surface::XdgSurface,
        positioner: &xdg_positioner::XdgPositioner,
        log: &Log,
    ) -> Self {
        Self::on_surface(client, parent, positioner, log, surface(client, log))
    }
    fn on_surface(
        client: &TestClient,
        parent: &xdg_surface::XdgSurface,
        positioner: &xdg_positioner::XdgPositioner,
        log: &Log,
        surface: wl_surface::WlSurface,
    ) -> Self {
        let xdg = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &client.queue.handle(),
            log.clone(),
        );
        let role = xdg.get_popup(
            Some(parent),
            positioner,
            &client.queue.handle(),
            log.clone(),
        );
        Self {
            surface,
            xdg,
            role,
            log: log.clone(),
        }
    }
    fn id(&self, client: &TestClient, server: &WaylandServer) -> PopupId {
        let id = client.server_surface(server, &self.surface).id();
        server
            .popups()
            .find(|popup| popup.surface_id() == &id)
            .unwrap()
            .id()
            .clone()
    }
    fn serial(&self) -> u32 {
        self.log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| {
                if let Event::Surface(id, serial) = event {
                    (*id == self.xdg.id().protocol_id()).then_some(*serial)
                } else {
                    None
                }
            })
            .unwrap()
    }
    fn initial(&self, client: &mut TestClient, server: &mut WaylandServer) -> u32 {
        self.surface.commit();
        client.sync(server);
        self.serial()
    }
    fn map(&self, client: &mut TestClient, server: &mut WaylandServer, buffer: &TestBuffer) {
        let serial = self.initial(client, server);
        self.xdg.ack_configure(serial);
        buffer.attach(&self.surface);
        self.surface.commit();
        client.sync(server);
    }
}
fn configures(log: &Log) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::Configure(..)))
        .count()
}

#[test]
fn popup_pixels_and_input_follow_the_animated_parent_without_reconfiguring_the_popup() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, id) = make_parent(&mut client, &mut server, &log, (0, 1));
    let positioner = positioner(&client, (2, 1), (0, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &positioner, &log);
    let white = solid(&client, (2, 1), 0xffffffff);
    popup.map(&mut client, &mut server, &white);
    let pid = popup.id(&client, &server);
    let initial = server.popup_location(&pid).unwrap();
    let configurations = configures(&log);
    server.enable_motion();
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (4, 1).into(),
                size: Some((12, 3).into()),
            }]
        })
        .unwrap();
    assert_eq!(server.popup_location(&pid).unwrap(), initial);
    server.advance_motion(std::time::Instant::now() + Duration::from_millis(60));
    let origin = server.window(&id).unwrap().surface_origin();
    let position = server.popup_location(&pid).unwrap();
    let scale = server.window(&id).unwrap().content_scale().x;
    assert_eq!(scale, 1.0);
    assert!((position.x - initial.x * scale - origin.x).abs() < 0.001);
    let hit = server
        .window_under(position + smithay::utils::Point::from((0.5, 0.5)))
        .unwrap();
    assert_eq!(
        hit.surface,
        server.popup(&pid).unwrap().surface_id().clone()
    );
    let mut canvas = scene::Canvas::new((12, 6), (0, 0), 1.);
    let pixels = canvas.draw(&server).0;
    assert_eq!(
        pixels[position.y.round() as usize * 12 + position.x.round() as usize],
        0xffffffff
    );
    client.sync(&mut server);
    assert_eq!(configures(&log), configurations);
}

#[test]
fn popup_handshake_scene_coordinates_and_group_stacking_share_the_pointer_target() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _pbuffer, owner) = make_parent(&mut client, &mut server, &log, (2, 1));
    server.set_keyboard_focus(Some(&owner));
    let pos = positioner(&client, (3, 1), (1, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &pos, &log);
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    let serial = popup.initial(&mut client, &mut server);
    let id = popup.id(&client, &server);
    assert!(!server.popup(&id).unwrap().is_mapped());
    popup.xdg.ack_configure(serial);
    client.sync(&mut server);
    assert!(server.popup_location(&id).is_none());
    let image = solid(&client, (4, 2), 0xffffffff);
    popup.xdg.set_window_geometry(1, 1, 3, 1);
    image.attach(&popup.surface);
    popup.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.popup_location(&id), Some((4.0, 2.0).into()));
    assert_eq!(server.windows().len(), 1);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    server.pointer_motion((4.5, 2.5).into(), InputTime::now());
    client.sync(&mut server);
    assert!(matches!(
        &pointer::take(&events)[..],
        [pointer::Event::Enter(_, 1.5, 1.5, _), pointer::Event::Frame]
    ));
    assert_eq!(server.keyboard_focus(), Some(&owner));
    assert!(!server.begin_pointer_window_interaction(&owner, 0x110, InputTime::now(), None));
    let mut canvas = scene::Canvas::new((12, 6), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0[2 * 12 + 4], 0xffffffff);
    let updated = solid(&client, (4, 2), 0xff00ff00);
    updated.attach(&popup.surface);
    popup.surface.damage_buffer(0, 0, 4, 2);
    popup.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[2 * 12 + 4], 0xff00ff00);
    let child_pos = positioner(&client, (1, 1), (0, 0), false);
    let child = Pop::new(&client, &popup.xdg, &child_pos, &log);
    let child_image = solid(&client, (1, 1), 0xffff0000);
    child.map(&mut client, &mut server, &child_image);
    assert_eq!(canvas.draw(&server).0[3 * 12 + 5], 0xffff0000);
    let mut other = TestClient::connect(&mut server);
    let (_other, _buffer, other_id) = make_parent(&mut other, &mut server, &Log::default(), (4, 2));
    assert_eq!(
        server.window_under((4.5, 2.5).into()).unwrap().window,
        other_id
    );
    assert_eq!(canvas.draw(&server).0[2 * 12 + 4], 0xff0000ff);
    assert_eq!(server.keyboard_focus(), Some(&owner));
    server.raise_window(&owner);
    assert_eq!(
        server.window_under((4.5, 2.5).into()).unwrap().surface,
        client.server_surface(&server, &popup.surface).id()
    );
}

#[test]
fn rounded_parent_corners_do_not_clip_a_popup_or_its_input_target() {
    let mut server = server();
    server.set_appearance(crate::wayland::Appearance {
        corner_radius: 12,
        ..Default::default()
    });
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _buffer, owner) = make_parent(&mut client, &mut server, &log, (2, 1));
    assert!(server.window_under((2.1, 1.1).into()).is_none());
    let pos = positioner(&client, (3, 2), (-1, -1), false);
    let popup = Pop::new(&client, &parent.xdg, &pos, &log);
    let image = solid(&client, (3, 2), 0xffffffff);
    popup.map(&mut client, &mut server, &image);
    let hit = server.window_under((2.1, 1.1).into()).unwrap();
    assert_eq!(hit.window, owner);
    assert_eq!(
        hit.surface,
        client.server_surface(&server, &popup.surface).id()
    );
    let mut canvas = scene::Canvas::new((12, 6), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[12 + 2], 0xffffffff);
}

#[test]
fn positioner_flip_slide_and_resize_constraints_produce_exact_configure_geometry() {
    use xdg_positioner::ConstraintAdjustment as C;
    for (flags, offset, expected, size) in [
        (C::FlipX | C::FlipY, (0, 0), (8.0, 3.0), (3, 2)),
        (C::SlideX | C::SlideY, (0, 0), (9.0, 4.0), (3, 2)),
        (C::ResizeX | C::ResizeY, (-1, -1), (11.0, 5.0), (1, 1)),
    ] {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _buffer, _id) = make_parent(&mut client, &mut server, &log, (10, 4));
        let pos = positioner(&client, (3, 2), offset, false);
        pos.set_anchor_rect(1, 1, 1, 1);
        pos.set_constraint_adjustment(flags);
        let popup = Pop::new(&client, &parent.xdg, &pos, &log);
        let image = solid(&client, size, 0xffffffff);
        popup.map(&mut client, &mut server, &image);
        let id = popup.id(&client, &server);
        assert_eq!(server.popup_location(&id), Some(expected.into()));
        assert_eq!(
            server.popup(&id).unwrap().geometry().unwrap().size,
            size.into()
        );
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event,Event::Configure(_,_,_,w,h) if (*w,*h)==size))
        );
    }
}

#[test]
fn reactive_updates_are_coalesced_and_visual_geometry_waits_for_commit() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _buffer, owner) = make_parent(&mut client, &mut server, &log, (0, 0));
    let pos = positioner(&client, (3, 1), (0, 0), true);
    pos.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::SlideX);
    let popup = Pop::new(&client, &parent.xdg, &pos, &log);
    let image = solid(&client, (3, 1), 0xffffffff);
    popup.map(&mut client, &mut server, &image);
    let id = popup.id(&client, &server);
    let initial = configures(&log);
    server.place_window(&owner, (10, 0).into());
    client.sync(&mut server);
    let first = popup.serial();
    assert_eq!(configures(&log), initial + 1);
    for x in 0..100 {
        server.place_window(&owner, (6 + x % 6, 0).into());
    }
    server.place_window(&owner, (9, 0).into());
    client.sync(&mut server);
    assert_eq!(configures(&log), initial + 1);
    assert_eq!(server.popup_location(&id), Some((10.0, 1.0).into()));
    popup.xdg.ack_configure(first);
    client.sync(&mut server);
    let latest = popup.serial();
    assert_ne!(first, latest);
    assert_eq!(configures(&log), initial + 2);
    assert_eq!(server.popup_location(&id), Some((10.0, 1.0).into()));
    popup.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.popup_location(&id), Some((8.0, 1.0).into()));
    popup.xdg.ack_configure(latest);
    client.sync(&mut server);
    assert_eq!(server.popup_location(&id), Some((8.0, 1.0).into()));
    popup.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.popup_location(&id), Some((9.0, 1.0).into()));
    // Geometry changed by the compositor must not turn an old anchor into a client error.
    parent.xdg.set_window_geometry(0, 0, 1, 1);
    parent.surface.commit();
    client.sync(&mut server);
    assert!(client.connection.protocol_error().is_none());
}

#[test]
fn reposition_tokens_keep_wire_order_and_skip_superseded_pending_requests() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _buffer, owner) = make_parent(&mut client, &mut server, &log, (0, 0));
    let pos = positioner(&client, (2, 1), (0, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &pos, &log);
    let image = solid(&client, (2, 1), 0xffffffff);
    popup.map(&mut client, &mut server, &image);
    let id = popup.id(&client, &server);
    let initial = configures(&log);
    server.place_window(&owner, (1, 0).into());
    client.sync(&mut server);
    assert_eq!(configures(&log), initial);
    assert_eq!(server.popup_location(&id), Some((2.0, 1.0).into()));
    take(&log);
    let next = positioner(&client, (2, 1), (2, 0), false);
    popup.role.reposition(&next, 10);
    client.sync(&mut server);
    let first = popup.serial();
    let wire = take(&log);
    assert!(
        matches!(&wire[..],[Event::Token(_,10),Event::Configure(_,3,1,2,1),Event::Surface(_,s)]if *s==first)
    );
    let skipped = positioner(&client, (2, 1), (3, 0), false);
    let last = positioner(&client, (2, 1), (4, 0), false);
    popup.role.reposition(&skipped, 11);
    popup.role.reposition(&last, 12);
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    popup.xdg.ack_configure(first);
    client.sync(&mut server);
    let latest = popup.serial();
    assert!(
        matches!(&take(&log)[..],[Event::Token(_,12),Event::Configure(_,5,1,2,1),Event::Surface(_,s)]if *s==latest)
    );
    assert_eq!(server.popup_location(&id), Some((2.0, 1.0).into()));
    popup.xdg.ack_configure(latest);
    popup.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.popup_location(&id), Some((6.0, 1.0).into()));
}

#[test]
fn reposition_before_first_map_coalesces_and_maps_without_dismissal() {
    use smithay::backend::input::ButtonState;
    use wayland_client::protocol::wl_pointer;

    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
    let (_pointer, pe) = pointer::bind(&mut client, &mut server);
    server.pointer_motion((1.0, 1.0).into(), InputTime::now());
    server.pointer_button(0x111, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    let grab_serial = pointer::take(&pe)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Button(_, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    take(&log);

    // 1. Qt6/Telegram flow: get_popup -> grab -> initial empty commit -> reposition before first buffer.
    let initial_pos = positioner(&client, (2, 1), (0, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &initial_pos, &log);
    popup
        .role
        .grab(client.probe.seat.as_ref().unwrap(), grab_serial);
    let first = popup.initial(&mut client, &mut server);
    let role_id = popup.role.id().protocol_id();
    assert!(matches!(
        &take(&log)[..],
        [Event::Configure(id, 1, 1, 2, 1), Event::Surface(_, s)] if *id == role_id && *s == first
    ));

    let skipped = positioner(&client, (2, 1), (2, 0), false);
    let final_pos = positioner(&client, (2, 1), (4, 0), false);
    popup.role.reposition(&skipped, 1);
    popup.role.reposition(&final_pos, 2);
    client.sync(&mut server);
    assert!(take(&log).is_empty());

    popup.xdg.ack_configure(first);
    client.sync(&mut server);
    let second = popup.serial();
    assert!(matches!(
        &take(&log)[..],
        [Event::Token(t_id, 2), Event::Configure(c_id, 5, 1, 2, 1), Event::Surface(_, s)]
            if *t_id == role_id && *c_id == role_id && *s == second
    ));

    let id = popup.id(&client, &server);
    let image = solid(&client, (2, 1), 0xffffffff);
    popup.xdg.ack_configure(second);
    image.attach(&popup.surface);
    popup.surface.commit();
    client.sync(&mut server);
    assert!(server.popup(&id).unwrap().is_mapped());
    assert_eq!(server.popup_location(&id), Some((5.0, 1.0).into()));
    assert!(server.state.popup_grab.is_some());

    server.pointer_button(0x111, ButtonState::Released, InputTime::now());
    popup.role.destroy();
    client.sync(&mut server);
    assert!(server.state.popup_grab.is_none());

    // 2. Reposition queued before the initial empty commit is emitted on that commit.
    take(&log);
    let early = Pop::new(&client, &parent.xdg, &initial_pos, &log);
    let early_role = early.role.id().protocol_id();
    early.role.reposition(&skipped, 7);
    early.role.reposition(&final_pos, 8);
    client.sync(&mut server);
    assert!(take(&log).is_empty());

    let early_serial = early.initial(&mut client, &mut server);
    assert!(matches!(
        &take(&log)[..],
        [Event::Token(t_id, 8), Event::Configure(c_id, 5, 1, 2, 1), Event::Surface(_, s)]
            if *t_id == early_role && *c_id == early_role && *s == early_serial
    ));
    let early_id = early.id(&client, &server);
    early.xdg.ack_configure(early_serial);
    image.attach(&early.surface);
    early.surface.commit();
    client.sync(&mut server);
    assert!(server.popup(&early_id).unwrap().is_mapped());
    assert_eq!(server.popup_location(&early_id), Some((5.0, 1.0).into()));
}

#[test]
fn parent_host_and_output_lifecycles_dismiss_nested_popups_once_in_reverse_order() {
    for case in 0..8 {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
        let pos = positioner(&client, (3, 2), (0, 0), false);
        let popup = Pop::new(&client, &parent.xdg, &pos, &log);
        let image = solid(&client, (3, 2), 0xffffffff);
        popup.map(&mut client, &mut server, &image);
        let child_pos = positioner(&client, (1, 1), (0, 0), false);
        let child = Pop::new(&client, &popup.xdg, &child_pos, &log);
        let child_image = solid(&client, (1, 1), 0xffff0000);
        child.map(&mut client, &mut server, &child_image);
        let mut healthy = TestClient::connect(&mut server);
        let (_healthy, _hb, hid) = make_parent(&mut healthy, &mut server, &Log::default(), (8, 0));
        let (_pointer, _events) = pointer::bind(&mut client, &mut server);
        server.pointer_motion((2.5, 2.5).into(), InputTime::now());
        client.sync(&mut server);
        let popup_surface = server
            .popup(&popup.id(&client, &server))
            .unwrap()
            .surface_id()
            .clone();
        let child_surface = server
            .popup(&child.id(&client, &server))
            .unwrap()
            .surface_id()
            .clone();
        assert_eq!(server.pointer_focus(), Some(child_surface.clone()));
        take(&log);
        match case {
            0 => {
                parent.surface.attach(None, 0, 0);
                parent.surface.commit();
            }
            1 => parent.top.destroy(),
            2 => parent.surface.destroy(),
            3 => popup.surface.destroy(),
            4 => {
                server.set_input_active(false);
            }
            5 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            6 => {
                server.close_input();
            }
            _ => {
                client.disconnect(&mut server);
            }
        }
        if case != 7 {
            client.sync(&mut server);
            let dones: Vec<_> = take(&log)
                .into_iter()
                .filter(|event| matches!(event, Event::Done(_)))
                .collect();
            assert_eq!(
                dones,
                [
                    Event::Done(child.role.id().protocol_id()),
                    Event::Done(popup.role.id().protocol_id())
                ],
                "case {case}"
            );
        }
        assert!(server.popups().all(|popup| !popup.is_mapped()));
        assert_ne!(server.pointer_focus(), Some(child_surface));
        assert_ne!(server.pointer_focus(), Some(popup_surface));
        healthy.sync(&mut server);
        assert!(server.window(&hid).unwrap().is_mapped());
    }
}

#[test]
fn parent_subsurface_changes_retire_reactive_popups_with_invalid_anchors() {
    for case in 0..3 {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
        let child = surface(&client, &log);
        let sub = client.subsurface(&child, &parent.surface);
        sub.set_position(6, 0);
        let extension = solid(&client, (2, 1), 0xffffffff);
        extension.attach(&child);
        child.commit();
        parent.surface.commit();
        sub.set_desync();
        client.sync(&mut server);
        let pos = positioner(&client, (1, 1), (0, 0), true);
        pos.set_anchor_rect(7, 0, 1, 1);
        let popup = Pop::new(&client, &parent.xdg, &pos, &log);
        let image = solid(&client, (1, 1), 0xffffffff);
        popup.map(&mut client, &mut server, &image);
        let id = popup.id(&client, &server);
        assert!(server.popup(&id).unwrap().is_mapped());
        take(&log);
        match case {
            0 => {
                child.attach(None, 0, 0);
                child.commit();
            }
            1 => child.destroy(),
            _ => sub.destroy(),
        }
        client.sync(&mut server);
        assert!(!server.popup(&id).unwrap().is_mapped(), "case {case}");
        assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
        assert!(client.connection.protocol_error().is_none());
    }
}

#[test]
fn grabs_are_denied_before_map_and_out_of_range_geometry_cannot_break_other_clients() {
    for case in 0..3 {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
        let mut healthy = TestClient::connect(&mut server);
        let (_healthy, _hb, hid) = make_parent(&mut healthy, &mut server, &Log::default(), (8, 0));
        let pos = positioner(
            &client,
            (2, 1),
            if case == 1 { (i32::MAX, 0) } else { (0, 0) },
            false,
        );
        if case == 2 {
            pos.set_anchor_rect(6, 0, 1, 1);
        }
        let popup = Pop::new(&client, &parent.xdg, &pos, &log);
        if case == 0 {
            popup.role.grab(client.probe.seat.as_ref().unwrap(), 1);
        }
        popup.surface.commit();
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        if case == 2 {
            assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
            assert_eq!(
                client.connection.protocol_error().unwrap().code,
                xdg_wm_base::Error::InvalidPositioner as u32
            );
        } else {
            client.sync(&mut server);
            assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
            assert!(server.popups().all(|popup| !popup.is_mapped()));
        }
        healthy.sync(&mut server);
        assert!(server.window(&hid).unwrap().is_mapped());
    }
}

#[test]
fn incomplete_and_extreme_positioners_cannot_break_other_clients() {
    for case in 0..4 {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
        let mut healthy = TestClient::connect(&mut server);
        let (_healthy, _hb, hid) = make_parent(&mut healthy, &mut server, &Log::default(), (8, 0));
        let empty = client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .create_positioner(&client.queue.handle(), ());
        let pos = positioner(&client, (1, 1), (0, 0), false);
        if case == 2 {
            pos.set_anchor_rect(i32::MAX, 0, 1, 1);
        } else if case == 3 {
            pos.set_offset(i32::MIN, 0);
            pos.set_anchor(xdg_positioner::Anchor::TopLeft);
            pos.set_gravity(xdg_positioner::Gravity::TopLeft);
        }
        let popup = Pop::new(
            &client,
            &parent.xdg,
            if case == 0 { &empty } else { &pos },
            &log,
        );
        if case == 1 {
            let image = solid(&client, (1, 1), 0xffffffff);
            popup.map(&mut client, &mut server, &image);
            take(&log);
            popup.role.reposition(&empty, 99);
        } else {
            popup.surface.commit();
        }
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        if case == 3 {
            client.sync(&mut server);
            assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
        } else {
            assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
            assert_eq!(
                client.connection.protocol_error().unwrap().code,
                xdg_wm_base::Error::InvalidPositioner as u32
            );
        }
        healthy.sync(&mut server);
        assert!(server.window(&hid).unwrap().is_mapped());
    }
}

#[test]
fn destroying_a_non_topmost_popup_is_an_error_only_for_its_owner() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
    let pos = positioner(&client, (2, 1), (0, 0), false);
    let first = Pop::new(&client, &parent.xdg, &pos, &log);
    let image = solid(&client, (2, 1), 0xffffffff);
    first.map(&mut client, &mut server, &image);
    let second = Pop::new(&client, &parent.xdg, &pos, &log);
    second.map(&mut client, &mut server, &image);
    let mut healthy = TestClient::connect(&mut server);
    first.role.destroy();
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
    let error = client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, "xdg_wm_base");
    assert_eq!(error.code, xdg_wm_base::Error::NotTheTopmostPopup as u32);
    healthy.sync(&mut server);
}

fn compose_popup(
    server: &WaylandServer,
    renderer: &mut PixmanRenderer,
    id: &PopupId,
) -> (
    Vec<crate::wayland::SceneElement<PixmanRenderer>>,
    Vec<FrameCallbacks>,
    FrameCallbacks,
) {
    use crate::composition::{OutputCompositor, OutputGeometry};
    let elements = server
        .scene_render_elements(renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, (12, 6).into())
        .unwrap();
    let mut target = renderer.bind(&mut image).unwrap();
    let mut output = OutputCompositor::new(OutputGeometry {
        size: (12, 6).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let result = output
        .render(
            renderer,
            &mut target,
            0,
            &elements,
            Color32F::new(0.0, 0.0, 0.0, 1.0),
        )
        .unwrap();
    result.sync.wait().unwrap();
    let first = server.capture_scene_frame_callbacks(None, &result.states);
    let second =
        server.capture_frame_callbacks(server.popup(id).unwrap().surface_id(), &result.states);
    (elements, first, second)
}

#[test]
fn popup_subsurfaces_share_output_and_pacing_but_old_roles_cannot_reuse_frame_snapshots() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _buffer, _owner) = make_parent(&mut client, &mut server, &log, (0, 0));
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), log.clone());
    client.sync(&mut server);
    let pos = positioner(&client, (2, 1), (0, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &pos, &log);
    popup.xdg.set_window_geometry(0, 0, 2, 1);
    let image = solid(&client, (2, 1), 0xffffffff);
    popup.map(&mut client, &mut server, &image);
    let child = surface(&client, &log);
    let sub = client.subsurface(&child, &popup.surface);
    sub.set_position(-1, 0);
    let child_image = solid(&client, (1, 1), 0xffff0000);
    let root_done = Arc::new(AtomicBool::new(false));
    let child_done = Arc::new(AtomicBool::new(false));
    popup
        .surface
        .frame(&client.queue.handle(), root_done.clone());
    child.frame(&client.queue.handle(), child_done.clone());
    child_image.attach(&child);
    child.commit();
    popup.surface.commit();
    client.sync(&mut server);
    let members = take(&log);
    assert!(members.contains(&Event::Enter(popup.surface.id().protocol_id())));
    assert!(members.contains(&Event::Enter(child.id().protocol_id())));
    let mut canvas = scene::Canvas::new((12, 6), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0[12], 0xffff0000);
    let id = popup.id(&client, &server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let (elements, callbacks, _) = compose_popup(&server, &mut renderer, &id);
    assert_eq!(
        callbacks
            .into_iter()
            .map(|callbacks| server.send_frame_callbacks(callbacks, Duration::from_millis(1)))
            .sum::<usize>(),
        2
    );
    client.sync(&mut server);
    assert!(root_done.load(Ordering::Relaxed));
    assert!(child_done.load(Ordering::Relaxed));
    drop(elements);
    let old_done = Arc::new(AtomicBool::new(false));
    popup
        .surface
        .frame(&client.queue.handle(), old_done.clone());
    popup.surface.commit();
    client.sync(&mut server);
    let (old_scene, after_hide, after_reuse) = compose_popup(&server, &mut renderer, &id);
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    assert_eq!(
        after_hide
            .into_iter()
            .map(|callbacks| server.send_frame_callbacks(callbacks, Duration::from_millis(2)))
            .sum::<usize>(),
        0
    );
    assert!(!old_done.load(Ordering::Relaxed));
    let leaves = take(&log);
    assert!(leaves.contains(&Event::Leave(child.id().protocol_id())));
    assert!(leaves.contains(&Event::Leave(popup.surface.id().protocol_id())));
    popup.role.destroy();
    popup.xdg.destroy();
    popup.surface.attach(None, 0, 0);
    popup.surface.commit();
    client.sync(&mut server);
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (12, 6).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    client.sync(&mut server);
    let fresh = Pop::on_surface(&client, &parent.xdg, &pos, &log, popup.surface.clone());
    fresh.xdg.set_window_geometry(0, 0, 2, 1);
    let new_image = solid(&client, (2, 1), 0xff00ff00);
    let new_done = Arc::new(AtomicBool::new(false));
    fresh
        .surface
        .frame(&client.queue.handle(), new_done.clone());
    fresh.map(&mut client, &mut server, &new_image);
    let new_id = fresh.id(&client, &server);
    assert_ne!(id, new_id);
    assert_eq!(
        server.send_frame_callbacks(after_reuse, Duration::from_millis(3)),
        0
    );
    assert!(!new_done.load(Ordering::Relaxed));
    let (new_scene, current, _) = compose_popup(&server, &mut renderer, &new_id);
    assert_eq!(
        current
            .into_iter()
            .map(|callbacks| server.send_frame_callbacks(callbacks, Duration::from_millis(4)))
            .sum::<usize>(),
        2
    );
    client.sync(&mut server);
    assert!(new_done.load(Ordering::Relaxed));
    assert!(old_done.load(Ordering::Relaxed));
    assert_eq!(image.releases(), 0);
    drop(old_scene);
    client.sync(&mut server);
    assert_eq!(image.releases(), 1);
    drop(new_scene);
}
