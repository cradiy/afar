use super::*;

mod outputs;

fn parent(client: &mut Client, server: &mut WaylandServer, child: &Native, parent: &Native) {
    child.top.set_parent(Some(&parent.top));
    client.sync(server);
}

fn position(server: &WaylandServer, window: &Native) -> Point<i32, Logical> {
    server.window(&window.id).unwrap().location().unwrap()
}

#[test]
fn transient_chains_use_placed_parent_geometry_and_remapping_recomputes_initial_position() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1500, 1050), 1.5);
    let mut client = Client::new(&mut server);
    let root = client.window(&mut server, (200, 100));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&root.id, (100, 40).into());
    let child = client.window(&mut server, (80, 40));
    parent(&mut client, &mut server, &child, &root);
    let nested = client.window(&mut server, (40, 20));
    parent(&mut client, &mut server, &nested, &child);
    // Both descendants are mapped before the policy places either one.
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &root), (100, 40).into());
    assert_eq!(position(&server, &child), (160, 70).into());
    assert_eq!(position(&server, &nested), (180, 80).into());
    assert_eq!(
        server.window_under((181., 81.).into()).unwrap().window,
        nested.id
    );
    assert_eq!(server.keyboard_focus(), Some(&nested.id));
    server.place_window(&root.id, (200, 120).into());
    child.surface.attach(None, 0, 0);
    child.surface.commit();
    client.sync(&mut server);
    parent(&mut client, &mut server, &child, &root);
    child.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &child.surface, (80, 40));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &child), (260, 150).into());
    assert_eq!(position(&server, &nested), (180, 80).into());
}

#[test]
fn edge_and_oversized_transients_stay_reachable_in_offset_work_areas() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (800, 600).into(),
            scale: 1.,
            refresh_millihertz: 0,
            location: (-100, 50).into(),
        },
    );
    let mut client = Client::new(&mut server);
    let root = client.window(&mut server, (80, 60));
    policy.reconcile_windows(&mut server, true);
    for (location, size, expected) in [
        ((650, 620), (200, 100), (500, 550)),
        ((-120, 40), (200, 100), (-100, 50)),
        ((650, 620), (900, 700), (-100, 50)),
        ((i32::MAX - 64, i32::MAX - 64), (80, 60), (620, 590)),
    ] {
        server.place_window(&root.id, location.into());
        let child = client.window(&mut server, size);
        parent(&mut client, &mut server, &child, &root);
        policy.reconcile_windows(&mut server, true);
        assert_eq!(position(&server, &child), expected.into());
        assert_eq!(
            server.window(&child.id).unwrap().geometry().unwrap().size,
            size.into()
        );
        assert_eq!(
            server.window(&root.id).unwrap().geometry().unwrap().size,
            (80, 60).into()
        );
    }
}

#[test]
fn transient_placement_uses_committed_window_geometry_instead_of_pending_or_buffer_sizes() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let root = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&root.id, (100, 100).into());
    server.resize_window(&root.id, (400, 200).into());
    client.sync(&mut server);
    let child = client.window(&mut server, (40, 20));
    parent(&mut client, &mut server, &child, &root);
    child._xdg.set_window_geometry(10, 5, 20, 10);
    child.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &child), (140, 135).into());
    let hit = server.window_under((141., 136.).into()).unwrap();
    assert_eq!(hit.window, child.id);
    assert_eq!(hit.position, (11., 6.).into());
    client.commit(&mut server, &root.surface, (500, 280));
    let later = client.window(&mut server, (40, 20));
    parent(&mut client, &mut server, &later, &root);
    later._xdg.set_window_geometry(10, 5, 20, 10);
    later.surface.commit();
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(position(&server, &later), (340, 235).into());
}
