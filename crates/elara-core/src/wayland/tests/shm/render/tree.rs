use smithay::{
    backend::renderer::utils::draw_render_elements,
    utils::Point,
    wayland::compositor::{Barrier, add_blocker},
};

use super::*;

const RED: u32 = 0xffff0000;
const GREEN: u32 = 0xff00ff00;
const BLUE: u32 = 0xff0000ff;
const WHITE: u32 = 0xffffffff;

fn solid(client: &TestClient, width: i32, color: u32) -> TestBuffer {
    let buffer = client.buffer(width, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![color; width as usize]);
    buffer
}

pub(super) fn tree(
    server: &WaylandServer,
    id: &ObjectId,
    renderer: &mut PixmanRenderer,
) -> Vec<ElementSnapshot> {
    server
        .surface_tree_render_elements(id, renderer, (0.0, 0.0).into(), 1.0.into())
        .unwrap()
}

fn pixels(
    renderer: &mut PixmanRenderer,
    elements: &[ElementSnapshot],
    size: (i32, i32),
    scale: f64,
) -> Vec<u32> {
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, size.into())
        .unwrap();
    let mut target = renderer.bind(&mut image).unwrap();
    let mut frame = renderer
        .render(&mut target, size.into(), Transform::Normal)
        .unwrap();
    let damage = [Rectangle::from_size(size.into())];
    frame
        .clear(Color32F::new(1.0, 1.0, 1.0, 1.0), &damage)
        .unwrap();
    draw_render_elements(&mut frame, scale, elements, &damage).unwrap();
    frame.finish().unwrap().wait().unwrap();
    read_pixels(renderer, &mut image)
}

#[test]
fn sibling_and_parent_restacking_wait_for_parent_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let parent = client.create_surface();
    let first = client.create_surface();
    let second = client.create_surface();
    let first_role = client.subsurface(&first, &parent);
    let second_role = client.subsurface(&second, &parent);
    let red = solid(&client, 2, RED);
    let green = solid(&client, 1, GREEN);
    let blue = solid(&client, 1, BLUE);
    red.attach(&parent);
    green.attach(&first);
    blue.attach(&second);
    first.commit();
    second.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let original = tree(&server, &id, &mut renderer);
    assert_eq!(pixels(&mut renderer, &original, (2, 1), 1.0), [BLUE, RED]);

    first_role.place_above(&second);
    first.commit();
    client.sync(&mut server);
    let pending = tree(&server, &id, &mut renderer);
    assert_eq!(pixels(&mut renderer, &pending, (2, 1), 1.0), [BLUE, RED]);
    parent.commit();
    client.sync(&mut server);
    let restacked = tree(&server, &id, &mut renderer);
    assert_eq!(pixels(&mut renderer, &restacked, (2, 1), 1.0), [GREEN, RED]);

    first_role.place_below(&parent);
    parent.commit();
    client.sync(&mut server);
    let below_parent = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &below_parent, (2, 1), 1.0),
        [BLUE, RED]
    );
    second_role.place_below(&first);
    parent.commit();
    client.sync(&mut server);
    let both_below = tree(&server, &id, &mut renderer);
    assert_eq!(pixels(&mut renderer, &both_below, (2, 1), 1.0), [RED, RED]);
    assert_eq!(pixels(&mut renderer, &original, (2, 1), 1.0), [BLUE, RED]);
}

#[test]
fn desynchronized_child_position_belongs_to_parent_and_uses_output_scale() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    role.set_desync();
    let red = solid(&client, 1, RED);
    let green = solid(&client, 1, GREEN);
    red.attach(&parent);
    green.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let origin = Point::from((2.0, 0.0));

    role.set_position(-1, 1);
    child.commit();
    client.sync(&mut server);
    let pending = server
        .surface_tree_render_elements(&id, &mut renderer, origin, 2.0.into())
        .unwrap();
    assert_eq!(
        pixels(&mut renderer, &pending, (4, 4), 2.0),
        [
            WHITE, WHITE, GREEN, GREEN, WHITE, WHITE, GREEN, GREEN, WHITE, WHITE, WHITE, WHITE,
            WHITE, WHITE, WHITE, WHITE,
        ]
    );
    parent.commit();
    client.sync(&mut server);
    let applied = server
        .surface_tree_render_elements(&id, &mut renderer, origin, 2.0.into())
        .unwrap();
    let expected = [
        WHITE, WHITE, RED, RED, WHITE, WHITE, RED, RED, GREEN, GREEN, WHITE, WHITE, GREEN, GREEN,
        WHITE, WHITE,
    ];
    assert_eq!(pixels(&mut renderer, &applied, (4, 4), 2.0), expected);
    child.commit();
    client.sync(&mut server);
    let after_child_commit = server
        .surface_tree_render_elements(&id, &mut renderer, origin, 2.0.into())
        .unwrap();
    assert_eq!(
        pixels(&mut renderer, &after_child_commit, (4, 4), 2.0),
        expected
    );
}

#[test]
fn unmapped_ancestors_hide_descendants_and_remapping_restores_them() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let parent = client.create_surface();
    let child = client.create_surface();
    let grandchild = client.create_surface();
    let child_role = client.subsurface(&child, &parent);
    child_role.set_position(1, 0);
    let grandchild_role = client.subsurface(&grandchild, &child);
    grandchild_role.set_position(1, 0);
    let red = solid(&client, 3, RED);
    let green = solid(&client, 2, GREEN);
    let blue = solid(&client, 1, BLUE);
    green.attach(&child);
    blue.attach(&grandchild);
    grandchild.commit();
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    assert!(tree(&server, &id, &mut renderer).is_empty());

    red.attach(&parent);
    parent.commit();
    client.sync(&mut server);
    let original = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &original, (3, 1), 1.0),
        [RED, GREEN, BLUE]
    );
    child.attach(None, 0, 0);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let hidden_child = tree(&server, &id, &mut renderer);
    assert_eq!(pixels(&mut renderer, &hidden_child, (3, 1), 1.0), [RED; 3]);
    green.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let remapped = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &remapped, (3, 1), 1.0),
        [RED, GREEN, BLUE]
    );

    parent.attach(None, 0, 0);
    parent.commit();
    client.sync(&mut server);
    assert!(tree(&server, &id, &mut renderer).is_empty());
    assert_eq!(
        pixels(&mut renderer, &original, (3, 1), 1.0),
        [RED, GREEN, BLUE]
    );
    red.attach(&parent);
    parent.commit();
    client.sync(&mut server);
    let remapped_root = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &remapped_root, (3, 1), 1.0),
        [RED, GREEN, BLUE]
    );

    client.disconnect(&mut server);
    assert!(tree(&server, &id, &mut renderer).is_empty());
    assert_eq!(
        pixels(&mut renderer, &remapped_root, (3, 1), 1.0),
        [RED, GREEN, BLUE]
    );
    drop((original, hidden_child, remapped, remapped_root));
    for buffer in [&red, &green, &blue] {
        wait_for_pool_cleanup(&buffer.file);
    }
}

#[test]
fn nested_synchronized_content_is_applied_with_the_effective_parent() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let parent = client.create_surface();
    let child = client.create_surface();
    let grandchild = client.create_surface();
    let child_role = client.subsurface(&child, &parent);
    let grandchild_role = client.subsurface(&grandchild, &child);
    grandchild_role.set_position(1, 0);
    let red = solid(&client, 3, RED);
    let green = solid(&client, 2, GREEN);
    let blue = solid(&client, 1, BLUE);
    let yellow = solid(&client, 2, 0xffffff00);
    let magenta = solid(&client, 1, 0xffff00ff);
    red.attach(&parent);
    green.attach(&child);
    blue.attach(&grandchild);
    grandchild.commit();
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();

    yellow.attach(&child);
    magenta.attach(&grandchild);
    parent.commit();
    client.sync(&mut server);
    let uncommitted = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &uncommitted, (3, 1), 1.0),
        [GREEN, BLUE, RED]
    );
    grandchild.commit();
    child.commit();
    client.sync(&mut server);
    let pending = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &pending, (3, 1), 1.0),
        [GREEN, BLUE, RED]
    );
    parent.commit();
    client.sync(&mut server);
    let applied = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &applied, (3, 1), 1.0),
        [0xffffff00, 0xffff00ff, RED]
    );

    child_role.set_desync();
    blue.attach(&grandchild);
    grandchild.commit();
    client.sync(&mut server);
    let child_pending = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &child_pending, (3, 1), 1.0),
        [0xffffff00, 0xffff00ff, RED]
    );
    child.commit();
    client.sync(&mut server);
    let child_applied = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &child_applied, (3, 1), 1.0),
        [0xffffff00, BLUE, RED]
    );
}

#[test]
fn cached_parent_changes_do_not_survive_subsurface_role_recreation() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let red = solid(&client, 3, RED);
    let green = solid(&client, 1, GREEN);
    red.attach(&parent);
    green.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let parent_resource = client.server_surface(&server, &parent);
    let id = parent_resource.id();

    let barrier = Barrier::new(false);
    add_blocker(&parent_resource, barrier.clone());
    role.set_position(2, 0);
    role.place_below(&parent);
    parent.commit();
    client.sync(&mut server);
    let blocked = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &blocked, (3, 1), 1.0),
        [GREEN, RED, RED]
    );

    role.destroy();
    let _new_role = client.subsurface(&child, &parent);
    green.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    barrier.signal();
    let data = client.data.upgrade().unwrap();
    let dh = server.display.handle();
    data.downcast_ref::<ClientState>()
        .unwrap()
        .compositor
        .blocker_cleared(&mut server.state, &dh);
    let recreated = tree(&server, &id, &mut renderer);
    assert_eq!(
        pixels(&mut renderer, &recreated, (3, 1), 1.0),
        [GREEN, RED, RED]
    );
    drop(data);
    client.disconnect(&mut server);
    drop((blocked, recreated, parent_resource));
    wait_for_pool_cleanup(&red.file);
    wait_for_pool_cleanup(&green.file);
}

#[test]
fn self_restacking_disconnects_the_sender_without_panicking() {
    let mut server = WaylandServer::new().unwrap();
    let mut invalid = TestClient::connect(&mut server);
    let mut healthy = TestClient::connect(&mut server);
    let parent = invalid.create_surface();
    let child = invalid.create_surface();
    let role = invalid.subsurface(&child, &parent);
    invalid.sync(&mut server);
    let id = invalid.server_surface(&server, &parent).id();
    role.place_above(&child);
    invalid.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(server.surface(&id).is_none());
    assert!(invalid.data.upgrade().is_none());
    healthy.sync(&mut server);
}
