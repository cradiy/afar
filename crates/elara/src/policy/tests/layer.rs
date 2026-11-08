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
    let mut policy = FloatingPolicy::new(&mut server).unwrap();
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
