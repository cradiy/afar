use super::*;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, Mode},
};

delegate_noop!(Probe: ZxdgDecorationManagerV1);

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

    // Per-app titlebar overrides force SSD or CSD in Floating even without protocol object.
    native.top.set_app_id("demo.force_ssd".into());
    client.sync(&mut server);
    let mut overrides = std::collections::HashMap::new();
    overrides.insert("demo.force_ssd".to_string(), true);
    server.set_titlebar_overrides(overrides);
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().effective_decoration(),
        EffectiveDecoration::ServerSideTitlebar
    );
    assert_eq!(modes.lock().unwrap().last(), Some(&Mode::ServerSide));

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
