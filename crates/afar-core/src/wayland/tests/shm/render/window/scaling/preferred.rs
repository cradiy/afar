use super::*;

struct CompositorVersion(u32);

impl Dispatch<wl_registry::WlRegistry, CompositorVersion> for Probe {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        requested: &CompositorVersion,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_compositor"
        {
            assert_eq!(version, 6);
            state.compositor = Some(registry.bind(name, requested.0, qh, ()));
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Preference {
    Scale(i32),
    Transform(ClientTransform),
}
type Preferences = Arc<Mutex<Vec<Preference>>>;

impl Dispatch<wl_surface::WlSurface, Preferences> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        log: &Preferences,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::PreferredBufferScale { factor } => {
                log.lock().unwrap().push(Preference::Scale(factor))
            }
            wl_surface::Event::PreferredBufferTransform { transform } => log
                .lock()
                .unwrap()
                .push(Preference::Transform(transform.into_result().unwrap())),
            wl_surface::Event::Enter { .. } | wl_surface::Event::Leave { .. } => (),
            _ => panic!("unexpected surface event"),
        }
    }
}

fn bind(client: &mut TestClient, server: &mut WaylandServer, version: u32) {
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), CompositorVersion(version));
    client.sync(server);
}

fn surface(client: &TestClient) -> (wl_surface::WlSurface, Preferences) {
    let log = Preferences::default();
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), log.clone());
    (surface, log)
}

fn preferences(log: &Preferences) -> Vec<Preference> {
    std::mem::take(&mut *log.lock().unwrap())
}

#[test]
fn v6_preferences_precede_first_commit_and_do_not_apply_client_buffer_state() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, 1.25);
    let mut client = TestClient::connect(&mut server);
    bind(&mut client, &mut server, 6);
    let (surface, log) = surface(&client);
    client.sync(&mut server);
    assert_eq!(preferences(&log), [Preference::Scale(2)]);
    let scales = Scales::default();
    let fractional = fractional(&client, &surface, &scales);
    client.sync(&mut server);
    assert_eq!(take(&scales), [(fractional.id().protocol_id(), 150)]);
    assert!(preferences(&log).is_empty());
    let buffer = image(&client, (6, 4), RED);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    let original = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &original), [RED; 24]);
    surface.set_buffer_scale(2);
    client.sync(&mut server);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (6, 4).into());
    surface.commit();
    client.sync(&mut server);
    let scaled = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &scaled), [RED; 6]);
    output(&mut server, 1.75);
    client.sync(&mut server);
    assert!(preferences(&log).is_empty());
    assert_eq!(take(&scales), [(fractional.id().protocol_id(), 210)]);
    output(&mut server, 2.25);
    client.sync(&mut server);
    assert_eq!(preferences(&log), [Preference::Scale(3)]);
    assert_eq!(take(&scales), [(fractional.id().protocol_id(), 270)]);
    assert_eq!(server.surface_content(&id).unwrap().buffer_scale, 2);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (3, 2).into());
    assert_eq!(render_pixels(&mut renderer, &original), [RED; 24]);
}

#[test]
fn unmapped_and_synchronized_surfaces_receive_preferences_across_output_replacement() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    bind(&mut client, &mut server, 6);
    let (parent, parent_log) = surface(&client);
    let (child, child_log) = surface(&client);
    let _role = client.subsurface(&child, &parent);
    client.sync(&mut server);
    assert!(preferences(&parent_log).is_empty());
    assert!(preferences(&child_log).is_empty());
    output(&mut server, 1.5);
    client.sync(&mut server);
    assert_eq!(preferences(&parent_log), [Preference::Scale(2)]);
    assert_eq!(preferences(&child_log), [Preference::Scale(2)]);
    output(&mut server, 1.5001);
    client.sync(&mut server);
    assert!(preferences(&parent_log).is_empty());
    assert!(preferences(&child_log).is_empty());
    server.remove_output(&server.output_identity().unwrap());
    let (waiting, waiting_log) = surface(&client);
    client.sync(&mut server);
    assert!(preferences(&parent_log).is_empty());
    assert!(preferences(&child_log).is_empty());
    assert!(preferences(&waiting_log).is_empty());
    output(&mut server, 1.0);
    client.sync(&mut server);
    assert_eq!(preferences(&parent_log), [Preference::Scale(1)]);
    assert_eq!(preferences(&child_log), [Preference::Scale(1)]);
    assert!(preferences(&waiting_log).is_empty());
    child.destroy();
    client.sync(&mut server);
    output(&mut server, 2.0);
    client.sync(&mut server);
    assert_eq!(preferences(&parent_log), [Preference::Scale(2)]);
    assert_eq!(preferences(&waiting_log), [Preference::Scale(2)]);
    assert!(preferences(&child_log).is_empty());
    parent.destroy();
    waiting.destroy();
    client.sync(&mut server);
}

#[test]
fn v5_surfaces_remain_usable_without_receiving_v6_preferences() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, 1.5);
    let mut client = TestClient::connect(&mut server);
    bind(&mut client, &mut server, 5);
    let (surface, log) = surface(&client);
    let buffer = image(&client, (4, 2), GREEN);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    output(&mut server, 2.25);
    client.sync(&mut server);
    assert!(preferences(&log).is_empty());
    let id = client.server_surface(&server, &surface).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    let element = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &element), [GREEN; 8]);
}
