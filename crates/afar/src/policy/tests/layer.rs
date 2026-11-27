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

fn top_panel(server: &mut WaylandServer) -> Client {
    let log = Log::default();
    let (server_socket, socket) = UnixStream::pair().unwrap();
    let identity = server.insert_client(server_socket).unwrap();
    let mut shell = Client::connected(server, identity, socket);
    shell
        .connection
        .display()
        .get_registry(&shell.queue.handle(), log.clone());
    shell.sync(server);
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
    shell.sync(server);
    shell.commit(server, &surface, (600, 32));
    shell
}

#[test]
fn snap_picker_keyboard_captures_its_keys_and_cancels_when_focus_moves() {
    use wayland_client::protocol::wl_keyboard::KeyState as ClientKey;

    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("snap.kdl"),
        "layout { default \"floating\"; }",
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (600, 400), 1.);
    let _panel = top_panel(&mut server);
    let mut client = Client::new(&mut server);
    let first = client.window(&mut server, (100, 80));
    let second = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert!(server.set_keyboard_focus(Some(&first.id)));
    let keys = super::switching::Keys::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), keys.clone());
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[125, 44]);
    super::switching::tap(&mut server, &mut policy, 106);
    super::switching::tap(&mut server, &mut policy, 28);
    client.sync(&mut server);
    assert_eq!(client.probe.sizes.last(), Some(&(300, 368)));
    assert_eq!(
        server.window(&first.id).unwrap().location(),
        Some((300, 32).into())
    );
    assert!(
        !keys
            .lock()
            .unwrap()
            .iter()
            .any(|(code, _)| [44, 106, 28].contains(code))
    );
    client.commit(&mut server, &first.surface, (300, 368));

    let parse = |params: afar_control::Value| {
        afar_control::Invocation::parse(params.as_object().unwrap().clone())
    };
    assert!(
        parse(afar_control::json!({"action":"window.snap_picker","target":"focused"})).is_err()
    );
    assert!(parse(afar_control::json!({"action":"window.snap_picker","args":null})).is_err());
    let open = || parse(afar_control::json!({"action":"window.snap_picker"})).unwrap();
    server
        .arrange_windows(|view| {
            vec![WindowPlacement::FloatingOverride {
                target: view.window(&first.id).unwrap().mapping().unwrap(),
                geometry: Some(Rectangle::new((420, 32).into(), (300, 368).into())),
            }]
        })
        .unwrap();
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&first.id).unwrap().location(),
        Some((300, 32).into())
    );
    policy.execute_control(&mut server, open()).unwrap();
    super::switching::tap(&mut server, &mut policy, 28);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&first.id).unwrap().location(),
        Some((0, 32).into())
    );
    assert!(matches!(
        policy.execute_control(&mut server, open()).unwrap(),
        super::super::ControlEffect::Window(OperationOutcome::Applied)
    ));
    assert!(server.set_keyboard_focus(Some(&second.id)));
    policy.dispatch_shortcuts(&mut server).unwrap();
    super::switching::tap(&mut server, &mut policy, 28);
    client.sync(&mut server);
    assert!(keys.lock().unwrap().contains(&(28, ClientKey::Pressed)));
    assert_eq!(
        server.window(&first.id).unwrap().location(),
        Some((0, 32).into())
    );
    assert_eq!(
        server.window(&second.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
}

#[test]
fn dragging_into_a_snap_tile_commits_the_preview_area_inside_the_panel_reservation() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (600, 400), 1.);
    let _panel = top_panel(&mut server);
    let mut app = Client::new(&mut server);
    let window = app.window(&mut server, (180, 120));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (100, 100).into());
    let time = InputTime::now();
    server.pointer_motion((120., 120.).into(), time);
    server.keyboard_key(Keycode::new(64), KeyState::Pressed, time);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((200., 1.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_motion((210., 65.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    app.sync(&mut server);
    assert_ne!(app.probe.sizes.last(), Some(&(300, 368)));
    server.pointer_button(0x110, ButtonState::Released, time);
    policy.recover_windows(&mut server);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 368)));
    app.commit(&mut server, &window.surface, (300, 368));
    let window = server.window(&window.id).unwrap();
    assert_eq!(window.location(), Some((300, 32).into()));
    assert_eq!(window.geometry().unwrap().size, (300, 368).into());
    assert_eq!(window.mode(), WindowMode::Normal);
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
    let identity = server.insert_client(server_socket).unwrap();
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
    let identity = server.insert_client(server_socket).unwrap();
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
        let identity = server.insert_client(server_socket).unwrap();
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
        let width = 940;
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

#[test]
fn aero_snap_edges_preserve_pre_snap_size_across_resnaps_and_restore_on_drag_or_keys() {
    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("aero.kdl"),
        "layout { default \"floating\"; }",
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (600, 400), 1.);
    let _panel = top_panel(&mut server);
    let mut app = Client::new(&mut server);
    let window = app.window(&mut server, (180, 120));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (140, 110).into());

    let time = InputTime::now();
    // 1. Drag into Left Edge -> snaps to Left Half (0, 32, 300, 368)
    server.pointer_motion((180., 130.).into(), time);
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, time);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((2., 200.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_button(0x110, ButtonState::Released, time);
    policy.recover_windows(&mut server);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 368)));
    app.commit(&mut server, &window.surface, (300, 368));
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 32).into())
    );

    // 2. Drag from Left Half directly to Bottom-Right Corner -> unsnaps in-flight to (180, 120)
    // and coalesces the drop re-snap (300, 184) while retaining (180, 120) as pre-snap restore!
    server.pointer_motion((150., 50.).into(), time);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((598., 396.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_button(0x110, ButtonState::Released, time);
    policy.recover_windows(&mut server);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(180, 120)));
    app.commit(&mut server, &window.surface, (180, 120));
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 184)));
    app.commit(&mut server, &window.surface, (300, 184));
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((300, 216).into())
    );
    assert_eq!(
        server
            .window(&window.id)
            .unwrap()
            .floating_snap()
            .unwrap()
            .restore
            .size,
        (180, 120).into()
    );

    // 3. Drag away from snapped quadrant into open desktop -> restores original (180, 120)!
    server.pointer_motion((450., 230.).into(), time);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((300., 200.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(180, 120)));
    app.commit(&mut server, &window.surface, (180, 120));
    server.pointer_button(0x110, ButtonState::Released, time);
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, time);
    policy.recover_windows(&mut server);
    assert!(server.window(&window.id).unwrap().floating_snap().is_none());
    assert_eq!(
        server.window(&window.id).unwrap().geometry().unwrap().size,
        (180, 120).into()
    );

    // 4. Keyboard directional snap via Super+Shift+Left/Up/Right:
    // Left -> Left Half; Up -> Top-Left; Right -> Top-Right; Down -> Right Half; Left -> Unsnap!
    assert_eq!(server.keyboard_focus(), Some(&window.id));
    chord(&mut server, &mut policy, &[125, 42, 105]);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 368)));
    app.commit(&mut server, &window.surface, (300, 368));
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 32).into())
    );

    chord(&mut server, &mut policy, &[125, 42, 103]);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 184)));
    app.commit(&mut server, &window.surface, (300, 184));
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 32).into())
    );

    chord(&mut server, &mut policy, &[125, 42, 106]);
    app.sync(&mut server);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((300, 32).into())
    );

    chord(&mut server, &mut policy, &[125, 42, 108]);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 368)));
    app.commit(&mut server, &window.surface, (300, 368));

    chord(&mut server, &mut policy, &[125, 42, 105]);
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(180, 120)));
    app.commit(&mut server, &window.surface, (180, 120));
    assert!(server.window(&window.id).unwrap().floating_snap().is_none());
}

#[test]
fn snap_assist_populates_remaining_slots_and_forwards_ordinary_typing_without_eating_keys() {
    use wayland_client::protocol::wl_keyboard::KeyState as ClientKey;

    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("assist.kdl"),
        "layout { default \"floating\"; }",
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (600, 400), 1.);
    let _panel = top_panel(&mut server);
    let mut app = Client::new(&mut server);
    let first = app.window(&mut server, (180, 120));
    let second = app.window(&mut server, (160, 110));
    let third = app.window(&mut server, (150, 100));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&first.id, (60, 90).into());
    server.place_window(&second.id, (140, 110).into());
    server.place_window(&third.id, (220, 130).into());

    let keys = super::switching::Keys::default();
    let _keyboard = app
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&app.queue.handle(), keys.clone());
    assert_eq!(server.keyboard_focus(), Some(&third.id));
    assert!(server.set_keyboard_focus(Some(&first.id)));
    policy.reconcile_windows(&mut server, true);
    app.sync(&mut server);

    // 1. Drag `first` to Left Half -> Snap Assist opens in Right Half with [third, second].
    let time = InputTime::now();
    server.pointer_motion((100., 110.).into(), time);
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, time);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((2., 200.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_button(0x110, ButtonState::Released, time);
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, time);
    policy.recover_windows(&mut server);
    app.sync(&mut server);
    app.commit(&mut server, &first.surface, (300, 368));

    // Clicking card 0 in Right Half snaps `third` into (300, 32, 300, 368) and focuses it.
    server.pointer_motion((450., 130.).into(), time);
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_button(0x110, ButtonState::Released, time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    app.sync(&mut server);
    assert_eq!(app.probe.sizes.last(), Some(&(300, 368)));
    app.commit(&mut server, &third.surface, (300, 368));
    assert_eq!(
        server.window(&third.id).unwrap().location(),
        Some((300, 32).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&third.id));

    // 2. Snap `second` into Top-Left quadrant via Super+Z, opening Snap Assist in Top-Right,
    // then verify ordinary typing ('a' = keycode 30) dismisses Snap Assist AND reaches `second`.
    assert!(server.set_keyboard_focus(Some(&second.id)));
    policy.reconcile_windows(&mut server, true);
    chord(&mut server, &mut policy, &[125, 44]);
    // Jump to group 3 (2x2 quadrant template on compact 600x400: key '3' = keycode 4).
    super::switching::tap(&mut server, &mut policy, 4);
    super::switching::tap(&mut server, &mut policy, 28);
    app.sync(&mut server);
    app.commit(&mut server, &second.surface, (300, 184));
    assert_eq!(
        server.window(&second.id).unwrap().location(),
        Some((0, 32).into())
    );

    keys.lock().unwrap().clear();
    super::switching::tap(&mut server, &mut policy, 30);
    super::switching::tap(&mut server, &mut policy, 28);
    app.sync(&mut server);
    let recorded = keys.lock().unwrap().clone();
    assert!(recorded.contains(&(30, ClientKey::Pressed)));
    assert!(recorded.contains(&(28, ClientKey::Pressed)));
}

#[test]
fn coupled_snap_divider_resizes_adjacent_windows_within_constraints_and_keeps_restore_sizes() {
    use afar_core::wayland::CursorImage;
    use smithay::input::pointer::CursorIcon;

    let mut server = WaylandServer::new().unwrap();
    let settings = Settings::parse(
        std::path::Path::new("divider.kdl"),
        "layout { default \"floating\"; }",
    )
    .unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
    output(&mut server, (600, 400), 1.);
    let _panel = top_panel(&mut server);
    let mut app = Client::new(&mut server);
    let left_win = app.window(&mut server, (180, 120));
    let right_win = app.window(&mut server, (160, 110));
    right_win.top.set_min_size(240, 0);
    right_win.surface.commit();
    app.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    server.place_window(&left_win.id, (60, 100).into());
    server.place_window(&right_win.id, (340, 100).into());

    // Snap left_win to Left Half and right_win to Right Half.
    assert!(server.set_keyboard_focus(Some(&left_win.id)));
    chord(&mut server, &mut policy, &[125, 42, 105]);
    app.sync(&mut server);
    app.commit(&mut server, &left_win.surface, (300, 368));

    assert!(server.set_keyboard_focus(Some(&right_win.id)));
    chord(&mut server, &mut policy, &[125, 42, 106]);
    app.sync(&mut server);
    app.commit(&mut server, &right_win.surface, (300, 368));

    // Hovering the shared vertical seam at x = 300 shows EwResize cursor.
    let time = InputTime::now();
    server.pointer_motion((300., 200.).into(), time);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(CursorIcon::EwResize)
    );

    // Drag divider right to x = 340 -> left_win becomes 340px, right_win becomes 260px.
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((340., 200.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    app.sync(&mut server);
    assert!(app.probe.sizes.contains(&(340, 368)));
    assert!(app.probe.sizes.contains(&(260, 368)));
    assert_eq!(
        server.window(&right_win.id).unwrap().location(),
        Some((340, 32).into())
    );

    // Drag further right to x = 420 while (340, 368)/(260, 368) are still in-flight:
    // coalesces behind the in-flight configure and clamps at x = 360 (min_size 240px).
    app.probe.sizes.clear();
    server.pointer_motion((420., 200.).into(), time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    server.pointer_button(0x110, ButtonState::Released, time);
    policy.dispatch_shortcuts(&mut server).unwrap();
    app.commit(&mut server, &left_win.surface, (340, 368));
    app.commit(&mut server, &right_win.surface, (260, 368));
    app.sync(&mut server);
    assert!(app.probe.sizes.contains(&(360, 368)));
    assert!(app.probe.sizes.contains(&(240, 368)));
    app.commit(&mut server, &left_win.surface, (360, 368));
    app.commit(&mut server, &right_win.surface, (240, 368));
    assert_eq!(
        server.window(&left_win.id).unwrap().location(),
        Some((0, 32).into())
    );
    assert_eq!(
        server.window(&right_win.id).unwrap().location(),
        Some((360, 32).into())
    );

    // Both windows still preserve their original pre-snap restore sizes!
    assert_eq!(
        server
            .window(&left_win.id)
            .unwrap()
            .floating_snap()
            .unwrap()
            .restore
            .size,
        (180, 120).into()
    );
    assert_eq!(
        server
            .window(&right_win.id)
            .unwrap()
            .floating_snap()
            .unwrap()
            .restore
            .size,
        (160, 110).into()
    );
}
