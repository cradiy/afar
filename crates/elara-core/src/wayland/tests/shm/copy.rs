use std::os::unix::fs::FileExt;

use smithay::wayland::shm::{BufferAccessError, BufferCopyError, BufferData, copy_buffer_contents};

use super::*;

#[test]
fn image_copy_preserves_pool_neighbors_and_disconnects_only_a_truncating_client() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let (file, pool) = client.pool(96);
    file.write_all_at(&[0x55; 96], 0).unwrap();
    let buffer = pool.create_buffer(
        8,
        4,
        3,
        24,
        wl_shm::Format::Argb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let hold = server.surface_content(&id).unwrap();
    let layout = BufferData {
        offset: 4,
        width: 2,
        height: 2,
        stride: 12,
        format: ServerFormat::Argb8888,
    };
    let image: Vec<_> = (0..24).collect();
    copy_buffer_contents(&hold.buffer, &image, layout).unwrap();
    let mut actual = [0; 96];
    file.read_exact_at(&mut actual, 0).unwrap();
    let mut expected = [0x55; 96];
    expected[8..16].copy_from_slice(&image[4..12]);
    expected[32..40].copy_from_slice(&image[16..24]);
    assert_eq!(actual, expected);
    assert!(matches!(
        copy_buffer_contents(&hold.buffer, &image[..23], layout),
        Err(BufferCopyError::InvalidLayout)
    ));
    file.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(actual, expected);
    client.sync(&mut server);
    assert!(client.data.upgrade().is_some());
    file.set_len(0).unwrap();
    assert!(matches!(
        copy_buffer_contents(&hold.buffer, &image, layout),
        Err(BufferCopyError::Access(BufferAccessError::BadMap))
    ));
    server.dispatch().unwrap();
    assert!(client.data.upgrade().is_none());
    assert!(server.surface(&id).is_none());
    healthy.sync(&mut server);
    drop(hold);
    wait_for_pool_cleanup(&file);
}
