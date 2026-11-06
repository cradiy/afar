use smithay::utils::{Rectangle, Transform};
use wayland_client::protocol::wl_output::Transform as ClientTransform;

use super::*;

#[test]
fn geometry_changes_without_replacing_the_buffer_take_effect_on_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(80, 40, wl_shm::Format::Argb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let previous = server.surface_content(&id).unwrap();

    surface.set_buffer_scale(2);
    surface.set_buffer_transform(ClientTransform::_90);
    client.sync(&mut server);
    let pending = server.surface_content(&id).unwrap();
    assert_eq!(pending.view.dst, (80, 40).into());
    assert_eq!(pending.buffer_scale, 1);
    assert_eq!(pending.buffer_transform, Transform::Normal);

    surface.commit();
    client.sync(&mut server);
    let current = server.surface_content(&id).unwrap();
    assert_eq!(current.buffer.id(), previous.buffer.id());
    assert_eq!(current.view.dst, (20, 40).into());
    assert_eq!(current.buffer_scale, 2);
    assert_eq!(current.buffer_transform, Transform::_90);
    assert_eq!(previous.view.dst, (80, 40).into());
    assert_eq!(previous.buffer_scale, 1);
    assert_eq!(previous.buffer_transform, Transform::Normal);
    assert_eq!(buffer.releases(), 0);
}

#[test]
fn surface_damage_is_scaled_clipped_and_snapshots_keep_their_history() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(80, 40, wl_shm::Format::Argb8888);
    surface.attach(Some(&buffer.proxy), 0, 0);
    surface.set_buffer_scale(2);
    surface.damage(3, 4, 5, 6);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let previous = server.surface_content(&id).unwrap();
    let first_damage: Vec<_> = previous.damage.raw().flatten().copied().collect();
    assert_eq!(
        first_damage,
        vec![Rectangle::new((6, 8).into(), (10, 12).into())]
    );
    let token = previous.damage.current_commit();

    surface.attach(Some(&buffer.proxy), 0, 0);
    surface.damage_buffer(76, 36, 20, 20);
    surface.damage_buffer(100, 100, 10, 10);
    surface.commit();
    client.sync(&mut server);
    let current = server.surface_content(&id).unwrap();
    let changed = current.damage.damage_since(Some(token)).unwrap();
    assert_eq!(&*changed, &[Rectangle::new((76, 36).into(), (4, 4).into())]);
    assert_eq!(
        previous.damage.raw().flatten().copied().collect::<Vec<_>>(),
        first_damage
    );

    surface.set_buffer_transform(ClientTransform::_90);
    surface.attach(Some(&buffer.proxy), 0, 0);
    surface.damage(1, 2, 3, 4);
    surface.commit();
    client.sync(&mut server);
    let rotated = server.surface_content(&id).unwrap();
    let changed = rotated
        .damage
        .damage_since(Some(current.damage.current_commit()))
        .unwrap();
    assert_eq!(&*changed, &[Rectangle::new((68, 2).into(), (8, 6).into())]);
}

#[test]
fn expired_damage_history_requires_full_repaint_instead_of_reporting_no_damage() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(80, 40, wl_shm::Format::Argb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let previous = server.surface_content(&id).unwrap();
    let token = previous.damage.current_commit();
    assert!(
        previous
            .damage
            .damage_since(Some(token))
            .unwrap()
            .is_empty()
    );

    for x in 0..8 {
        surface.attach(Some(&buffer.proxy), 0, 0);
        surface.damage_buffer(x, 0, 1, 1);
        surface.commit();
        client.sync(&mut server);
    }
    let current = server.surface_content(&id).unwrap();
    assert!(current.damage.damage_since(Some(token)).is_none());
    assert_eq!(previous.damage.current_commit(), token);
}

#[test]
fn child_geometry_and_content_wait_for_the_same_parent_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let buffer = client.buffer(80, 40, wl_shm::Format::Argb8888);
    buffer.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &child).id();
    let previous = server.surface_content(&id).unwrap();

    role.set_position(12, -6);
    child.set_buffer_scale(2);
    child.set_buffer_transform(ClientTransform::_90);
    child.commit();
    client.sync(&mut server);
    let cached = server.surface_content(&id).unwrap();
    assert_eq!(cached.view, previous.view);
    assert_eq!(cached.buffer_scale, 1);

    parent.commit();
    client.sync(&mut server);
    let current = server.surface_content(&id).unwrap();
    assert_eq!(current.view.offset, (12, -6).into());
    assert_eq!(current.view.dst, (20, 40).into());
    assert_eq!(current.buffer_scale, 2);
    assert_eq!(current.buffer_transform, Transform::_90);
    assert_eq!(current.buffer.id(), previous.buffer.id());
}
