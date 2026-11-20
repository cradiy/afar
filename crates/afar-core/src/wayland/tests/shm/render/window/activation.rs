use super::*;
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};

type Manager = xdg_activation_v1::XdgActivationV1;
type Managers = Arc<Mutex<Option<Manager>>>;
type Token = Arc<Mutex<Option<String>>>;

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
            && interface == "xdg_activation_v1"
        {
            assert_eq!(version, 1);
            *manager.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, Token> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        token: &Token,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token: value } = event {
            *token.lock().unwrap() = Some(value);
        }
    }
}

struct App {
    client: TestClient,
    native: Native,
    id: WindowId,
    image: TestBuffer,
    manager: Manager,
    _keyboard: wayland_client::protocol::wl_keyboard::WlKeyboard,
    keys: keyboard::Events,
}

impl App {
    fn new(server: &mut WaylandServer, position: Option<(i32, i32)>) -> Self {
        let mut client = TestClient::connect(server);
        let managers = Managers::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), managers.clone());
        client.sync(server);
        let manager = managers.lock().unwrap().clone().unwrap();
        let native = Native::new(&client);
        let image = pixels(&client, 8);
        if let Some(position) = position {
            native.map(&mut client, server, &image);
            server.place_window(&native.id(server, &client), position.into());
        } else {
            client.sync(server);
        }
        let id = native.id(server, &client);
        let (keyboard, keys) = keyboard::bind(&mut client, server);
        Self {
            client,
            native,
            id,
            image,
            manager,
            _keyboard: keyboard,
            keys,
        }
    }

    fn focus(&mut self, server: &mut WaylandServer) -> u32 {
        server.set_keyboard_focus(Some(&self.id));
        self.client.sync(server);
        self.keys
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                keyboard::Event::Enter(_, _, serial) => Some(*serial),
                _ => None,
            })
            .unwrap()
    }

    fn input(&mut self, server: &mut WaylandServer) -> u32 {
        self.focus(server);
        keyboard::key(server, 30, KeyState::Pressed, 1);
        keyboard::key(server, 30, KeyState::Released, 2);
        self.client.sync(server);
        self.keys
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                keyboard::Event::Key(_, _, serial, _) => Some(*serial),
                _ => None,
            })
            .unwrap()
    }

    fn token(&mut self, server: &mut WaylandServer, serial: Option<u32>) -> String {
        let result = Token::default();
        let token = self
            .manager
            .get_activation_token(&self.client.queue.handle(), result.clone());
        if let Some(serial) = serial {
            token.set_serial(serial, self.client.probe.seat.as_ref().unwrap());
        }
        token.set_surface(&self.native.surface);
        token.set_app_id("dev.activation.destination".into());
        token.commit();
        self.client.sync(server);
        let value = result.lock().unwrap().clone().unwrap();
        token.destroy();
        self.client.sync(server);
        value
    }

    fn activate(&mut self, server: &mut WaylandServer, token: &str) {
        self.manager.activate(token.into(), &self.native.surface);
        self.client.sync(server);
    }
}

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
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
fn activation_requires_delivered_input_and_grants_are_transferable_and_single_use() {
    let mut server = server();
    let mut a = App::new(&mut server, Some((0, 0)));
    let mut b = App::new(&mut server, Some((12, 0)));
    let enter = a.focus(&mut server);
    for serial in [None, Some(enter)] {
        let token = a.token(&mut server, serial);
        b.activate(&mut server, &token);
        assert!(server.take_activation_request().is_none());
    }
    let serial = a.input(&mut server);
    let forged = a.token(&mut server, Some(serial.wrapping_add(500)));
    let unfocused = b.token(&mut server, Some(serial));
    for token in [forged, unfocused, "unknown-token".into()] {
        b.activate(&mut server, &token);
        assert!(server.take_activation_request().is_none());
    }
    let superseded = a.token(&mut server, Some(serial));
    let current = a.token(&mut server, Some(serial));
    b.activate(&mut server, &superseded);
    assert!(server.take_activation_request().is_none());
    b.activate(&mut server, &current);
    assert_eq!(
        server.keyboard_focus(),
        Some(&a.id),
        "policy owns focus application"
    );
    assert_eq!(server.take_activation_request(), Some(b.id.clone()));
    b.activate(&mut server, &current);
    assert!(server.take_activation_request().is_none());

    let token = a.token(&mut server, Some(serial));
    a.client.disconnect(&mut server);
    wait_for_pool_cleanup(&a.image.file);
    b.activate(&mut server, &token);
    assert_eq!(server.take_activation_request(), Some(b.id));
}

#[test]
fn activation_waits_for_mapping_and_grabs_without_surviving_target_unmap() {
    let mut server = server();
    let mut a = App::new(&mut server, Some((0, 0)));
    let mut b = App::new(&mut server, None);
    let serial = a.input(&mut server);
    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    assert!(server.take_activation_request().is_none());
    b.native.map(&mut b.client, &mut server, &b.image);
    server.place_window(&b.id, (12, 0).into());
    assert_eq!(server.take_activation_request(), Some(b.id.clone()));

    let (_pointer, _) = pointer::bind(&mut a.client, &mut server);
    server.pointer_motion((1., 0.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    let serial = a.input(&mut server);
    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    assert!(server.take_activation_request().is_none());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    assert_eq!(server.take_activation_request(), Some(b.id.clone()));

    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    b.native.surface.attach(None, 0, 0);
    b.native.surface.commit();
    b.client.sync(&mut server);
    b.native.map(&mut b.client, &mut server, &b.image);
    server.place_window(&b.id, (12, 0).into());
    assert!(server.take_activation_request().is_none());

    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    b.native.top.destroy();
    b.client.sync(&mut server);
    b.native = Native::new(&b.client);
    b.native.map(&mut b.client, &mut server, &b.image);
    let replacement = b.native.id(&server, &b.client);
    server.place_window(&replacement, (12, 0).into());
    assert_ne!(replacement, b.id);
    assert!(server.take_activation_request().is_none());
}

#[test]
fn activation_survives_connected_replacement_but_not_seat_or_output_loss() {
    let mut server = server();
    let mut a = App::new(&mut server, Some((0, 0)));
    let mut b = App::new(&mut server, Some((12, 0)));
    let serial = a.input(&mut server);
    let token = a.token(&mut server, Some(serial));
    let configuration = server.output_configuration().unwrap();
    server.replace_output(
        &server.output_identity().unwrap(),
        OutputDescription::nested(),
        configuration,
    );
    b.activate(&mut server, &token);
    assert_eq!(server.take_activation_request(), Some(b.id.clone()));

    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    let outstanding = a.token(&mut server, Some(serial));
    server.set_input_active(false);
    server.set_input_active(true);
    a.focus(&mut server);
    assert!(server.take_activation_request().is_none());
    b.activate(&mut server, &outstanding);
    assert!(server.take_activation_request().is_none());
    let serial = a.input(&mut server);
    let token = a.token(&mut server, Some(serial));
    server.remove_output(&server.output_identity().unwrap());
    server.publish_output(OutputDescription::nested(), configuration);
    b.activate(&mut server, &token);
    assert!(server.take_activation_request().is_none());
    let reissued = a.token(&mut server, Some(serial));
    b.activate(&mut server, &reissued);
    assert!(server.take_activation_request().is_none());
}

#[test]
fn activation_unused_token_storage_is_bounded_and_consumption_releases_capacity() {
    let mut server = server();
    let mut a = App::new(&mut server, Some((0, 0)));
    let mut b = App::new(&mut server, Some((12, 0)));
    let mut tokens = Vec::new();
    for _ in 0..256 {
        let serial = a.input(&mut server);
        tokens.push(a.token(&mut server, Some(serial)));
    }
    b.activate(&mut server, tokens.last().unwrap());
    assert!(server.take_activation_request().is_none());
    b.activate(&mut server, &tokens[0]);
    assert_eq!(server.take_activation_request(), Some(b.id.clone()));
    let serial = a.input(&mut server);
    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    assert_eq!(server.take_activation_request(), Some(b.id));
}

#[test]
fn activation_expiry_covers_unused_tokens_pending_targets_and_reissued_old_input() {
    let mut server = server();
    let mut a = App::new(&mut server, Some((0, 0)));
    let mut b = App::new(&mut server, Some((12, 0)));
    let serial = a.input(&mut server);
    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    let serial = a.input(&mut server);
    let unused = a.token(&mut server, Some(serial));
    std::thread::sleep(Duration::from_millis(10_001));
    assert!(server.take_activation_request().is_none());
    b.activate(&mut server, &unused);
    assert!(server.take_activation_request().is_none());
    let reissued = a.token(&mut server, Some(serial));
    b.activate(&mut server, &reissued);
    assert!(server.take_activation_request().is_none());
}

#[test]
fn activation_seat_pause_retires_pointer_authority_without_keyboard_focus() {
    let mut server = server();
    let mut a = App::new(&mut server, Some((0, 0)));
    let mut b = App::new(&mut server, Some((12, 0)));
    let (_pointer, events) = pointer::bind(&mut a.client, &mut server);
    assert!(server.keyboard_focus().is_none());
    server.pointer_motion((1., 0.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    a.client.sync(&mut server);
    let serial = events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Button(_, _, serial) => Some(*serial),
            _ => None,
        })
        .unwrap();
    server.set_input_active(false);
    server.set_input_active(true);
    a.focus(&mut server);
    let token = a.token(&mut server, Some(serial));
    b.activate(&mut server, &token);
    assert!(server.take_activation_request().is_none());
}

#[test]
fn touch_activation_waits_for_release_or_cancellation_then_wakes_the_idle_owner_once() {
    use super::touch as input;
    use smithay::reexports::calloop::{Dispatcher, EventLoop, PostAction};

    for cancel in [false, true] {
        let mut server = server();
        server.state.set_touch_available(true);
        let mut a = App::new(&mut server, Some((0, 0)));
        let mut b = App::new(&mut server, Some((12, 0)));
        let (_touch, touches) = input::bind(&mut a.client, &mut server);
        let serial = a.input(&mut server);
        let token = a.token(&mut server, Some(serial));
        input::down(&mut server, 0, 1., 0.5);
        input::down(&mut server, 1, 2., 0.5);
        server.state.touch_frame();
        a.client.sync(&mut server);
        let surface = a.native.surface.id().protocol_id();
        assert!(matches!(input::take(&touches).as_slice(), [
            input::Event::Down(first, 0, 1., 0.5, _),
            input::Event::Down(second, 1, 2., 0.5, _),
            input::Event::Frame,
        ] if *first == surface && *second == surface));
        b.activate(&mut server, &token);
        assert!(server.touch_grabbed());
        assert!(
            server.take_activation_request().is_none(),
            "activation escaped while a delivered touch sequence owned input"
        );
        assert_eq!(server.keyboard_focus(), Some(&a.id));
        server.take_placement_update();
        server.take_output_update();

        let mut event_loop = EventLoop::<Vec<WindowId>>::try_new().unwrap();
        let source = Dispatcher::new(
            WaylandSource::new(server).unwrap(),
            |event, server, activated: &mut Vec<WindowId>| {
                if event.placement_update
                    && let Some(target) = server.take_activation_request()
                {
                    assert!(server.activate_window(&target));
                    activated.push(target);
                }
                Ok(PostAction::Continue)
            },
        );
        event_loop
            .handle()
            .register_dispatcher(source.clone())
            .unwrap();
        let mut activated = Vec::new();
        {
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            input::up(server, 0);
            server.state.touch_frame();
        }
        event_loop.dispatch(Duration::ZERO, &mut activated).unwrap();
        assert!(
            activated.is_empty(),
            "one remaining contact still owns the grab"
        );
        assert_eq!(
            source.as_source_ref().server().keyboard_focus(),
            Some(&a.id)
        );
        {
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            if cancel {
                server.state.set_touch_available(false);
            } else {
                input::up(server, 1);
                server.state.touch_frame();
            }
            assert!(!server.touch_grabbed());
        }
        // No client request or render tick follows the final release. The
        // lifecycle notification alone must wake the owner's policy callback.
        event_loop.dispatch(Duration::ZERO, &mut activated).unwrap();
        assert_eq!(
            activated,
            [b.id.clone()],
            "touch retirement did not wake activation"
        );
        assert_eq!(
            source.as_source_ref().server().keyboard_focus(),
            Some(&b.id)
        );
        {
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            input::up(server, 1);
            server.state.touch_frame();
            a.client.sync(server);
            let events = input::take(&touches);
            if cancel {
                assert_eq!(
                    events,
                    [
                        input::Event::Up(0),
                        input::Event::Frame,
                        input::Event::Cancel
                    ]
                );
            } else {
                assert_eq!(
                    events,
                    [
                        input::Event::Up(0),
                        input::Event::Frame,
                        input::Event::Up(1),
                        input::Event::Frame
                    ]
                );
            }
            assert!(server.take_activation_request().is_none());
        }
        event_loop.dispatch(Duration::ZERO, &mut activated).unwrap();
        assert_eq!(activated.len(), 1);
    }
}
