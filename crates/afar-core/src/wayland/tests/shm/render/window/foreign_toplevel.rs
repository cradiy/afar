use super::*;
use crate::wayland::tests::foreign_toplevel::{Event, Watcher, events, metadata};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1;

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (12, 8).into(),
            scale: 1.,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server
}

#[test]
fn native_mapping_metadata_and_replacement_publish_distinct_complete_lifetimes() {
    let mut server = server();
    let mut watcher = Watcher::new(&mut server);
    let mut app = TestClient::connect(&mut server);
    let native = Native::new(&app);
    native.top.set_title("Editor".into());
    native.top.set_app_id("org.example.Editor".into());
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert!(watcher.handles().is_empty());
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut app, &mut server, &image);
    watcher.sync(&mut server);
    let first = watcher.handles()[0].clone();
    let initial = metadata(&first);
    assert_eq!(
        (initial.title.as_str(), initial.app_id.as_str()),
        ("Editor", "org.example.Editor")
    );
    assert_eq!(
        events(&first).lock().unwrap().events,
        [Event::Identifier, Event::Title, Event::AppId, Event::Done]
    );
    assert!(
        !initial.identifier.is_empty()
            && initial.identifier.len() <= 32
            && initial
                .identifier
                .bytes()
                .all(|byte| byte.is_ascii_graphic())
    );
    native.top.set_title("Updated editor".into());
    native.top.set_app_id("org.example.NewEditor".into());
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(metadata(&first).identifier, initial.identifier);
    assert_eq!(metadata(&first).title, "Updated editor");
    assert_eq!(metadata(&first).app_id, "org.example.NewEditor");
    let updates = events(&first).lock().unwrap().events.len();
    native.top.set_title("Updated editor".into());
    native.surface.commit();
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(events(&first).lock().unwrap().events.len(), updates);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(
        events(&first).lock().unwrap().events.last(),
        Some(&Event::Closed)
    );
    native.top.set_title("Remapped".into());
    native.map(&mut app, &mut server, &image);
    watcher.sync(&mut server);
    let second = watcher.handles()[1].clone();
    assert_ne!(metadata(&second).identifier, initial.identifier);
    assert_eq!(metadata(&second).title, "Remapped");
    native.surface.destroy();
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(
        events(&second).lock().unwrap().events.last(),
        Some(&Event::Closed)
    );
    native.top.set_title("Inert role".into());
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 2);
    native.top.destroy();
    native.xdg.destroy();
    app.sync(&mut server);
    let replacement = Native::new(&app);
    replacement.map(&mut app, &mut server, &image);
    watcher.sync(&mut server);
    let third = watcher.handles()[2].clone();
    assert_ne!(metadata(&third).identifier, metadata(&second).identifier);
    assert_ne!(metadata(&third).identifier, initial.identifier);
    app.disconnect(&mut server);
    watcher.sync(&mut server);
    assert_eq!(
        events(&third).lock().unwrap().events.last(),
        Some(&Event::Closed)
    );
}

#[test]
fn subscribers_get_the_current_snapshot_and_independent_stop_destroy_and_reconnect_behavior() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let native = Native::new(&app);
    native.top.set_title("Existing window".into());
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut app, &mut server, &image);
    let mut watcher = Watcher::new(&mut server);
    let first = watcher.handles()[0].clone();
    let other = Watcher::bind(&watcher.client);
    watcher.sync(&mut server);
    watcher.sync(&mut server);
    let second = other.lock().unwrap().handles[0].clone();
    assert_ne!(first.id(), second.id());
    assert_eq!(metadata(&first), metadata(&second));
    watcher
        .log
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap()
        .stop();
    watcher.sync(&mut server);
    assert_eq!(watcher.log.lock().unwrap().finished, 1);
    let added = Native::new(&app);
    added.map(&mut app, &mut server, &image);
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 1);
    assert_eq!(other.lock().unwrap().handles.len(), 2);
    first.destroy();
    watcher
        .log
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap()
        .destroy();
    watcher.sync(&mut server);
    native.top.set_title("Still observed".into());
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(metadata(&second).title, "Still observed");
    let id = metadata(&second).identifier;
    watcher.client.disconnect(&mut server);
    let mut replacement = Watcher::new(&mut server);
    assert_eq!(replacement.handles().len(), 2);
    assert!(
        replacement
            .handles()
            .iter()
            .any(|handle| metadata(handle).identifier == id
                && metadata(handle).title == "Still observed")
    );
    for handle in replacement.handles() {
        handle.destroy();
    }
    replacement
        .log
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap()
        .destroy();
    replacement.sync(&mut server);
    let later = Native::new(&app);
    later.map(&mut app, &mut server, &image);
    replacement.sync(&mut server);
    assert_eq!(replacement.handles().len(), 2);
}

#[test]
fn only_authorized_shell_connections_can_discover_or_bind_the_list() {
    let mut server = server();
    let watcher = Watcher::new(&mut server);
    let name = watcher.log.lock().unwrap().name.unwrap();
    for role in [ClientRole::Application, ClientRole::InputMethod] {
        let mut other = Watcher::with_role(&mut server, role);
        assert!(other.log.lock().unwrap().manager.is_none());
        let registry = other
            .client
            .connection
            .display()
            .get_registry(&other.client.queue.handle(), ());
        let _: ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1 =
            registry.bind(name, 1, &other.client.queue.handle(), other.log.clone());
        other.client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            other
                .client
                .queue
                .roundtrip(&mut other.client.probe)
                .is_err()
        );
    }
}

#[test]
fn output_and_placement_changes_keep_window_identity_and_layer_surfaces_are_not_listed() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
    };
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let native = Native::new(&app);
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut app, &mut server, &image);
    let id = native.id(&server, &app);
    let mut watcher = Watcher::new(&mut server);
    let handle = watcher.handles()[0].clone();
    let initial = metadata(&handle);
    let mut shell = super::layer::Shell::new(&mut server, ClientRole::Shell);
    let panel = shell.layer(
        shell::Layer::Top,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        2,
        layer::KeyboardInteractivity::None,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    server.place_window(&id, (2, 3).into());
    server.set_keyboard_focus(Some(&id));
    server.remove_output();
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 1);
    assert_eq!(metadata(&handle), initial);
    assert_eq!(
        events(&handle).lock().unwrap().events,
        [Event::Identifier, Event::Title, Event::AppId, Event::Done]
    );
    let configuration = OutputConfiguration {
        size: (12, 8).into(),
        scale: 1.,
        refresh_millihertz: 0,
        location: (20, 30).into(),
    };
    server.publish_output(OutputDescription::nested(), configuration);
    watcher.sync(&mut server);
    assert_eq!(metadata(&handle), initial);
}
