use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

#[derive(Default)]
struct Globals {
    shell: Option<shell::ZwlrLayerShellV1>,
    configured: bool,
}
type Log = Arc<std::sync::Mutex<Globals>>;
impl Dispatch<wl_registry::WlRegistry, Log> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Log,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "zwlr_layer_shell_v1"
        {
            log.lock().unwrap().shell = Some(registry.bind(name, 5, queue, ()));
        }
    }
}
delegate_noop!(Probe: shell::ZwlrLayerShellV1);
impl Dispatch<layer::ZwlrLayerSurfaceV1, Log> for Probe {
    fn event(
        _: &mut Self,
        role: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let layer::Event::Configure { serial, .. } = event {
            role.ack_configure(serial);
            log.lock().unwrap().configured = true;
        }
    }
}

#[test]
fn keyboard_cycle_leaves_on_demand_shell_focus_without_overriding_an_exclusive_layer() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let (server_socket, socket) = UnixStream::pair().unwrap();
    let identity = server.insert_shell_client(server_socket).unwrap();
    let mut shell = Client::connected(&mut server, identity, socket);
    let log = Log::default();
    shell
        .connection
        .display()
        .get_registry(&shell.queue.handle(), log.clone());
    shell.sync(&mut server);
    let surface = shell
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&shell.queue.handle(), ());
    let role = log
        .lock()
        .unwrap()
        .shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &surface,
            None,
            shell::Layer::Top,
            "keyboard-shell".into(),
            &shell.queue.handle(),
            log.clone(),
        );
    role.set_size(20, 20);
    role.set_anchor(layer::Anchor::Top | layer::Anchor::Left);
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::OnDemand);
    surface.commit();
    shell.sync(&mut server);
    assert!(log.lock().unwrap().configured);
    shell.commit(&mut server, &surface, (20, 20));
    for keys in [&[56, 64][..], &[56, 42, 64][..]] {
        server.pointer_motion((0.5, 0.5).into(), InputTime::now());
        server.pointer_button(272, ButtonState::Pressed, InputTime::now());
        server.pointer_button(272, ButtonState::Released, InputTime::now());
        assert!(server.keyboard_focus().is_none() && server.has_keyboard_focus());
        policy.reconcile_windows(&mut server, true);
        assert!(server.keyboard_focus().is_none());
        chord(&mut server, &mut policy, keys);
        assert_eq!(server.keyboard_focus(), Some(&window.id));
    }
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::Exclusive);
    surface.commit();
    shell.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 64]);
    assert!(server.keyboard_focus().is_none() && server.has_keyboard_focus());
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
    surface.commit();
    shell.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&window.id));
}

#[test]
fn pointer_top_edge_uses_the_physical_output_but_maximizes_inside_the_shell_work_area() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (600, 400), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let (server_socket, socket) = UnixStream::pair().unwrap();
    let identity = server.insert_shell_client(server_socket).unwrap();
    let mut shell = Client::connected(&mut server, identity, socket);
    let log = Log::default();
    shell
        .connection
        .display()
        .get_registry(&shell.queue.handle(), log.clone());
    shell.sync(&mut server);
    let surface = shell
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&shell.queue.handle(), ());
    let role = log
        .lock()
        .unwrap()
        .shell
        .as_ref()
        .unwrap()
        .get_layer_surface(
            &surface,
            None,
            shell::Layer::Top,
            "top-panel".into(),
            &shell.queue.handle(),
            log.clone(),
        );
    role.set_size(0, 32);
    role.set_anchor(layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right);
    role.set_exclusive_zone(32);
    surface.commit();
    shell.sync(&mut server);
    shell.commit(&mut server, &surface, (600, 32));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    server.pointer_motion((120., 120.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(64), KeyState::Pressed, InputTime::now());
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((200., 0.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.recover_windows(&mut server);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(600, 368)));
    client.commit(&mut server, &window.surface, (600, 368));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 32).into())
    );
}

#[test]
fn padding_is_applied_inside_the_shell_work_area_in_logical_units_for_both_tiled_layouts() {
    for kind in [
        crate::config::LayoutKind::Scrolling,
        crate::config::LayoutKind::MasterStack,
    ] {
        let mut server = WaylandServer::new().unwrap();
        let mut settings = Settings::parse(
            std::path::Path::new("padding.kdl"),
            "layout { padding { top 10; right 20; bottom 30; left 40; } }",
        )
        .unwrap();
        settings.layout.selected = kind;
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        output(&mut server, (1250, 750), 1.25);
        let mut client = Client::new(&mut server);
        let window = client.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let identity = server.insert_shell_client(server_socket).unwrap();
        let mut shell = Client::connected(&mut server, identity, socket);
        let log = Log::default();
        shell
            .connection
            .display()
            .get_registry(&shell.queue.handle(), log.clone());
        shell.sync(&mut server);
        let surface = shell
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&shell.queue.handle(), ());
        let role = log
            .lock()
            .unwrap()
            .shell
            .as_ref()
            .unwrap()
            .get_layer_surface(
                &surface,
                None,
                shell::Layer::Top,
                "padding-panel".into(),
                &shell.queue.handle(),
                log.clone(),
            );
        role.set_size(0, 32);
        role.set_anchor(layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right);
        role.set_exclusive_zone(32);
        surface.commit();
        shell.sync(&mut server);
        shell.commit(&mut server, &surface, (1000, 32));
        policy.reconcile_windows(&mut server, true);
        let width = if kind == crate::config::LayoutKind::Scrolling {
            466
        } else {
            940
        };
        let padded = Rectangle::new((40, 42).into(), (width, 528).into());
        assert_eq!(
            server.window(&window.id).unwrap().tiled_geometry(),
            Some(padded)
        );
        client.sync(&mut server);
        client.commit(&mut server, &window.surface, (width, 528));
        assert_eq!(
            server.window(&window.id).unwrap().location(),
            Some(padded.loc)
        );
        assert_eq!(server.keyboard_focus(), Some(&window.id));
        surface.attach(None, 0, 0);
        surface.commit();
        shell.sync(&mut server);
        policy.reconcile_windows(&mut server, true);
        let tile = server.window(&window.id).unwrap().tiled_geometry().unwrap();
        assert_eq!(tile.loc, (40, 10).into());
        assert_eq!(tile.size, (width, 560).into());
    }
}
