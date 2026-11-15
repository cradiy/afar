use super::*;
use wayland_protocols::xdg::toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1 as Manager;

type Global = Arc<Mutex<Option<Manager>>>;
impl Dispatch<wl_registry::WlRegistry, Global> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &Global,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "xdg_toplevel_tag_manager_v1"
        {
            assert_eq!(version, 1);
            *global.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);

fn manager(client: &mut TestClient, server: &mut WaylandServer) -> Manager {
    let global = Global::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    global.lock().unwrap().clone().unwrap()
}

#[test]
fn toplevel_tags_apply_without_a_commit_and_remain_independent_of_title_and_app_id() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_desktop_observations();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let native = Native::new(&client);
    native.top.set_title("Document".into());
    native.top.set_app_id("org.example.Editor".into());
    manager.set_toplevel_tag(&native.top, "main window".into());
    manager.set_toplevel_description(&native.top, "主窗口".into());
    client.sync(&mut server);
    let id = native.id(&server, &client);
    let window = server.window(&id).unwrap();
    assert!(!window.is_mapped());
    assert_eq!(window.tag().as_deref(), Some("main window"));
    assert_eq!(window.description().as_deref(), Some("主窗口"));
    let image = pixels(&client, 8);
    native.map(&mut client, &mut server, &image);
    assert_eq!(
        server.window(&id).unwrap().tag().as_deref(),
        Some("main window")
    );
    assert_eq!(
        server.window(&id).unwrap().description().as_deref(),
        Some("主窗口")
    );
    server.observe_desktop(|_, _| ());
    manager.set_toplevel_tag(&native.top, "settings".into());
    client.sync(&mut server);
    server.observe_desktop(|_, changes| {
        assert!(matches!(changes.windows.get(&id), Some(WindowChange::Full)));
        assert!(!changes.order);
    });
    let window = server.window(&id).unwrap();
    assert_eq!(window.tag().as_deref(), Some("settings"));
    assert_eq!(window.description().as_deref(), Some("主窗口"));
    assert_eq!(window.title().as_deref(), Some("Document"));
    assert_eq!(window.app_id().as_deref(), Some("org.example.Editor"));
    manager.set_toplevel_description(&native.top, String::new());
    client.sync(&mut server);
    server.observe_desktop(|_, changes| {
        assert!(matches!(changes.windows.get(&id), Some(WindowChange::Full)));
        assert!(!changes.order);
    });
    manager.set_toplevel_tag(&native.top, String::new());
    manager.destroy();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().tag().as_deref(), Some(""));
    assert_eq!(
        server.window(&id).unwrap().description().as_deref(),
        Some("")
    );
}

#[test]
fn toplevel_tags_are_discarded_on_unmap_but_initial_handshakes_keep_new_metadata() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let native = Native::new(&client);
    manager.set_toplevel_tag(&native.top, "settings".into());
    manager.set_toplevel_description(&native.top, "Preferences".into());
    let image = pixels(&client, 8);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    let window = server.window(&id).unwrap();
    assert!(!window.is_mapped());
    assert!(window.tag().is_none());
    assert!(window.description().is_none());
    manager.set_toplevel_tag(&native.top, "new purpose".into());
    native.map(&mut client, &mut server, &image);
    assert_eq!(
        server.window(&id).unwrap().tag().as_deref(),
        Some("new purpose")
    );
    assert!(server.window(&id).unwrap().description().is_none());
}

#[test]
fn replacement_toplevels_on_the_same_surface_do_not_inherit_retired_tags() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let old = Native::new(&client);
    manager.set_toplevel_tag(&old.top, "old role".into());
    manager.set_toplevel_description(&old.top, "Old description".into());
    client.sync(&mut server);
    let old_id = old.id(&server, &client);
    let retained = server.window(&old_id).unwrap().tag().unwrap();
    old.top.destroy();
    old.xdg.destroy();
    client.sync(&mut server);
    let fresh = Native::on_surface(&client, old.surface.clone());
    client.sync(&mut server);
    let id = fresh.id(&server, &client);
    assert_ne!(id, old_id);
    assert_eq!(id.surface, old_id.surface);
    assert!(server.window(&id).unwrap().tag().is_none());
    assert!(server.window(&id).unwrap().description().is_none());
    manager.set_toplevel_tag(&fresh.top, "fresh role".into());
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().tag().as_deref(),
        Some("fresh role")
    );
    assert_eq!(&*retained, "old role");
}

#[test]
fn repeated_tags_are_allowed_across_windows_and_disconnect_cleans_only_their_owner() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let ma = manager(&mut a, &mut server);
    let mb = manager(&mut b, &mut server);
    let first = Native::new(&a);
    let second = Native::new(&a);
    let other = Native::new(&b);
    ma.set_toplevel_tag(&first.top, "settings".into());
    ma.set_toplevel_tag(&second.top, "settings".into());
    mb.set_toplevel_tag(&other.top, "settings".into());
    mb.set_toplevel_description(&other.top, "Other client".into());
    a.sync(&mut server);
    b.sync(&mut server);
    let a_id = first.id(&server, &a);
    let a2_id = second.id(&server, &a);
    let b_id = other.id(&server, &b);
    ma.set_toplevel_tag(&first.top, "changed".into());
    a.sync(&mut server);
    assert_eq!(
        server.window(&a_id).unwrap().tag().as_deref(),
        Some("changed")
    );
    assert_eq!(
        server.window(&a2_id).unwrap().tag().as_deref(),
        Some("settings")
    );
    assert_eq!(
        server.window(&b_id).unwrap().tag().as_deref(),
        Some("settings")
    );
    a.disconnect(&mut server);
    assert!(server.window(&a_id).is_none());
    assert!(server.window(&a2_id).is_none());
    assert_eq!(
        server.window(&b_id).unwrap().description().as_deref(),
        Some("Other client")
    );
}

#[test]
fn tags_on_inert_toplevels_do_not_modify_retired_surface_state() {
    use smithay::wayland::{compositor::with_states, xdg_toplevel_tag::XdgToplevelTagSurfaceData};
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let native = Native::new(&client);
    manager.set_toplevel_tag(&native.top, "retired".into());
    client.sync(&mut server);
    let surface = client.server_surface(&server, &native.surface);
    native.surface.destroy();
    client.sync(&mut server);
    manager.set_toplevel_tag(&native.top, "ignored".into());
    manager.set_toplevel_description(&native.top, "ignored".into());
    client.sync(&mut server);
    let (tag, description) = with_states(&surface, |states| {
        let data = states.data_map.get::<XdgToplevelTagSurfaceData>().unwrap();
        (data.tag(), data.description())
    });
    assert_eq!(tag.as_deref(), Some("retired"));
    assert!(description.is_none());
    native.top.destroy();
    native.xdg.destroy();
    client.sync(&mut server);
    assert!(server.windows().next().is_none());
}
