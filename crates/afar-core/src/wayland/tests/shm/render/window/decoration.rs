use super::*;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, Mode},
};
use wayland_protocols_misc::server_decoration::client::{
    org_kde_kwin_server_decoration::{self, Mode as KdeMode, OrgKdeKwinServerDecoration},
    org_kde_kwin_server_decoration_manager::{
        self, Mode as KdeDefaultMode, OrgKdeKwinServerDecorationManager,
    },
};

delegate_noop!(Probe: ZxdgDecorationManagerV1);

impl Dispatch<OrgKdeKwinServerDecorationManager, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &OrgKdeKwinServerDecorationManager,
        event: org_kde_kwin_server_decoration_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let org_kde_kwin_server_decoration_manager::Event::DefaultMode { mode } = event {
            state
                .kde_default_modes
                .push(mode.into_result().unwrap());
        }
    }
}

impl Dispatch<OrgKdeKwinServerDecoration, Arc<Mutex<Vec<KdeMode>>>> for Probe {
    fn event(
        _: &mut Self,
        _: &OrgKdeKwinServerDecoration,
        event: org_kde_kwin_server_decoration::Event,
        modes: &Arc<Mutex<Vec<KdeMode>>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let org_kde_kwin_server_decoration::Event::Mode { mode } = event {
            modes.lock().unwrap().push(mode.into_result().unwrap());
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, Arc<Mutex<Vec<Mode>>>>
    for Probe
{
    fn event(
        _: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        modes: &Arc<Mutex<Vec<Mode>>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            modes.lock().unwrap().push(mode.into_result().unwrap());
        }
    }
}

#[test]
fn floating_csd_first_and_ssd_fallback_negotiation_retains_state_across_layouts_and_remapping() {
    let mut server = WaylandServer::new().unwrap();
    server.set_client_window_decorations(true);
    let mut client = TestClient::connect(&mut server);

    // 1. Native client without zxdg_toplevel_decoration_v1 defaults to ClientSide in Floating.
    let csd_only = Native::new(&client);
    let buffer = client.buffer(3, 1, wl_shm::Format::Argb8888);
    csd_only.map(&mut client, &mut server, &buffer);
    let csd_only_id = csd_only.id(&server, &client);
    assert_eq!(
        server.window(&csd_only_id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );

    // 2. Native client binding zxdg_toplevel_decoration_v1 gets CSD-first when requesting
    // ClientSide and falls back to Afar SSD when requesting ServerSide or unsetting mode.
    let native = Native::new(&client);
    let modes = Arc::new(Mutex::new(Vec::new()));
    let decoration = client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&native.top, &client.queue.handle(), modes.clone());
    decoration.set_mode(Mode::ServerSide);
    let serial = native.initial(&mut client, &mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ServerSide]);
    native.xdg.ack_configure(serial);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    let id = native.id(&server, &client);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );
    server.place_window(&id, (0, 0).into());

    // Client opts into ClientSide at runtime -> Afar respects it immediately.
    decoration.set_mode(Mode::ClientSide);
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [Mode::ServerSide, Mode::ClientSide]
    );
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );

    // Client unsets preference -> falls back to Afar SSD in Floating.
    decoration.unset_mode();
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [Mode::ServerSide, Mode::ClientSide, Mode::ServerSide]
    );
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );

    // Switching to tiled/scrolling layout forces Borderless visuals + Mode::ServerSide protocol.
    server.set_client_window_decorations(false);
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::Borderless
    );
    assert_eq!(
        server.window(&csd_only_id).unwrap().effective_decoration(),
        EffectiveDecoration::Borderless
    );

    // Even if client asks for ClientSide while tiled, tiled stays ServerSide/Borderless,
    // and upon returning to Floating restores the client's ClientSide preference.
    decoration.set_mode(Mode::ClientSide);
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::Borderless
    );
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    server.set_client_window_decorations(true);
    native.map(&mut client, &mut server, &buffer);
    assert!(server.window(&id).unwrap().is_mapped());
    assert_eq!(modes.lock().unwrap().last(), Some(&Mode::ClientSide));
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );

    // Per-app and title-glob titlebar overrides force SSD or CSD in Floating,
    // reacting immediately to dynamic app_id and title changes.
    native.top.set_app_id("demo.force_ssd".into());
    native.top.set_title("main.rs".into());
    client.sync(&mut server);
    server.set_titlebar_overrides(vec![
        crate::wayland::TitlebarRule {
            app_id: Some("demo.*".to_string()),
            title: None,
            enabled: true,
        },
        crate::wayland::TitlebarRule {
            app_id: Some("demo.*".to_string()),
            title: Some("*.csd".to_string()),
            enabled: false,
        },
    ]);
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );
    assert_eq!(modes.lock().unwrap().last(), Some(&Mode::ServerSide));

    native.top.set_title("panel.csd".into());
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );
    assert_eq!(modes.lock().unwrap().last(), Some(&Mode::ClientSide));

    native.top.set_title("main.rs".into());
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );

    decoration.destroy();
    client.sync(&mut server);
    native.destroy();
    csd_only.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).is_none());
}

#[test]
fn ssd_titlebar_splits_outer_and_content_geometry_across_popups_modes_and_constraints() {
    use wayland_protocols::xdg::shell::client::xdg_surface;

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (400, 300).into(),
            scale: 1.0,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server.set_client_window_decorations(true);

    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let modes = Arc::new(Mutex::new(Vec::new()));
    let _decoration = client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&native.top, &client.queue.handle(), modes.clone());
    let buffer = client.buffer(120, 80, wl_shm::Format::Argb8888);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (40, 20).into());

    let window = server.window(&id).unwrap();
    assert_eq!(
        window.effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );
    assert_eq!(window.titlebar_height(), 34);
    assert_eq!(window.geometry().unwrap().size, (120, 114).into());

    // A child popup anchored at (10, 10) inside client surface opens at outer (40+10, 20+34+10).
    let popup_log = super::popup::Log::default();
    let popup_surface = client.create_surface();
    let positioner = client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&client.queue.handle(), ());
    positioner.set_size(20, 20);
    positioner.set_anchor_rect(10, 10, 1, 1);
    positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    let popup_xdg: xdg_surface::XdgSurface = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
        &popup_surface,
        &client.queue.handle(),
        popup_log.clone(),
    );
    let popup_role = popup_xdg.get_popup(
        Some(&native.xdg),
        &positioner,
        &client.queue.handle(),
        popup_log.clone(),
    );
    popup_surface.commit();
    client.sync(&mut server);
    let popup_serial = popup_log
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            super::popup::Event::Surface(_, serial) => Some(*serial),
            _ => None,
        })
        .unwrap();
    popup_xdg.ack_configure(popup_serial);
    let popup_buf = client.buffer(20, 20, wl_shm::Format::Argb8888);
    popup_buf.attach(&popup_surface);
    popup_surface.commit();
    client.sync(&mut server);
    let popup_id = server.popups().next().unwrap().id().clone();
    assert_eq!(
        server.popup_location(&popup_id).unwrap(),
        (50.0, 64.0).into()
    );
    popup_role.destroy();
    popup_xdg.destroy();
    popup_surface.destroy();
    positioner.destroy();
    client.sync(&mut server);

    // Maximizing allocates outer work_area (400, 300) and configures client height 300 - 34 = 266.
    assert!(server.change_window_mode(&id, WindowModeAction::ToggleMaximize));
    client.sync(&mut server);
    let (max_serial, max_configure, _) = mode::latest(&native);
    assert_eq!(max_configure, (400, 266));
    let max_buf = client.buffer(400, 266, wl_shm::Format::Argb8888);
    native.xdg.ack_configure(max_serial);
    max_buf.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(server.window(&id).unwrap().titlebar_height(), 34);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (400, 300).into()
    );

    // Fullscreen drops titlebar height to 0 and configures full output (400, 300).
    assert!(server.change_window_mode(&id, WindowModeAction::ToggleFullscreen));
    client.sync(&mut server);
    let (fs_serial, fs_configure, _) = mode::latest(&native);
    assert_eq!(fs_configure, (400, 300));
    let fs_buf = client.buffer(400, 300, wl_shm::Format::Argb8888);
    native.xdg.ack_configure(fs_serial);
    fs_buf.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::Borderless
    );
    assert_eq!(server.window(&id).unwrap().titlebar_height(), 0);

    // Restore returns cleanly to Normal with original outer size (120, 114) => content (120, 80).
    assert!(server.change_window_mode(&id, WindowModeAction::Restore));
    client.sync(&mut server);
    let (restore_serial, restore_configure, _) = mode::latest(&native);
    assert_eq!(restore_configure, (120, 80));
    native.xdg.ack_configure(restore_serial);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(server.window(&id).unwrap().titlebar_height(), 34);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (120, 114).into()
    );
}

#[test]
fn outer_size_constraints_preserve_x11_increments_and_aspect_with_titlebar() {
    use smithay::reexports::x11rb::properties::{AspectRatio, WmSizeHints};
    let hints = WmSizeHints {
        min_size: Some((40, 30)),
        max_size: Some((200, 120)),
        base_size: Some((0, 0)),
        size_increment: Some((10, 5)),
        aspect: Some((
            AspectRatio {
                numerator: 2,
                denominator: 1,
            },
            AspectRatio {
                numerator: 2,
                denominator: 1,
            },
        )),
        ..Default::default()
    };
    let outer_constraints = WindowSizeConstraints::for_x11_hints_test(hints, 34);
    // Requested outer (143, 115) -> content (143, 81) -> constrained content (140, 70) -> outer (140, 104).
    assert_eq!(outer_constraints.constrain((143, 115).into()), (140, 104).into());
}

#[test]
fn ssd_titlebar_renders_and_routes_drag_double_click_resize_and_buttons() {
    use smithay::backend::input::{ButtonState, InputTime};

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (400, 300).into(),
            scale: 1.0,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server.set_client_window_decorations(true);
    server.set_appearance(Appearance {
        corner_radius: 10,
        focus_width: 0,
        focus_color: [0.0; 4],
        ..Appearance::default()
    });

    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    native.top.set_title("My Term".into());
    let modes = Arc::new(Mutex::new(Vec::new()));
    let _decoration = client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&native.top, &client.queue.handle(), modes.clone());
    let buffer = scene::solid(&client, (160, 80), 0xff224488);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (40, 30).into());

    // Render with Pixman: top-left corner at (40, 30) is rounded (background pixel),
    // titlebar interior at (40 + 80, 30 + 17) has the dark titlebar background,
    // and client interior at (40 + 80, 30 + 34 + 10) has client blue (0xff224488).
    let mut canvas = scene::Canvas::new((400, 300), (0, 0), 1.0);
    let (pixels, _) = canvas.draw(&server);
    let at = |x: usize, y: usize| pixels[y * 400 + x];
    assert_eq!(at(40, 30), 0xff000000);
    let bar_pixel = at(120, 47);
    assert_ne!(bar_pixel, 0xff000000);
    assert_ne!(bar_pixel, 0xff224488);
    assert_eq!(at(120, 74), 0xff224488);

    // 1. Drag blank titlebar > 4px moves the window without notifying client.
    server.pointer_motion((70.0, 47.0).into(), InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    server.pointer_motion((100.0, 62.0).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    assert_eq!(server.window(&id).unwrap().location(), Some((70, 45).into()));

    // 2. Top 4px edge drag resizes the window height/width.
    server.pointer_motion((150.0, 46.5).into(), InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    server.pointer_motion((150.0, 36.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    let (_, resize_cfg, _) = mode::latest(&native);
    assert_eq!(resize_cfg.1, 90);
    let taller = scene::solid(&client, (160, 90), 0xff224488);
    let (serial, _, _) = mode::latest(&native);
    native.xdg.ack_configure(serial);
    taller.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().location(), Some((70, 35).into()));
    assert_eq!(server.window(&id).unwrap().geometry().unwrap().size, (160, 124).into());

    // 3. Pressing Close button and dragging outside before releasing must NOT close.
    let close_x = f64::from(70 + 160 - 8 - 14);
    let close_y = f64::from(35 + 17);
    server.pointer_motion((close_x, close_y).into(), InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    server.pointer_motion((close_x - 60.0, close_y).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().closes, 0);

    // 4. Double-clicking blank titlebar maximizes.
    server.pointer_motion((95.0, 52.0).into(), InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    client.sync(&mut server);
    let (max_serial, max_size, _) = mode::latest(&native);
    assert_eq!(max_size, (400, 266));
    let max_buf = scene::solid(&client, (400, 266), 0xff224488);
    native.xdg.ack_configure(max_serial);
    max_buf.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);

    // 5. Clicking Minimize button minimizes, and restoring allows clicking Close.
    let max_min_x = f64::from(400 - 8 - 28 * 3 - 8 + 14);
    server.pointer_motion((max_min_x, 2.0).into(), InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    assert!(server.window(&id).unwrap().is_minimized());
    server.set_window_minimized(&id, false);
    assert!(!server.window(&id).unwrap().is_minimized());

    // 6. Clicking Close inside button executes Close.
    let max_close_x = f64::from(400 - 8 - 14);
    server.pointer_motion((max_close_x, 2.0).into(), InputTime::now());
    assert!(server.titlebar_press(0x110, InputTime::now()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().closes, 1);
}

#[test]
fn xdg_decoration_always_replies_with_configure_on_rejected_mode_requests_and_recreation() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let modes = Arc::new(Mutex::new(Vec::new()));
    let mut decoration = client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&native.top, &client.queue.handle(), modes.clone());
    let initial_serial = native.initial(&mut client, &mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ServerSide]);
    let buffer = client.buffer(4, 2, wl_shm::Format::Argb8888);
    native.xdg.ack_configure(initial_serial);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);

    // Rejected ClientSide request in tiled mode must still reply with ServerSide + xdg configure.
    let before = native.events.lock().unwrap().serials.len();
    decoration.set_mode(Mode::ClientSide);
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ServerSide, Mode::ServerSide]);
    assert!(native.events.lock().unwrap().serials.len() > before);

    // Unsetting mode must likewise reply with a fresh ServerSide + xdg configure.
    let before = native.events.lock().unwrap().serials.len();
    decoration.unset_mode();
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [Mode::ServerSide, Mode::ServerSide, Mode::ServerSide]
    );
    assert!(native.events.lock().unwrap().serials.len() > before);

    // Recreating the decoration object on an already-configured toplevel must reply immediately.
    decoration.destroy();
    client.sync(&mut server);
    let recreate_modes = Arc::new(Mutex::new(Vec::new()));
    let before = native.events.lock().unwrap().serials.len();
    decoration = client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&native.top, &client.queue.handle(), recreate_modes.clone());
    client.sync(&mut server);
    assert_eq!(*recreate_modes.lock().unwrap(), [Mode::ServerSide]);
    assert!(native.events.lock().unwrap().serials.len() > before);

    decoration.destroy();
    native.destroy();
    client.sync(&mut server);
}

#[test]
fn kde_server_decoration_negotiates_across_layouts_overrides_and_prevents_loops() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    client.sync(&mut server);
    assert_eq!(client.probe.kde_default_modes, [KdeDefaultMode::Server]);

    // Pre-creating KDE decoration before get_toplevel initializes and syncs when toplevel arrives.
    let early_surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let early_modes = Arc::new(Mutex::new(Vec::new()));
    let early_kde = client
        .probe
        .kde_decorations
        .as_ref()
        .unwrap()
        .create(&early_surface, &client.queue.handle(), early_modes.clone());
    client.sync(&mut server);
    assert_eq!(*early_modes.lock().unwrap(), [KdeMode::Server]);
    early_kde.release();
    early_surface.destroy();
    client.sync(&mut server);

    // Tiled mode advertises Server, ignores ack echoes, rejects Client once without looping.
    let native = Native::new(&client);
    let modes = Arc::new(Mutex::new(Vec::new()));
    let kde = client
        .probe
        .kde_decorations
        .as_ref()
        .unwrap()
        .create(&native.surface, &client.queue.handle(), modes.clone());
    let buffer = client.buffer(4, 2, wl_shm::Format::Argb8888);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    assert_eq!(*modes.lock().unwrap(), [KdeMode::Server]);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::Borderless
    );

    // Acknowledging the server's chosen mode must not echo back.
    kde.request_mode(KdeMode::Server);
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [KdeMode::Server]);

    // Requesting Client while tiled emits one Server rejection and suppresses identical repeats.
    kde.request_mode(KdeMode::Client);
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [KdeMode::Server, KdeMode::Server]);
    kde.request_mode(KdeMode::Client);
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [KdeMode::Server, KdeMode::Server]);

    // Switching to Floating honors the client's remembered Client request.
    server.set_client_window_decorations(true);
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [KdeMode::Server, KdeMode::Server, KdeMode::Client]
    );
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );

    // Client can toggle None (borderless) and Server (Afar SSD) in Floating.
    kde.request_mode(KdeMode::None);
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [
            KdeMode::Server,
            KdeMode::Server,
            KdeMode::Client,
            KdeMode::None
        ]
    );
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::Borderless
    );

    kde.request_mode(KdeMode::Server);
    client.sync(&mut server);
    assert_eq!(
        *modes.lock().unwrap(),
        [
            KdeMode::Server,
            KdeMode::Server,
            KdeMode::Client,
            KdeMode::None,
            KdeMode::Server
        ]
    );
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );

    // Per-app titlebar overrides drive KDE decoration mode as well.
    native.top.set_app_id("demo.kde".into());
    client.sync(&mut server);
    server.set_titlebar_overrides(vec![crate::wayland::TitlebarRule {
        app_id: Some("demo.*".to_string()),
        title: None,
        enabled: false,
    }]);
    client.sync(&mut server);
    assert_eq!(modes.lock().unwrap().last(), Some(&KdeMode::Client));
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ClientSide
    );

    // New clients binding in Floating with titlebars disabled see DefaultMode::Client.
    server.set_titlebar_overrides(Vec::new());
    server.set_titlebars_enabled(false);
    let mut floating_client = TestClient::connect(&mut server);
    floating_client.sync(&mut server);
    assert_eq!(
        floating_client.probe.kde_default_modes,
        [KdeDefaultMode::Client]
    );

    kde.release();
    native.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).is_none());
}
