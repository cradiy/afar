use super::*;

fn slot(server: &WaylandServer, window: &Native) -> Rectangle<i32, Logical> {
    server.window(&window.id).unwrap().tiled_geometry().unwrap()
}

fn commit_slot(client: &mut Client, server: &mut WaylandServer, window: &Native) {
    let size = slot(server, window).size;
    client.commit(server, &window.surface, (size.w, size.h));
}

#[test]
fn a_stalled_mode_commit_does_not_block_other_clients_layout_or_initial_focus() {
    for layout in ["scrolling", "master-stack"] {
        let settings = Settings::parse(
            std::path::Path::new("isolation.kdl"),
            &format!("layout {{ default \"{layout}\"; }}"),
        )
        .unwrap();
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        output(&mut server, (1000, 600), 1.);
        let mut stalled = Client::new(&mut server);
        let a = stalled.window(&mut server, (100, 80));
        let mut healthy = Client::new(&mut server);
        let b = healthy.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        commit_slot(&mut stalled, &mut server, &a);
        commit_slot(&mut healthy, &mut server, &b);
        let original = slot(&server, &a);
        a.top.set_fullscreen(None);
        stalled.connection.flush().unwrap();
        server.dispatch().unwrap();
        let pending = server.window_pending(&a.id).unwrap();
        assert_eq!(pending.mode, WindowMode::Fullscreen);

        // Do not read or acknowledge any more events on the stalled connection.
        output(&mut server, (1200, 800), 1.);
        let c = healthy.window(&mut server, (100, 80));
        policy.reconcile_windows(&mut server, true);
        assert_eq!(server.keyboard_focus(), Some(&c.id), "{layout}");
        assert_eq!(
            slot(&server, &b).size.h,
            if layout == "scrolling" { 784 } else { 388 }
        );
        assert_eq!(slot(&server, &a), original);
        assert_eq!(server.window_pending(&a.id).unwrap().mode, pending.mode);
        assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Normal);
        commit_slot(&mut healthy, &mut server, &b);
        commit_slot(&mut healthy, &mut server, &c);
        chord(
            &mut server,
            &mut policy,
            &[125, if layout == "scrolling" { 35 } else { 37 }],
        );
        assert_eq!(server.keyboard_focus(), Some(&b.id), "{layout}");
        assert_eq!(slot(&server, &a), original);

        // Resume the original configure, followed by the output-size configure.
        stalled.sync(&mut server);
        stalled.commit(&mut server, &a.surface, (1000, 600));
        stalled.commit(&mut server, &a.surface, (1200, 800));
        policy.reconcile_windows(&mut server, true);
        assert!(!server.window(&a.id).unwrap().is_changing_mode());
        assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Fullscreen);
        assert_eq!(server.keyboard_focus(), Some(&b.id));
        assert_ne!(slot(&server, &a), original);
        a.top.unset_fullscreen();
        stalled.sync(&mut server);
        commit_slot(&mut stalled, &mut server, &a);
        policy.reconcile_windows(&mut server, true);
        assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Normal);
        assert_eq!(
            server.window(&a.id).unwrap().geometry().unwrap().size,
            slot(&server, &a).size
        );
    }
}

#[test]
fn a_pending_mode_keeps_configuration_changes_atomic_and_disconnect_releases_them() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, Settings::defaults()).unwrap();
    output(&mut server, (1000, 600), 1.);
    let mut stalled = Client::new(&mut server);
    let a = stalled.window(&mut server, (100, 80));
    let mut healthy = Client::new(&mut server);
    let b = healthy.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    commit_slot(&mut stalled, &mut server, &a);
    commit_slot(&mut healthy, &mut server, &b);
    a.top.set_fullscreen(None);
    stalled.connection.flush().unwrap();
    server.dispatch().unwrap();
    let original = slot(&server, &b);
    assert!(
        !policy
            .offer_configuration(&mut server, floating_settings())
            .unwrap()
    );
    assert_eq!(slot(&server, &b), original);
    assert!(policy.configuration_deferred());
    drop(stalled);
    server.dispatch().unwrap();
    policy.dispatch_shortcuts(&mut server).unwrap();
    policy.reconcile_windows(&mut server, true);
    assert!(!policy.configuration_deferred());
    assert!(server.window(&a.id).is_none());
    assert!(server.window(&b.id).unwrap().tiled_geometry().is_none());
    assert_eq!(server.keyboard_focus(), Some(&b.id));
}
