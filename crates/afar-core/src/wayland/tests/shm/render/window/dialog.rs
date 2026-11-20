use super::*;
use smithay::backend::input::KeyState;

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (16, 8).into(),
            refresh_millihertz: 60_000,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}

fn app(client: &mut TestClient, server: &mut WaylandServer) -> (Native, WindowId, TestBuffer) {
    let native = Native::new(client);
    let buffer = scene::solid(client, (4, 2), 0xffff0000);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (0, 0).into());
    (native, id, buffer)
}

fn dialog(client: &TestClient, native: &Native) -> xdg_dialog_v1::XdgDialogV1 {
    client
        .probe
        .dialogs
        .as_ref()
        .unwrap()
        .get_xdg_dialog(&native.top, &client.queue.handle(), ())
}

#[test]
fn modal_chains_redirect_shared_activation_and_restore_focus_after_unmap_and_close() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    let (parent, parent_id, _parent_image) = app(&mut client, &mut server);
    let (_other, other_id, _other_image) = app(&mut client, &mut server);
    server.activate_window(&other_id);
    let (child, child_id, _image) = app(&mut client, &mut server);
    child.top.set_parent(Some(&parent.top));
    let child_dialog = dialog(&client, &child);
    child_dialog.set_modal();
    client.sync(&mut server);
    assert_eq!(
        server.keyboard_focus(),
        Some(&other_id),
        "a hint stole another window's focus"
    );
    server.activate_window(&parent_id);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&child_id));
    assert_eq!(
        server.keyboard_focus_target(&parent_id),
        Some(child_id.clone())
    );
    keyboard::take(&keys);
    keyboard::key(&mut server, 30, KeyState::Pressed, 10);
    keyboard::key(&mut server, 30, KeyState::Released, 11);
    client.sync(&mut server);
    assert_eq!(
        keyboard::take(&keys)
            .iter()
            .filter(|event| matches!(event, keyboard::Event::Key(..)))
            .count(),
        2
    );
    let (nested, nested_id, _nested_image) = app(&mut client, &mut server);
    nested.top.set_parent(Some(&child.top));
    let nested_dialog = dialog(&client, &nested);
    nested_dialog.set_modal();
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&nested_id));
    assert_eq!(
        server.keyboard_focus_target(&parent_id),
        Some(nested_id.clone())
    );
    nested_dialog.destroy();
    nested.surface.attach(None, 0, 0);
    nested.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&child_id));
    child.destroy();
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&parent_id));
}

#[test]
fn modal_hints_are_immediate_reversible_and_independent_of_the_factory() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, parent_id, _a) = app(&mut client, &mut server);
    let (child, child_id, _b) = app(&mut client, &mut server);
    child.top.set_parent(Some(&parent.top));
    let hint = dialog(&client, &child);
    client.sync(&mut server);
    server.activate_window(&parent_id);
    hint.set_modal();
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&child_id));
    hint.unset_modal();
    client.sync(&mut server);
    server.activate_window(&parent_id);
    assert_eq!(server.keyboard_focus(), Some(&parent_id));
    hint.set_modal();
    client.sync(&mut server);
    hint.destroy();
    client.sync(&mut server);
    server.activate_window(&parent_id);
    assert_eq!(server.keyboard_focus(), Some(&parent_id));
    let replacement = dialog(&client, &child);
    replacement.set_modal();
    client.probe.dialogs.take().unwrap().destroy();
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&child_id));
    replacement.unset_modal();
    client.sync(&mut server);
    assert!(!server.window(&child_id).unwrap().is_modal());
}

#[test]
fn reparenting_and_visibility_determine_which_window_a_modal_hint_affects() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (a, aid, _a) = app(&mut client, &mut server);
    let (b, bid, _b) = app(&mut client, &mut server);
    let (child, cid, _c) = app(&mut client, &mut server);
    let hint = dialog(&client, &child);
    hint.set_modal();
    client.sync(&mut server);
    assert!(!server.window(&cid).unwrap().is_modal());
    server.activate_window(&aid);
    child.top.set_parent(Some(&b.top));
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&aid));
    server.activate_window(&bid);
    assert_eq!(server.keyboard_focus(), Some(&cid));
    server.set_window_minimized(&cid, true);
    server.activate_window(&bid);
    assert_eq!(server.keyboard_focus(), Some(&bid));
    server.set_window_minimized(&cid, false);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&cid));
    child.top.set_parent(Some(&a.top));
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus_target(&bid), Some(bid));
    assert_eq!(server.keyboard_focus_target(&aid), Some(cid.clone()));
    child.top.set_parent(None);
    client.sync(&mut server);
    assert!(!server.window(&cid).unwrap().is_modal());
    server.activate_window(&aid);
    assert_eq!(server.keyboard_focus(), Some(&aid));
}

#[test]
fn modal_focus_respects_seat_suspension_and_session_lock() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, pid, _a) = app(&mut client, &mut server);
    let (child, cid, _b) = app(&mut client, &mut server);
    child.top.set_parent(Some(&parent.top));
    let hint = dialog(&client, &child);
    server.activate_window(&pid);
    server.set_input_active(false);
    hint.set_modal();
    client.sync(&mut server);
    assert!(server.keyboard_focus().is_none());
    assert!(!server.activate_window(&pid));
    server.set_input_active(true);
    server.activate_window(&pid);
    assert_eq!(server.keyboard_focus(), Some(&cid));
    server.enable_session_lock();
    let mut locker = session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    hint.unset_modal();
    hint.set_modal();
    client.sync(&mut server);
    assert!(server.keyboard_focus().is_none());
    assert!(!server.activate_window(&pid));
    locker.unlock(&mut server);
    server.activate_window(&pid);
    assert_eq!(server.keyboard_focus(), Some(&cid));
}

#[test]
fn an_inert_dialog_cannot_change_a_recreated_toplevel_on_the_same_surface() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, pid, _a) = app(&mut client, &mut server);
    let (old, _old_id, _b) = app(&mut client, &mut server);
    let old_dialog = dialog(&client, &old);
    old.surface.attach(None, 0, 0);
    old.surface.commit();
    client.sync(&mut server);
    old.top.destroy();
    old.xdg.destroy();
    let new = Native::on_surface(&client, old.surface.clone());
    new.top.set_parent(Some(&parent.top));
    let image = scene::solid(&client, (4, 2), 0xff00ff00);
    new.map(&mut client, &mut server, &image);
    let id = new.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    let new_dialog = dialog(&client, &new);
    client.sync(&mut server);
    server.activate_window(&pid);
    old_dialog.set_modal();
    client.sync(&mut server);
    assert!(
        !server.window(&id).unwrap().is_modal(),
        "an inert object changed the replacement role"
    );
    assert_eq!(server.keyboard_focus(), Some(&pid));
    new_dialog.set_modal();
    client.sync(&mut server);
    assert!(server.window(&id).unwrap().is_modal());
    old_dialog.unset_modal();
    old_dialog.destroy();
    client.sync(&mut server);
    assert!(
        server.window(&id).unwrap().is_modal(),
        "inert destruction cleared the new role's hint"
    );
    assert_eq!(
        smithay::wayland::compositor::with_states(server.surface(&id.surface).unwrap(), |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .dialog_hint
        }),
        smithay::wayland::shell::xdg::dialog::ToplevelDialogHint::Modal
    );
}

#[test]
fn dialog_roles_release_their_surface_state_on_disconnect_and_server_shutdown() {
    struct Lifetime;
    for shutdown in [false, true] {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let (parent, _pid, _a) = app(&mut client, &mut server);
        let (child, _cid, _b) = app(&mut client, &mut server);
        child.top.set_parent(Some(&parent.top));
        let hint = dialog(&client, &child);
        hint.set_modal();
        client.sync(&mut server);
        let marker = Arc::new(Lifetime);
        let weak = Arc::downgrade(&marker);
        smithay::wayland::compositor::with_states(
            &client.server_surface(&server, &child.surface),
            |states| {
                states.data_map.insert_if_missing(|| marker);
            },
        );
        if shutdown {
            server.shutdown().unwrap();
        } else {
            client.disconnect(&mut server);
        }
        assert!(client.data.upgrade().is_none());
        assert!(
            weak.upgrade().is_none(),
            "a dialog retained a destroyed surface's state"
        );
    }
}

#[test]
fn an_authorized_cross_client_dialog_restores_its_parent_when_the_dialog_client_disconnects() {
    let mut server = server();
    let mut owner = TestClient::connect(&mut server);
    let mut peer = TestClient::connect(&mut server);
    let (parent, pid, _a) = app(&mut owner, &mut server);
    let (child, cid, _b) = app(&mut peer, &mut server);
    let token = Arc::new(Mutex::new(String::new()));
    let _export = owner.probe.xdg_exporter.as_ref().unwrap().export_toplevel(
        &parent.surface,
        &owner.queue.handle(),
        token.clone(),
    );
    owner.sync(&mut server);
    let imported = peer.probe.xdg_importer.as_ref().unwrap().import_toplevel(
        token.lock().unwrap().clone(),
        &peer.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    imported.set_parent_of(&child.surface);
    let hint = dialog(&peer, &child);
    hint.set_modal();
    peer.sync(&mut server);
    server.activate_window(&pid);
    assert_eq!(server.keyboard_focus(), Some(&cid));
    peer.disconnect(&mut server);
    owner.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&pid));
    assert!(server.window(&cid).is_none());
}

#[test]
fn a_duplicate_dialog_is_a_protocol_error_without_affecting_another_client() {
    let mut server = server();
    let mut good = TestClient::connect(&mut server);
    let mut bad = TestClient::connect(&mut server);
    let (survivor, sid, _a) = app(&mut good, &mut server);
    let (child, _cid, _b) = app(&mut bad, &mut server);
    let _first = dialog(&bad, &child);
    let _duplicate = dialog(&bad, &child);
    bad.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = bad.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(read.read().is_err());
    let error = bad.connection.protocol_error().unwrap();
    assert_eq!(
        (error.object_interface.as_str(), error.code),
        ("xdg_wm_dialog_v1", 0)
    );
    assert!(bad.data.upgrade().is_none());
    survivor.surface.commit();
    good.sync(&mut server);
    assert!(server.activate_window(&sid));
}
