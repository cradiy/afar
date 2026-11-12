use smithay::backend::renderer::utils::with_renderer_surface_state;

use super::*;

#[test]
fn cache_eviction_preserves_mapped_buffers_and_held_scenes_across_reimport_and_destruction() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let first = client.create_surface();
    let second = client.create_surface();
    let red = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let green = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&red.file, 0, &[0xffff0000; 2]);
    write_pixels(&green.file, 0, &[0xff00ff00; 2]);
    red.attach(&first);
    green.attach(&second);
    first.commit();
    second.commit();
    client.sync(&mut server);
    let first_id = client.server_surface(&server, &first).id();
    let second_id = client.server_surface(&server, &second).id();
    let old_red = import(&server, &first_id, &mut renderer);
    let old_green = import(&server, &second_id, &mut renderer);
    let context = renderer.context_id();
    server.clear_render_cache(&mut renderer).unwrap();
    for id in [&first_id, &second_id] {
        assert!(server.surface_content(id).is_some());
        assert_eq!(
            with_renderer_surface_state(server.surface(id).unwrap(), |state| {
                state.texture(context.clone()).is_none()
            }),
            Some(true)
        );
    }
    assert_eq!(render_pixels(&mut renderer, &old_red), [0xffff0000; 2]);
    assert_eq!(render_pixels(&mut renderer, &old_green), [0xff00ff00; 2]);
    // No new surface commit is needed to reconstruct the evicted imports.
    let fresh = import(&server, &first_id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &fresh), [0xffff0000; 2]);
    drop(fresh);
    first.destroy();
    second.destroy();
    client.sync(&mut server);
    assert_eq!((red.releases(), green.releases()), (0, 0));
    drop(old_red);
    client.sync(&mut server);
    assert_eq!((red.releases(), green.releases()), (1, 0));
    drop(old_green);
    client.sync(&mut server);
    assert_eq!(green.releases(), 1);
    red.proxy.destroy();
    green.proxy.destroy();
    client.sync(&mut server);
    wait_for_pool_cleanup(&red.file);
    wait_for_pool_cleanup(&green.file);
}
