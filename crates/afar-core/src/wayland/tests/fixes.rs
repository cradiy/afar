use super::*;
use smithay::reexports::wayland_server::protocol::wl_registry::WlRegistry as ServerRegistry;
use wayland_client::protocol::wl_fixes;

#[derive(Default)]
struct Globals {
    fixes: Option<wl_fixes::WlFixes>,
    compositor: Option<u32>,
    changes: Vec<(String, bool)>,
}
type Log = Arc<Mutex<Globals>>;
impl Dispatch<wl_registry::WlRegistry, Log> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Log,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let mut globals = log.lock().unwrap();
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == "wl_fixes" {
                    assert_eq!(version, 1);
                    globals.fixes = Some(registry.bind(name, 1, qh, ()));
                } else if interface == "wl_compositor" {
                    globals.compositor = Some(name);
                }
                globals.changes.push((interface, true));
            }
            wl_registry::Event::GlobalRemove { name } => {
                globals.changes.push((name.to_string(), false))
            }
            _ => unreachable!(),
        }
    }
}
delegate_noop!(Probe: wl_fixes::WlFixes);

fn registry(client: &mut TestClient, server: &mut WaylandServer) -> (wl_registry::WlRegistry, Log) {
    let log = Log::default();
    let registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), log.clone());
    client.sync(server);
    (registry, log)
}

#[test]
fn registry_destruction_releases_the_resource_stops_broadcasts_and_preserves_bound_objects_and_other_clients()
 {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut other = TestClient::connect(&mut server);
    let (_other_registry, other_log) = registry(&mut other, &mut server);
    let (registry, log) = registry(&mut client, &mut server);
    let fixes = log.lock().unwrap().fixes.clone().unwrap();
    let compositor: wl_compositor::WlCompositor = registry.bind(
        log.lock().unwrap().compositor.unwrap(),
        6,
        &client.queue.handle(),
        (),
    );
    let old = compositor.create_surface(&client.queue.handle(), ());
    old.commit();
    client.sync(&mut server);
    let handle = server.display.handle();
    let owner = client.server_surface(&server, &old).client().unwrap();
    let old_registry = owner
        .object_from_protocol_id::<ServerRegistry>(&handle, registry.id().protocol_id())
        .unwrap();
    let numeric_id = registry.id().protocol_id();
    log.lock().unwrap().changes.clear();
    other_log.lock().unwrap().changes.clear();
    fixes.destroy_registry(&registry);
    client
        .connection
        .backend()
        .destroy_object(&registry.id())
        .unwrap();
    client.sync(&mut server);
    assert!(!old_registry.is_alive());

    // A new global and its removal reach surviving registries only.
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (12, 8).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );
    client.sync(&mut server);
    other.sync(&mut server);
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    other.sync(&mut server);
    assert!(log.lock().unwrap().changes.is_empty());
    let changes = other_log.lock().unwrap().changes.clone();
    assert!(
        changes
            .iter()
            .any(|(interface, added)| interface == "wl_output" && *added)
    );
    assert!(changes.iter().any(|(_, added)| !added));

    // Bound globals survive the registry, including requests after ID reuse.
    let surfaces: Vec<_> = (0..8)
        .map(|_| compositor.create_surface(&client.queue.handle(), ()))
        .collect();
    for surface in &surfaces {
        surface.commit();
    }
    fixes.destroy();
    client.sync(&mut server);
    let reused = surfaces
        .iter()
        .find(|surface| surface.id().protocol_id() == numeric_id)
        .expect("the registry delete_id must permit numerical ID reuse");
    assert!(client.server_surface(&server, reused).is_alive());
    assert!(!old_registry.is_alive());
    let survivor = other.create_surface();
    survivor.commit();
    other.sync(&mut server);
    assert!(other.server_surface(&server, &survivor).is_alive());
}
