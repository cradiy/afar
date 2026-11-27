use super::*;
use super::{
    keyboard::{self, Event as KeyEvent},
    scene::Canvas,
};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_client::protocol::wl_output;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

mod fullscreen;
mod popup_focus;

#[derive(Default)]
struct Globals {
    shell: Option<shell::ZwlrLayerShellV1>,
    name: Option<u32>,
    output: Option<wl_output::WlOutput>,
}
type Registry = Arc<Mutex<Globals>>;
#[derive(Default)]
struct Events {
    configures: Vec<(u32, u32, u32)>,
    closed: usize,
    output: Vec<bool>,
    popup_serials: Vec<u32>,
    popup_done: usize,
}
type Log = Arc<Mutex<Events>>;
impl Dispatch<wl_registry::WlRegistry, Registry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Registry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut log = log.lock().unwrap();
            match interface.as_str() {
                "zwlr_layer_shell_v1" => {
                    assert_eq!(version, 5);
                    log.name = Some(name);
                    log.shell = Some(registry.bind(name, 5, qh, ()));
                }
                "wl_output" => log.output = Some(registry.bind(name, 4, qh, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: shell::ZwlrLayerShellV1);
impl Dispatch<xdg_popup::XdgPopup, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::PopupDone = event {
            log.lock().unwrap().popup_done += 1;
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            log.lock().unwrap().popup_serials.push(serial);
        }
    }
}
impl Dispatch<layer::ZwlrLayerSurfaceV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            layer::Event::Configure {
                serial,
                width,
                height,
            } => log.configures.push((serial, width, height)),
            layer::Event::Closed => log.closed += 1,
            _ => unreachable!(),
        }
    }
}
impl Dispatch<wl_surface::WlSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { .. } => log.lock().unwrap().output.push(true),
            wl_surface::Event::Leave { .. } => log.lock().unwrap().output.push(false),
            _ => unreachable!(),
        }
    }
}

pub(super) struct Shell {
    pub client: TestClient,
    globals: Registry,
}
impl Shell {
    pub fn new(server: &mut WaylandServer) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let mut client = TestClient::from_sockets(server, server_socket, socket);
        let globals = Registry::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        Self { client, globals }
    }
    pub fn layer(
        &self,
        depth: shell::Layer,
        size: (u32, u32),
        anchor: layer::Anchor,
        zone: i32,
        keys: layer::KeyboardInteractivity,
    ) -> Surface {
        let log = Log::default();
        let surface = self
            .client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&self.client.queue.handle(), log.clone());
        let role = self
            .globals
            .lock()
            .unwrap()
            .shell
            .as_ref()
            .unwrap()
            .get_layer_surface(
                &surface,
                None,
                depth,
                "test".into(),
                &self.client.queue.handle(),
                log.clone(),
            );
        role.set_size(size.0, size.1);
        role.set_anchor(anchor);
        role.set_exclusive_zone(zone);
        role.set_keyboard_interactivity(keys);
        Surface { surface, role, log }
    }
}
pub(super) struct Surface {
    pub surface: wl_surface::WlSurface,
    pub role: layer::ZwlrLayerSurfaceV1,
    log: Log,
}
impl Surface {
    pub fn map(
        &self,
        shell: &mut Shell,
        server: &mut WaylandServer,
        size: (i32, i32),
        color: u32,
    ) -> TestBuffer {
        self.surface.commit();
        shell.client.sync(server);
        self.role
            .ack_configure(self.log.lock().unwrap().configures.last().unwrap().0);
        let buffer = shell
            .client
            .buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
        write_pixels(&buffer.file, 0, &vec![color; (size.0 * size.1) as usize]);
        buffer.attach(&self.surface);
        self.surface.commit();
        shell.client.sync(server);
        buffer
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (12, 8).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (10, 20).into(),
        },
    );
    server
}
fn app(server: &mut WaylandServer) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(12, 8, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &[0xff0000ff; 96]);
    native.map(&mut client, server, &buffer);
    let id = native.id(server, &client);
    server.place_window(&id, (10, 20).into());
    server.set_keyboard_focus(Some(&id));
    client.sync(server);
    (client, native, buffer, id)
}

#[test]
fn layer_stack_input_regions_and_fractional_output_placement_agree_with_rendering() {
    let mut server = server();
    server.state.set_touch_available(true);
    let (_app, _native, _image, id) = app(&mut server);
    let mut shell = Shell::new(&mut server);
    let bottom = shell.layer(
        shell::Layer::Bottom,
        (0, 0),
        layer::Anchor::all(),
        -1,
        layer::KeyboardInteractivity::None,
    );
    let _bottom = bottom.map(&mut shell, &mut server, (12, 8), 0xffff0000);
    let top = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    let _top = top.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    let overlay = shell.layer(
        shell::Layer::Overlay,
        (2, 2),
        layer::Anchor::Bottom | layer::Anchor::Right,
        -1,
        layer::KeyboardInteractivity::None,
    );
    let _overlay = overlay.map(&mut shell, &mut server, (2, 2), 0xffffffff);
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[0], 0xff00ff00);
    assert_eq!(pixels[24], 0xff0000ff);
    assert_eq!(pixels[95], 0xffffffff);
    assert_eq!(
        server.output_work_area().unwrap(),
        Rectangle::new((10, 22).into(), (12, 6).into())
    );
    assert!(server.window_under((10.5, 20.5).into()).is_none());
    assert_eq!(server.window_under((10.5, 22.5).into()).unwrap().window, id);
    let (_pointer, pointer) = pointer::bind(&mut shell.client, &mut server);
    let (_touch, touch) = touch::bind(&mut shell.client, &mut server);
    server.pointer_motion((20.5, 26.5).into(), InputTime::now());
    server
        .state
        .touch_down(Some(0).into(), (20.5, 26.5).into(), InputTime::now());
    server.state.touch_frame();
    shell.client.sync(&mut server);
    assert!(pointer::take(&pointer).iter().any(|event| matches!(event, pointer::Event::Enter(surface, 0.5, 0.5, _) if *surface == overlay.surface.id().protocol_id())));
    assert!(
        matches!(touch::take(&touch).as_slice(), [touch::Event::Down(surface, 0, 0.5, 0.5, _), touch::Event::Frame] if *surface == overlay.surface.id().protocol_id())
    );
    touch::up(&mut server, 0);
    server.state.touch_frame();
    let empty = shell
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&shell.client.queue.handle(), ());
    overlay.surface.set_input_region(Some(&empty));
    overlay.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(server.window_under((20.5, 26.5).into()).unwrap().window, id);
    let mut configuration = server.output_configuration().unwrap();
    configuration.size = (18, 12).into();
    configuration.scale = 1.5;
    server.configure_output(&server.output_identity().unwrap(), configuration);
    shell.client.sync(&mut server);
    let mut canvas = Canvas::new((18, 12), (10, 20), 1.5);
    assert_eq!(canvas.draw(&server).0[215], 0xffffffff);
    assert!(top.log.lock().unwrap().output.contains(&true));
}

#[test]
fn exclusive_keyboard_priority_restores_window_focus_and_on_demand_focus_remains_user_releasable() {
    let mut server = server();
    let (mut app, _native, _buffer, id) = app(&mut server);
    let (_keyboard, app_keys) = keyboard::bind(&mut app, &mut server);
    let mut shell = Shell::new(&mut server);
    let (_keyboard, keys) = keyboard::bind(&mut shell.client, &mut server);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::Exclusive,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    keyboard::take(&keys);
    keyboard::take(&app_keys);
    assert!(server.keyboard_focus().is_none());
    assert!(!server.set_keyboard_focus(Some(&id)));
    keyboard::key(&mut server, 30, KeyState::Pressed, 1);
    keyboard::key(&mut server, 30, KeyState::Released, 2);
    shell.client.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        keyboard::take(&keys)
            .iter()
            .filter(|event| matches!(event, KeyEvent::Key(30, _, _, _)))
            .count(),
        2
    );
    assert!(
        keyboard::take(&app_keys)
            .iter()
            .all(|event| !matches!(event, KeyEvent::Key(..)))
    );
    let overlay = shell.layer(
        shell::Layer::Overlay,
        (2, 2),
        layer::Anchor::Bottom | layer::Anchor::Right,
        -1,
        layer::KeyboardInteractivity::Exclusive,
    );
    let _overlay = overlay.map(&mut shell, &mut server, (2, 2), 0xffffffff);
    assert_eq!(
        server.state.keyboard.current_focus().unwrap().id(),
        shell.client.server_surface(&server, &overlay.surface).id()
    );
    overlay.role.destroy();
    overlay.surface.destroy();
    shell.client.sync(&mut server);
    assert_eq!(
        server.state.keyboard.current_focus().unwrap().id(),
        shell.client.server_surface(&server, &panel.surface).id()
    );
    panel
        .role
        .set_keyboard_interactivity(layer::KeyboardInteractivity::OnDemand);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert!(server.set_keyboard_focus(Some(&id)));
    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    server.pointer_button(272, ButtonState::Pressed, InputTime::now());
    server.pointer_button(272, ButtonState::Released, InputTime::now());
    shell.client.sync(&mut server);
    assert!(server.keyboard_focus().is_none());
    panel.surface.attach(None, 0, 0);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&id));
}

#[test]
fn unmapping_and_output_retirement_release_reservations_and_cannot_reuse_old_mapping_callbacks() {
    let mut server = server();
    let mut shell = Shell::new(&mut server);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    let _image = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    let events = Arc::new(Mutex::new(Vec::new()));
    shell.client.request_frame(&panel.surface, 1, &events);
    panel.surface.commit();
    shell.client.sync(&mut server);
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    let (_, _, states) = canvas.render(&server);
    let captured = server.capture_scene_frame_callbacks(None, &states);
    panel.surface.attach(None, 0, 0);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(server.output_work_area().unwrap().size, (12, 8).into());
    panel.role.set_size(0, 2);
    panel
        .role
        .set_anchor(layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right);
    panel.role.set_exclusive_zone(2);
    let _remapped = panel.map(&mut shell, &mut server, (12, 2), 0xffff0000);
    for callbacks in captured {
        assert_eq!(
            server.send_frame_callbacks(callbacks, Duration::from_millis(5)),
            0
        );
    }
    assert!(events.lock().unwrap().is_empty());
    assert!(canvas.draw_frame(&mut server).contains(&0xffff0000));
    shell.client.sync(&mut server);
    assert_eq!(events.lock().unwrap().len(), 1);
    server.remove_output(&server.output_identity().unwrap());
    shell.client.sync(&mut server);
    assert_eq!(panel.log.lock().unwrap().closed, 1);
    assert!(panel.log.lock().unwrap().output.contains(&false));
    assert!(server.output_work_area().is_none());
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (12, 8).into(),
            refresh_millihertz: 0,
            scale: 1.,
            location: (10, 20).into(),
        },
    );
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff000000)
    );
    shell.client.disconnect(&mut server);
    assert!(server.state.layers.surfaces.is_empty());
}

#[test]
fn a_reconnected_shell_replaces_reservations_and_exclusive_focus_without_remapping_apps() {
    let mut server = server();
    let (mut client, _native, _image, id) = app(&mut server);
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    for _ in 0..2 {
        let mut shell = Shell::new(&mut server);
        let panel = shell.layer(
            shell::Layer::Overlay,
            (0, 2),
            layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
            2,
            layer::KeyboardInteractivity::Exclusive,
        );
        let _buffer = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
        client.sync(&mut server);
        assert_eq!(server.output_work_area().unwrap().size, (12, 6).into());
        assert!(server.keyboard_focus().is_none());
        assert_eq!(
            server.state.keyboard.current_focus().unwrap().id(),
            shell.client.server_surface(&server, &panel.surface).id()
        );
        keyboard::take(&keys);
        shell.client.disconnect(&mut server);
        client.sync(&mut server);
        assert_eq!(server.output_work_area().unwrap().size, (12, 8).into());
        assert!(server.state.layers.surfaces.is_empty());
        assert_eq!(server.keyboard_focus(), Some(&id));
        assert!(keyboard::take(&keys).iter().any(|event| matches!(
            event, keyboard::Event::Enter(_, held, _) if held.is_empty()
        )));
        keyboard::key(&mut server, 30, KeyState::Pressed, 1);
        keyboard::key(&mut server, 30, KeyState::Released, 2);
        client.sync(&mut server);
        assert_eq!(
            keyboard::take(&keys)
                .iter()
                .filter(|event| matches!(event, keyboard::Event::Key(30, _, _, _)))
                .count(),
            2
        );
    }
}

#[test]
fn layer_popups_map_above_their_parent_and_retire_with_its_mapping() {
    for interactivity in [
        layer::KeyboardInteractivity::OnDemand,
        layer::KeyboardInteractivity::None,
    ] {
        let mut server = server();
        let (mut app_client, native, _buffer, app_id) = app(&mut server);
        let (_keyboard, keys) = keyboard::bind(&mut app_client, &mut server);
        let mut shell = Shell::new(&mut server);
        let panel = shell.layer(
            shell::Layer::Top,
            (0, 2),
            layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
            2,
            interactivity,
        );
        let _image = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
        let (_pointer, input) = pointer::bind(&mut shell.client, &mut server);
        server.pointer_motion((10.5, 20.5).into(), InputTime::now());
        server.pointer_button(272, ButtonState::Pressed, InputTime::now());
        shell.client.sync(&mut server);
        let serial = pointer::take(&input)
            .into_iter()
            .find_map(|event| match event {
                pointer::Event::Button(
                    272,
                    wayland_client::protocol::wl_pointer::ButtonState::Pressed,
                    serial,
                ) => Some(serial),
                _ => None,
            })
            .unwrap();
        let events = Log::default();
        let popup_surface = shell
            .client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&shell.client.queue.handle(), Log::default());
        let xdg = shell.client.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &popup_surface,
            &shell.client.queue.handle(),
            events.clone(),
        );
        let positioner = shell
            .client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .create_positioner(&shell.client.queue.handle(), ());
        positioner.set_size(2, 2);
        positioner.set_anchor_rect(0, 1, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::BottomRight);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        let popup = xdg.get_popup(
            None,
            &positioner,
            &shell.client.queue.handle(),
            events.clone(),
        );
        if interactivity == layer::KeyboardInteractivity::None {
            keyboard::take(&keys);
            keyboard::key(&mut server, 30, KeyState::Pressed, 1);
        }
        panel.role.get_popup(&popup);
        popup.grab(shell.client.probe.seat.as_ref().unwrap(), serial);
        popup_surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(
            server.state.keyboard.current_focus().unwrap().id(),
            if interactivity == layer::KeyboardInteractivity::None {
                app_id.surface.clone()
            } else {
                shell.client.server_surface(&server, &panel.surface).id()
            }
        );
        assert_eq!(events.lock().unwrap().popup_done, 0);
        xdg.ack_configure(*events.lock().unwrap().popup_serials.last().unwrap());
        let image = shell.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
        write_pixels(&image.file, 0, &[0xffffffff; 4]);
        image.attach(&popup_surface);
        popup_surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(
            server.state.keyboard.current_focus().unwrap().id(),
            if interactivity == layer::KeyboardInteractivity::None {
                app_id.surface.clone()
            } else {
                shell.client.server_surface(&server, &popup_surface).id()
            }
        );
        server.pointer_button(272, ButtonState::Released, InputTime::now());
        let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
        assert_eq!(canvas.draw(&server).0[2 * 12 + 1], 0xffffffff);
        native.top.set_fullscreen(None);
        app_client.sync(&mut server);
        native
            .xdg
            .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
        native.surface.commit();
        app_client.sync(&mut server);
        let pixels = canvas.draw(&server).0;
        assert_eq!(pixels[0], 0xff00ff00);
        assert_eq!(pixels[2 * 12 + 1], 0xffffffff);
        assert_eq!(pixels[95], 0xff0000ff);
        server.pointer_motion((11.5, 22.5).into(), InputTime::now());
        assert_eq!(
            server.pointer_focus(),
            Some(shell.client.server_surface(&server, &popup_surface).id())
        );
        panel.surface.attach(None, 0, 0);
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(events.lock().unwrap().popup_done, 1);
        assert_eq!(server.pointer_focus(), Some(app_id.surface.clone()));
        assert_eq!(server.keyboard_focus(), Some(&app_id));
        if interactivity == layer::KeyboardInteractivity::None {
            app_client.sync(&mut server);
            let delivered = keyboard::take(&keys);
            assert_eq!(
                delivered
                    .iter()
                    .filter(|event| matches!(event, KeyEvent::Key(30, _, _, _)))
                    .count(),
                1
            );
            keyboard::key(&mut server, 30, KeyState::Released, 2);
            app_client.sync(&mut server);
            assert_eq!(
                keyboard::take(&keys)
                    .iter()
                    .filter(|event| matches!(
                        event,
                        KeyEvent::Key(
                            30,
                            wayland_client::protocol::wl_keyboard::KeyState::Released,
                            _,
                            _
                        )
                    ))
                    .count(),
                1
            );
        }
    }
}

#[test]
fn an_interactive_floating_move_respects_a_mapped_shell_reservation() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let buffer = client.buffer(3, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (12, 24).into());
    let mut shell = Shell::new(&mut server);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    let dock = shell.layer(
        shell::Layer::Top,
        (3, 0),
        layer::Anchor::Right | layer::Anchor::Top | layer::Anchor::Bottom,
        3,
        layer::KeyboardInteractivity::None,
    );
    let _dock = dock.map(&mut shell, &mut server, (3, 6), 0xff00ff00);
    let time = InputTime::now();
    server.pointer_motion((13., 25.).into(), time);
    let left = 0x110;
    assert!(server.begin_pointer_window_interaction(&id, left, time, None));
    server.pointer_motion((21., 20.).into(), time);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((16, 22).into())
    );
    server.pointer_button(left, ButtonState::Released, time);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((16, 22).into())
    );

    panel.role.destroy();
    panel.surface.destroy();
    dock.role.destroy();
    dock.surface.destroy();
    shell.client.sync(&mut server);
    server.pointer_motion((17., 23.).into(), time);
    assert!(server.begin_pointer_window_interaction(&id, left, time, None));
    server.pointer_motion((21., 21.).into(), time);
    server.pointer_button(left, ButtonState::Released, time);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 20).into())
    );
}

#[test]
fn layer_reservations_reconfigure_maximized_windows_while_fullscreen_uses_the_whole_output() {
    let mut server = server();
    let (mut app, native, _image, id) = app(&mut server);
    let mut shell = Shell::new(&mut server);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    native.top.set_maximized();
    app.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().sizes.last(), Some(&(12, 6)));
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    let image = app.buffer(12, 6, wl_shm::Format::Xrgb8888);
    image.attach(&native.surface);
    native.surface.commit();
    app.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 22).into())
    );
    native.top.set_fullscreen(None);
    app.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().sizes.last(), Some(&(12, 8)));
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    let image = app.buffer(12, 8, wl_shm::Format::Xrgb8888);
    image.attach(&native.surface);
    native.surface.commit();
    app.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 20).into())
    );
    panel.role.destroy();
    panel.surface.destroy();
    shell.client.sync(&mut server);
    native.top.unset_fullscreen();
    app.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().sizes.last(), Some(&(12, 8)));
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    native.surface.commit();
    app.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().mode(),
        crate::wayland::WindowMode::Maximized
    );
}

#[test]
fn layer_margins_and_exclusive_edges_commit_together_and_large_sizes_remain_constrained() {
    let mut server = server();
    let mut shell = Shell::new(&mut server);
    let panel = shell.layer(
        shell::Layer::Top,
        (4, 1),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    panel.role.set_margin(1, 3, 0, 1);
    let _image = panel.map(&mut shell, &mut server, (4, 1), 0xff00ff00);
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    assert_eq!(canvas.draw(&server).0[15], 0xff00ff00);
    assert_eq!(
        server.output_work_area().unwrap(),
        Rectangle::new((10, 23).into(), (12, 5).into())
    );
    panel
        .role
        .set_anchor(layer::Anchor::Top | layer::Anchor::Left);
    panel.role.set_exclusive_edge(layer::Anchor::Left);
    shell.client.sync(&mut server);
    assert_eq!(server.output_work_area().unwrap().loc, (10, 23).into());
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        server.output_work_area().unwrap(),
        Rectangle::new((13, 20).into(), (9, 8).into())
    );
    assert_eq!(canvas.draw(&server).0[13], 0xff00ff00);
    panel.role.set_size(u32::MAX, 1);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        panel
            .log
            .lock()
            .unwrap()
            .configures
            .last()
            .map(|(_, w, h)| (*w, *h)),
        Some((11, 1))
    );
    assert_eq!(panel.log.lock().unwrap().closed, 0);
    panel.role.set_margin(i32::MAX, 0, 0, 0);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(panel.log.lock().unwrap().closed, 1);
    assert_eq!(server.output_work_area().unwrap().size, (12, 8).into());
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff000000)
    );
}

#[test]
fn session_lock_excludes_shell_layers_popups_and_input_even_when_the_shell_commits() {
    let mut server = server();
    server.enable_session_lock();
    let mut shell = Shell::new(&mut server);
    let panel = shell.layer(
        shell::Layer::Overlay,
        (0, 0),
        layer::Anchor::all(),
        -1,
        layer::KeyboardInteractivity::Exclusive,
    );
    let _image = panel.map(&mut shell, &mut server, (12, 8), 0xffff0000);
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xffff0000)
    );
    let mut locker = session_lock::Locker::new(&mut server);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff000000)
    );
    server.pointer_motion((10.5, 20.5).into(), InputTime::now());
    assert!(server.pointer_focus().is_none());
    assert!(server.state.keyboard.current_focus().is_none());
    locker.map(&mut server);
    locker.confirm(&mut server);
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff00ff00)
    );
    locker.unlock(&mut server);
    shell.client.sync(&mut server);
    assert_eq!(
        server.state.keyboard.current_focus().unwrap().id(),
        shell.client.server_surface(&server, &panel.surface).id()
    );
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xffff0000)
    );
}

#[test]
fn edge_anchored_layer_animates_entrance_margin_shifts_and_exit_without_redundant_configures() {
    let mut server = server();
    server.enable_motion();
    server.set_rendering_active(true);
    let (_app, _native, _app_buf, app_id) = app(&mut server);
    let mut shell = Shell::new(&mut server);
    let dock = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Bottom | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::None,
    );
    let _image = dock.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    let initial_configures = dock.log.lock().unwrap().configures.len();
    assert_eq!(initial_configures, 1);

    let t0 = Instant::now();
    assert!(server.advance_motion(t0));
    let mut canvas = Canvas::new((12, 8), (10, 20), 1.);
    // Mid-entrance, the bottom-anchored dock is still sliding in from the bottom edge.
    assert!(server.advance_motion(t0 + Duration::from_millis(30)));
    let mid_pixels = canvas.draw(&server).0;
    assert_ne!(mid_pixels[6 * 12], 0xff00ff00);

    // Once settled, the dock rests at y = 26..28 and intercepts pointer hit-testing there.
    assert!(!server.advance_motion(t0 + Duration::from_secs(2)));
    let settled = canvas.draw(&server).0;
    assert_eq!(settled[6 * 12], 0xff00ff00);
    assert!(server.window_under((12.5, 26.5).into()).is_none());

    // Margin-only commits animate position without spamming a second configure when size is unchanged.
    dock.role.set_margin(0, 0, 2, 0);
    dock.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        dock.log.lock().unwrap().configures.len(),
        initial_configures
    );
    let t1 = Instant::now();
    assert!(server.advance_motion(t1 + Duration::from_millis(20)));
    assert!(!server.advance_motion(t1 + Duration::from_secs(2)));
    let shifted = canvas.draw(&server).0;
    assert_eq!(shifted[4 * 12], 0xff00ff00);
    assert!(server.window_under((12.5, 24.5).into()).is_none());
    assert_eq!(
        server.window_under((12.5, 27.5).into()).unwrap().window,
        app_id
    );

    // Unmapping retains a slide-out visual that fades off the bottom edge without blocking input.
    dock.surface.attach(None, 0, 0);
    dock.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        server.window_under((12.5, 24.5).into()).unwrap().window,
        app_id
    );
    let t2 = Instant::now();
    assert!(server.advance_motion(t2));
    assert!(server.advance_motion(t2 + Duration::from_millis(25)));
    let closing_pixels = canvas.draw(&server).0;
    assert!(
        closing_pixels.iter().any(|&p| p != 0xff0000ff),
        "expected closing layer snapshot while sliding off-screen"
    );
    assert!(!server.advance_motion(t2 + Duration::from_secs(2)));
    let final_pixels = canvas.draw(&server).0;
    assert!(final_pixels.iter().all(|&p| p == 0xff0000ff));
}
