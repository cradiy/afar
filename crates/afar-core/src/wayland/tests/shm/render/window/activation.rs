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
        let manager = bind_manager(&mut client, server);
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
        request_token(
            &mut self.client,
            server,
            &self.manager,
            Some(&self.native.surface),
            serial,
        )
    }

    fn activate(&mut self, server: &mut WaylandServer, token: &str) {
        self.manager.activate(token.into(), &self.native.surface);
        self.client.sync(server);
    }
}

fn bind_manager(client: &mut TestClient, server: &mut WaylandServer) -> Manager {
    let managers = Managers::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), managers.clone());
    client.sync(server);
    managers.lock().unwrap().clone().unwrap()
}

fn request_token(
    client: &mut TestClient,
    server: &mut WaylandServer,
    manager: &Manager,
    surface: Option<&wl_surface::WlSurface>,
    serial: Option<u32>,
) -> String {
    let result = Token::default();
    let token = manager.get_activation_token(&client.queue.handle(), result.clone());
    if let Some(serial) = serial {
        token.set_serial(serial, client.probe.seat.as_ref().unwrap());
    }
    if let Some(surface) = surface {
        token.set_surface(surface);
    }
    token.set_app_id("dev.activation.destination".into());
    token.commit();
    client.sync(server);
    let value = result.lock().unwrap().clone().unwrap();
    token.destroy();
    client.sync(server);
    value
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
fn panel_can_transfer_activation_from_its_own_click_or_tap_without_keyboard_focus() {
    use super::{layer as shell, touch as input};
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };

    let mut server = server();
    server.state.set_touch_available(true);
    let mut focused = App::new(&mut server, Some((0, 12)));
    let mut target = App::new(&mut server, Some((16, 12)));
    focused.focus(&mut server);
    let mut shell = shell::Shell::new(&mut server);
    let manager = bind_manager(&mut shell.client, &mut server);
    let panel = shell.layer(
        Layer::Top,
        (80, 6),
        Anchor::Top | Anchor::Left | Anchor::Right,
        0,
        KeyboardInteractivity::None,
    );
    let _image = panel.map(&mut shell, &mut server, (80, 6), 0xffdddddd);
    let (_pointer, buttons) = pointer::bind(&mut shell.client, &mut server);
    let (_touch, touches) = input::bind(&mut shell.client, &mut server);
    server.pointer_motion((5., 3.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    shell.client.sync(&mut server);
    let click = pointer::take(&buttons)
        .into_iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Button(.., serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    let borrowed = focused.token(&mut server, Some(click));
    target.activate(&mut server, &borrowed);
    assert!(server.take_activation_request().is_none());
    let unrelated = shell.client.create_surface();
    let wrong_source = request_token(
        &mut shell.client,
        &mut server,
        &manager,
        Some(&unrelated),
        Some(click),
    );
    target.activate(&mut server, &wrong_source);
    assert!(server.take_activation_request().is_none());
    server.pointer_motion((1., 13.).into(), InputTime::now());
    let token = request_token(
        &mut shell.client,
        &mut server,
        &manager,
        Some(&panel.surface),
        Some(click),
    );
    target.activate(&mut server, &token);
    assert_eq!(server.take_activation_request(), Some(target.id.clone()));

    input::down(&mut server, 0, 5., 3.);
    server.state.touch_frame();
    input::up(&mut server, 0);
    server.state.touch_frame();
    shell.client.sync(&mut server);
    let tap = input::take(&touches)
        .into_iter()
        .find_map(|event| match event {
            input::Event::Down(.., serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    let token = request_token(&mut shell.client, &mut server, &manager, None, Some(tap));
    target.activate(&mut server, &token);
    assert_eq!(server.take_activation_request(), Some(target.id.clone()));
    assert_eq!(server.keyboard_focus(), Some(&focused.id));

    panel.role.destroy();
    shell.client.sync(&mut server);
    let retired = request_token(&mut shell.client, &mut server, &manager, None, Some(tap));
    target.activate(&mut server, &retired);
    assert!(server.take_activation_request().is_none());
}

#[test]
fn launcher_activation_waits_until_the_layer_releases_exclusive_keyboard_focus() {
    use super::layer as shell;
    use crate::wayland::{OperationOutcome, WindowOperation};
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };

    for destroy in [false, true] {
        let mut server = server();
        let mut previous = App::new(&mut server, Some((0, 12)));
        previous.focus(&mut server);
        let mut shell = shell::Shell::new(&mut server);
        let manager = bind_manager(&mut shell.client, &mut server);
        let launcher = shell.layer(
            Layer::Overlay,
            (80, 6),
            Anchor::Top | Anchor::Left | Anchor::Right,
            0,
            KeyboardInteractivity::Exclusive,
        );
        let _image = launcher.map(&mut shell, &mut server, (80, 6), 0xffdddddd);
        let (_keyboard, keys) = keyboard::bind(&mut shell.client, &mut server);
        keyboard::key(&mut server, 28, KeyState::Pressed, 1);
        keyboard::key(&mut server, 28, KeyState::Released, 2);
        shell.client.sync(&mut server);
        let serial = keyboard::take(&keys)
            .into_iter()
            .rev()
            .find_map(|event| match event {
                keyboard::Event::Key(_, _, serial, _) => Some(serial),
                _ => None,
            })
            .unwrap();
        let token = request_token(
            &mut shell.client,
            &mut server,
            &manager,
            Some(&launcher.surface),
            Some(serial),
        );
        let mut target = App::new(&mut server, Some((16, 12)));
        target.activate(&mut server, &token);
        assert!(server.take_placement_update());
        assert!(server.has_keyboard_focus());
        assert!(server.keyboard_focus().is_none());
        assert!(
            server.take_activation_request().is_none(),
            "activation must wait for the launcher to release exclusivity"
        );

        if destroy {
            launcher.role.destroy();
        } else {
            launcher
                .role
                .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            launcher.surface.commit();
        }
        shell.client.sync(&mut server);
        assert!(server.take_placement_update(), "handoff must wake policy");
        let id = server.take_activation_request().unwrap();
        assert_eq!(id, target.id);
        assert_eq!(
            server.execute_window_operation(&id, WindowOperation::Focus),
            Ok(OperationOutcome::Applied)
        );
        assert_eq!(server.keyboard_focus(), Some(&id));
        assert!(server.take_activation_request().is_none());
    }
}

#[test]
fn activation_during_keyboard_resize_is_applied_when_the_operation_ends() {
    use crate::wayland::{KeyboardWindowOperation, OperationOutcome, WindowOperation};

    let mut server = server();
    let mut foreground = App::new(&mut server, Some((0, 0)));
    let mut target = App::new(&mut server, Some((16, 0)));
    let serial = foreground.input(&mut server);
    let token = foreground.token(&mut server, Some(serial));
    let resizing = &foreground.id;
    assert!(server.begin_keyboard_window_interaction(resizing, KeyboardWindowOperation::Resize));
    assert!(server.step_keyboard_window_interaction(resizing, (4, 2).into()));

    target.activate(&mut server, &token);
    assert!(server.take_placement_update());
    assert!(server.take_activation_request().is_none());
    assert_eq!(
        server.keyboard_window_interaction(),
        Some((resizing, KeyboardWindowOperation::Resize))
    );
    assert_eq!(server.keyboard_focus(), Some(resizing));

    assert!(server.finish_keyboard_window_interaction(resizing));
    assert!(server.take_placement_update(), "finishing must wake policy");
    // The old client has yet to ack or commit the final resize configure.
    let activated = server.take_activation_request().unwrap();
    assert_eq!(activated, target.id);
    assert_eq!(
        server.execute_window_operation(&activated, WindowOperation::Focus),
        Ok(OperationOutcome::Applied)
    );
    assert_eq!(server.keyboard_focus(), Some(&activated));
    assert!(server.take_activation_request().is_none());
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
