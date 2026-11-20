use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer_role,
};

fn configuration(size: (i32, i32), scale: f64) -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: size.into(),
        scale,
        refresh_millihertz: 60_000,
        location: (20, 30).into(),
    }
}

#[test]
fn initial_and_remapped_bounds_use_current_logical_work_area_without_early_configures() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    client.sync(&mut server);
    server.publish_output(OutputDescription::nested(), configuration((400, 300), 1.25));
    client.sync(&mut server);
    assert!(native.events.lock().unwrap().serials.is_empty());
    let image = scene::solid(&client, (4, 2), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    assert_eq!(native.events.lock().unwrap().bounds, [(0, 320, 240)]);
    let id = native.id(&server, &client);
    server.place_window(&id, (20, 30).into());
    server.activate_window(&id);
    client.sync(&mut server);
    let count = native.events.lock().unwrap().serials.len();
    // An output move changes placement coordinates, not recommended dimensions.
    let mut moved = configuration((400, 300), 1.25);
    moved.location = (0, 0).into();
    server.configure_output(&server.output_identity().unwrap(), moved);
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    assert_eq!(native.events.lock().unwrap().bounds.len(), 1);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    let count = native.events.lock().unwrap().serials.len();
    server.configure_output(
        &server.output_identity().unwrap(),
        configuration((600, 400), 2.),
    );
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    native.map(&mut client, &mut server, &image);
    let events = native.events.lock().unwrap();
    assert_eq!(events.bounds.last(), Some(&(count, 300, 200)));
    assert_eq!(events.serials.len(), count + 1);
}

#[test]
fn panel_and_output_lifecycles_update_bounds_without_forcing_floating_size_or_focus() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration((40, 30), 1.));
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = scene::solid(&client, (4, 2), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (20, 30).into());
    server.activate_window(&id);
    client.sync(&mut server);
    let mut desktop = layer::Shell::new(&mut server);
    let panel = desktop.layer(
        shell::Layer::Top,
        (0, 3),
        layer_role::Anchor::Top | layer_role::Anchor::Left | layer_role::Anchor::Right,
        3,
        layer_role::KeyboardInteractivity::None,
    );
    let _panel_image = panel.map(&mut desktop, &mut server, (40, 3), 0xff0000ff);
    client.sync(&mut server);
    assert_eq!(
        native
            .events
            .lock()
            .unwrap()
            .bounds
            .last()
            .map(|&(_, w, h)| (w, h)),
        Some((40, 27))
    );
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 2).into()
    );
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&id));
    panel.role.destroy();
    panel.surface.destroy();
    desktop.client.sync(&mut server);
    client.sync(&mut server);
    assert_eq!(
        native
            .events
            .lock()
            .unwrap()
            .bounds
            .last()
            .map(|&(_, w, h)| (w, h)),
        Some((40, 30))
    );
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    assert_eq!(
        native
            .events
            .lock()
            .unwrap()
            .bounds
            .last()
            .map(|&(_, w, h)| (w, h)),
        Some((0, 0))
    );
    server.publish_output(OutputDescription::nested(), configuration((32, 24), 1.));
    client.sync(&mut server);
    assert_eq!(
        native
            .events
            .lock()
            .unwrap()
            .bounds
            .last()
            .map(|&(_, w, h)| (w, h)),
        Some((32, 24))
    );
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 2).into()
    );
}

#[test]
fn new_bounds_do_not_replace_an_in_flight_mode_size_or_its_commit_barrier() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration((8, 4), 1.));
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let image = scene::solid(&client, (4, 2), 0xffff0000);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    server.place_window(&id, (20, 30).into());
    server.change_window_mode(&id, crate::wayland::WindowModeAction::SetMaximized(true));
    client.sync(&mut server);
    let count = native.events.lock().unwrap().serials.len();
    server.configure_output(
        &server.output_identity().unwrap(),
        configuration((6, 3), 1.),
    );
    client.sync(&mut server);
    let (serial, size, _) = mode::latest(&native);
    assert_eq!(size, (8, 4));
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 1);
    assert_eq!(
        native.events.lock().unwrap().bounds.last(),
        Some(&(count, 6, 3))
    );
    assert_eq!(
        server.window(&id).unwrap().mode(),
        crate::wayland::WindowMode::Normal
    );
    native.xdg.ack_configure(serial);
    let old_size = scene::solid(&client, (8, 4), 0xffff0000);
    old_size.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().mode(),
        crate::wayland::WindowMode::Maximized
    );
    assert_eq!(mode::latest(&native).1, (6, 3));
    assert_eq!(native.events.lock().unwrap().bounds.len(), 2);
    native.xdg.ack_configure(mode::latest(&native).0);
    let new_size = scene::solid(&client, (6, 3), 0xffff0000);
    new_size.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_changing_mode());
}

impl Dispatch<wl_registry::WlRegistry, u32> for Probe {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        version: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "xdg_wm_base"
        {
            state.xdg = Some(registry.bind(name, *version, qh, ()));
        }
    }
}

#[test]
fn bounds_start_at_xdg_shell_v4_without_sending_unusable_updates_to_v3_clients() {
    for version in [3, 4] {
        let mut server = WaylandServer::new().unwrap();
        server.publish_output(OutputDescription::nested(), configuration((40, 30), 1.));
        let mut client = TestClient::connect(&mut server);
        let _registry = client
            .connection
            .display()
            .get_registry(&client.queue.handle(), version);
        client.sync(&mut server);
        let native = Native::new(&client);
        native.initial(&mut client, &mut server);
        let initial = native.events.lock().unwrap().serials.len();
        server.configure_output(
            &server.output_identity().unwrap(),
            configuration((32, 24), 1.),
        );
        client.sync(&mut server);
        let events = native.events.lock().unwrap();
        if version == 3 {
            assert!(events.bounds.is_empty());
            assert_eq!(events.serials.len(), initial);
        } else {
            assert_eq!(events.bounds, [(0, 40, 30), (1, 32, 24)]);
            assert_eq!(events.serials.len(), initial + 1);
        }
    }
}
