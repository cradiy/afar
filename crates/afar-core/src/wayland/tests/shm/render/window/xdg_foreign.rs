use super::*;
use crate::wayland::tests::toplevel_management::{Watcher, snapshot};
use wayland_protocols::xdg::foreign::zv2::client::{
    zxdg_exported_v2 as exported, zxdg_imported_v2 as imported,
};

type Token = Arc<Mutex<String>>;

delegate_noop!(Probe: zxdg_exporter_v2::ZxdgExporterV2);
delegate_noop!(Probe: zxdg_importer_v2::ZxdgImporterV2);

impl Dispatch<exported::ZxdgExportedV2, Token> for Probe {
    fn event(
        _: &mut Self,
        _: &exported::ZxdgExportedV2,
        event: exported::Event,
        token: &Token,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let exported::Event::Handle { handle } = event {
            *token.lock().unwrap() = handle;
        }
    }
}

impl Dispatch<imported::ZxdgImportedV2, Arc<AtomicUsize>> for Probe {
    fn event(
        _: &mut Self,
        _: &imported::ZxdgImportedV2,
        event: imported::Event,
        destroyed: &Arc<AtomicUsize>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let imported::Event::Destroyed = event {
            destroyed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn export(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (exported::ZxdgExportedV2, String) {
    let token = Token::default();
    let exported = client.probe.xdg_exporter.as_ref().unwrap().export_toplevel(
        &native.surface,
        &client.queue.handle(),
        token.clone(),
    );
    client.sync(server);
    let value = token.lock().unwrap().clone();
    assert!(!value.is_empty());
    (exported, value)
}

fn import(
    token: &str,
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (imported::ZxdgImportedV2, Arc<AtomicUsize>) {
    let destroyed = Arc::new(AtomicUsize::new(0));
    let imported = client.probe.xdg_importer.as_ref().unwrap().import_toplevel(
        token.into(),
        &client.queue.handle(),
        destroyed.clone(),
    );
    client.sync(server);
    (imported, destroyed)
}

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (12, 8).into(),
            scale: 1.,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server
}

#[test]
fn cross_client_dialogs_share_core_stacking_visibility_and_shell_parent_observations() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let mut portal = TestClient::connect(&mut server);
    let parent = Native::new(&app);
    parent.top.set_title("Parent".into());
    let red = scene::solid(&app, (8, 4), 0xffff0000);
    parent.map(&mut app, &mut server, &red);
    let parent_id = parent.id(&server, &app);
    server.place_window(&parent_id, (0, 0).into());
    let (exported, token) = export(&parent, &mut app, &mut server);
    let (imported, destroyed) = import(&token, &mut portal, &mut server);
    let child = Native::new(&portal);
    child.top.set_title("Dialog".into());
    imported.set_parent_of(&child.surface);
    let green = scene::solid(&portal, (4, 2), 0xff00ff00);
    child.map(&mut portal, &mut server, &green);
    let child_id = child.id(&server, &portal);
    server.place_window(&child_id, (2, 1).into());
    let other = Native::new(&app);
    let blue = scene::solid(&app, (8, 4), 0xff0000ff);
    other.map(&mut app, &mut server, &blue);
    let other_id = other.id(&server, &app);
    server.place_window(&other_id, (0, 0).into());
    server.activate_window(&other_id);
    let mut tasks = Watcher::new(&mut server);
    let handles = tasks.handles();
    assert_eq!(handles.len(), 3);
    let parent_handle = handles
        .iter()
        .find(|handle| snapshot(handle).title == "Parent")
        .unwrap();
    let child_handle = handles
        .iter()
        .find(|handle| snapshot(handle).title == "Dialog")
        .unwrap();
    assert_eq!(server.window(&child_id).unwrap().parent(), Some(&parent_id));
    assert_eq!(snapshot(child_handle).parent, Some(parent_handle.id()));
    let mut canvas = scene::Canvas::new((12, 8), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[12 + 2], 0xff0000ff);
    assert!(server.raise_window(&parent_id));
    assert_eq!(server.stacked_windows().next().unwrap().id(), &child_id);
    assert_eq!(
        server.window_under((2.5, 1.5).into()).unwrap().window,
        child_id
    );
    assert_eq!(canvas.draw(&server).0[12 + 2], 0xff00ff00);
    assert_eq!(server.keyboard_focus(), Some(&other_id));
    assert!(server.set_window_minimized(&parent_id, true));
    tasks.sync(&mut server);
    assert!(server.window(&child_id).unwrap().is_minimized());
    assert_eq!(canvas.draw(&server).0[12 + 2], 0xff0000ff);
    exported.destroy();
    app.sync(&mut server);
    portal.sync(&mut server);
    tasks.sync(&mut server);
    assert_eq!(destroyed.load(Ordering::Relaxed), 1);
    assert!(server.window(&child_id).unwrap().parent().is_none());
    assert!(!server.window(&child_id).unwrap().is_minimized());
    assert!(server.window(&parent_id).unwrap().is_minimized());
    assert!(snapshot(child_handle).parent.is_none());
    assert_eq!(server.keyboard_focus(), Some(&other_id));
    assert_eq!(canvas.draw(&server).0[12 + 2], 0xff00ff00);
    assert!(server.activate_window(&child_id));
    assert_eq!(server.keyboard_focus(), Some(&child_id));
    assert!(server.window(&parent_id).unwrap().is_minimized());
}

#[test]
fn foreign_parent_unmapping_and_disconnect_do_not_restore_old_relationships_or_focus() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let mut portal = TestClient::connect(&mut server);
    let parent = Native::new(&app);
    let red = scene::solid(&app, (8, 4), 0xffff0000);
    parent.map(&mut app, &mut server, &red);
    let parent_id = parent.id(&server, &app);
    server.place_window(&parent_id, (0, 0).into());
    let (_exported, token) = export(&parent, &mut app, &mut server);
    let (imported, destroyed) = import(&token, &mut portal, &mut server);
    let child = Native::new(&portal);
    let green = scene::solid(&portal, (4, 2), 0xff00ff00);
    child.map(&mut portal, &mut server, &green);
    let child_id = child.id(&server, &portal);
    server.place_window(&child_id, (2, 1).into());
    imported.set_parent_of(&child.surface);
    portal.sync(&mut server);
    assert!(server.activate_window(&child_id));
    assert!(server.set_window_minimized(&parent_id, true));
    assert!(server.window(&child_id).unwrap().is_minimized());
    assert!(server.keyboard_focus().is_none());
    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    app.sync(&mut server);
    assert!(server.window(&child_id).unwrap().parent().is_none());
    assert!(!server.window(&child_id).unwrap().is_minimized());
    imported.set_parent_of(&child.surface);
    portal.sync(&mut server);
    assert!(server.window(&child_id).unwrap().parent().is_none());
    parent.map(&mut app, &mut server, &red);
    server.place_window(&parent_id, (0, 0).into());
    assert!(server.window(&child_id).unwrap().parent().is_none());
    imported.set_parent_of(&child.surface);
    portal.sync(&mut server);
    assert_eq!(server.window(&child_id).unwrap().parent(), Some(&parent_id));
    server.set_window_minimized(&parent_id, true);
    assert!(server.window(&child_id).unwrap().is_minimized());
    app.socket.shutdown(Shutdown::Both).unwrap();
    portal.sync(&mut server);
    assert!(server.window(&parent_id).is_none());
    assert!(server.window(&child_id).unwrap().parent().is_none());
    assert!(!server.window(&child_id).unwrap().is_minimized());
    assert!(server.keyboard_focus().is_none());
    assert_eq!(destroyed.load(Ordering::Relaxed), 1);
    imported.set_parent_of(&child.surface);
    portal.sync(&mut server);
    assert!(server.window(&child_id).unwrap().parent().is_none());
    let (_invalid, invalid) = import(&token, &mut portal, &mut server);
    assert_eq!(invalid.load(Ordering::Relaxed), 1);
}
