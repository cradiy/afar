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
