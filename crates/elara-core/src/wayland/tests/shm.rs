use std::{fs::File, os::unix::fs::MetadataExt};

use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    backend::renderer::buffer_dimensions,
    reexports::wayland_server::protocol::wl_shm::Format as ServerFormat,
    wayland::shm::with_buffer_contents,
};

use super::*;

mod content;
mod copy;
mod render;

struct TestBuffer {
    proxy: wl_buffer::WlBuffer,
    file: File,
    releases: Arc<AtomicUsize>,
}

impl TestClient {
    fn pool(&self, size: i32) -> (File, wl_shm_pool::WlShmPool) {
        let file = File::from(memfd_create(c"elara-shm", MemfdFlags::CLOEXEC).unwrap());
        file.set_len(size as u64).unwrap();
        let pool = self.probe.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            size,
            &self.queue.handle(),
            (),
        );
        (file, pool)
    }

    fn buffer(&self, width: i32, height: i32, format: wl_shm::Format) -> TestBuffer {
        let (file, pool) = self.pool(width * height * 4);
        let releases = Arc::new(AtomicUsize::new(0));
        let proxy = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            format,
            &self.queue.handle(),
            releases.clone(),
        );
        pool.destroy();
        TestBuffer {
            proxy,
            file,
            releases,
        }
    }
}

impl TestBuffer {
    fn releases(&self) -> usize {
        self.releases.load(Ordering::Relaxed)
    }

    fn attach(&self, surface: &wl_surface::WlSurface) {
        surface.attach(Some(&self.proxy), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
    }
}

fn current_buffer_id(server: &WaylandServer, id: &ObjectId) -> Option<ObjectId> {
    server
        .surface_content(id)
        .map(|content| content.buffer)
        .map(|buffer| buffer.id())
}

fn pool_is_mapped(inode: u64) -> bool {
    let inode = inode.to_string();
    fs::read_to_string("/proc/self/maps")
        .unwrap()
        .lines()
        .any(|line| line.split_whitespace().nth(4) == Some(inode.as_str()))
}

fn pool_fd_count(file: &File) -> usize {
    let expected = file.metadata().unwrap();
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter(|entry| match fs::metadata(entry.as_ref().unwrap().path()) {
            Ok(metadata) => metadata.dev() == expected.dev() && metadata.ino() == expected.ino(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => panic!("cannot inspect file descriptor: {error}"),
        })
        .count()
}

fn wait_for_pool_cleanup(file: &File) {
    let inode = file.metadata().unwrap().ino();
    let deadline = Instant::now() + Duration::from_secs(2);
    while pool_is_mapped(inode) || pool_fd_count(file) != 1 {
        assert!(
            Instant::now() < deadline,
            "SHM pool mapping or server fd was retained"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn shm_formats_work_after_pool_and_global_destruction() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let argb = client.buffer(32, 16, wl_shm::Format::Argb8888);
    let xrgb = client.buffer(16, 32, wl_shm::Format::Xrgb8888);
    client.sync(&mut server);
    assert_eq!(client.probe.formats.len(), 2);
    assert!(client.probe.formats.contains(&wl_shm::Format::Argb8888));
    assert!(client.probe.formats.contains(&wl_shm::Format::Xrgb8888));
    client.probe.shm.as_ref().unwrap().release();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();

    for (buffer, expected_format) in [
        (&argb, ServerFormat::Argb8888),
        (&xrgb, ServerFormat::Xrgb8888),
    ] {
        buffer.attach(&surface);
        surface.commit();
        client.sync(&mut server);
        let current = server
            .surface_content(&id)
            .map(|content| content.buffer)
            .unwrap();
        let format = with_buffer_contents(&current, |_, _, data| data.format).unwrap();
        assert_eq!(format, expected_format);
    }
    assert_eq!(argb.releases(), 1);
    assert_eq!(xrgb.releases(), 0);
}

#[test]
fn attachments_take_effect_only_on_commit_and_release_after_last_consumer() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let first = client.buffer(32, 16, wl_shm::Format::Argb8888);
    let second = client.buffer(16, 32, wl_shm::Format::Xrgb8888);
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();

    first.attach(&surface);
    client.sync(&mut server);
    assert!(
        server
            .surface_content(&id)
            .map(|content| content.buffer)
            .is_none()
    );
    surface.commit();
    client.sync(&mut server);
    let hold = server
        .surface_content(&id)
        .map(|content| content.buffer)
        .unwrap();
    let another_hold = hold.clone();
    let first_id = hold.id();
    assert_eq!(buffer_dimensions(&hold), Some((32, 16).into()));
    second.attach(&surface);
    client.sync(&mut server);
    assert_eq!(current_buffer_id(&server, &id), Some(first_id.clone()));

    surface.commit();
    client.sync(&mut server);
    assert_ne!(current_buffer_id(&server, &id), Some(first_id));
    assert_eq!(first.releases(), 0);
    drop(hold);
    client.sync(&mut server);
    assert_eq!(first.releases(), 0);
    drop(another_hold);
    server.flush().unwrap();
    client.sync(&mut server);
    assert_eq!(first.releases(), 1);

    surface.attach(None, 0, 0);
    client.sync(&mut server);
    assert!(
        server
            .surface_content(&id)
            .map(|content| content.buffer)
            .is_some()
    );
    surface.commit();
    client.sync(&mut server);
    assert!(
        server
            .surface_content(&id)
            .map(|content| content.buffer)
            .is_none()
    );
    assert_eq!(second.releases(), 1);
}

#[test]
fn repeated_attachment_of_current_buffer_does_not_release_it_early() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(16, 16, wl_shm::Format::Argb8888);
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();

    for _ in 0..8 {
        buffer.attach(&surface);
        surface.commit();
        client.sync(&mut server);
        assert!(
            server
                .surface_content(&id)
                .map(|content| content.buffer)
                .is_some()
        );
        assert_eq!(buffer.releases(), 0);
    }
    surface.destroy();
    client.sync(&mut server);
    assert_eq!(buffer.releases(), 1);
}

#[test]
fn synchronized_child_content_waits_for_parent_commit() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let _role = client.subsurface(&child, &parent);
    let first = client.buffer(16, 16, wl_shm::Format::Argb8888);
    let second = client.buffer(32, 16, wl_shm::Format::Argb8888);
    client.sync(&mut server);
    let id = client.server_surface(&server, &child).id();

    first.attach(&child);
    child.commit();
    client.sync(&mut server);
    assert!(
        server
            .surface_content(&id)
            .map(|content| content.buffer)
            .is_none()
    );
    parent.commit();
    client.sync(&mut server);
    let first_id = current_buffer_id(&server, &id).unwrap();

    second.attach(&child);
    child.commit();
    client.sync(&mut server);
    assert_eq!(current_buffer_id(&server, &id), Some(first_id.clone()));
    assert_eq!(first.releases(), 0);
    parent.commit();
    client.sync(&mut server);
    assert_ne!(current_buffer_id(&server, &id), Some(first_id));
    assert_eq!(first.releases(), 1);
}

#[test]
fn buffer_and_surface_destruction_do_not_invalidate_an_existing_hold() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let buffer = client.buffer(32, 16, wl_shm::Format::Argb8888);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let hold = server
        .surface_content(&id)
        .map(|content| content.buffer)
        .unwrap();
    let inode = buffer.file.metadata().unwrap().ino();

    buffer.proxy.destroy();
    surface.destroy();
    client.sync(&mut server);
    assert!(
        server
            .surface_content(&id)
            .map(|content| content.buffer)
            .is_none()
    );
    assert_eq!(buffer_dimensions(&hold), Some((32, 16).into()));
    assert!(pool_is_mapped(inode));
    drop(hold);
    wait_for_pool_cleanup(&buffer.file);
}

#[test]
fn nonpositive_and_shrinking_pool_resizes_are_client_errors() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    for size in [0, -1, 2048] {
        let mut invalid = TestClient::connect(&mut server);
        let (file, pool) = invalid.pool(4096);
        invalid.sync(&mut server);
        pool.resize(size);
        invalid.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(invalid.data.upgrade().is_none());
        healthy.sync(&mut server);
        wait_for_pool_cleanup(&file);
    }
}

#[test]
fn invalid_buffer_parameters_disconnect_only_the_sender_and_release_its_pool() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let cases = [
        (-1, 16, 16, 64, wl_shm::Format::Argb8888),
        (0, 0, 16, 64, wl_shm::Format::Argb8888),
        (0, 16, -1, 64, wl_shm::Format::Argb8888),
        (0, 16, 16, 0, wl_shm::Format::Argb8888),
        (0, 16, 16, 63, wl_shm::Format::Argb8888),
        (4096, 16, 16, 64, wl_shm::Format::Argb8888),
        (0, 1, i32::MAX, 4, wl_shm::Format::Argb8888),
        (0, 16, 16, 64, wl_shm::Format::Rgb565),
    ];
    for (offset, width, height, stride, format) in cases {
        let invalid = TestClient::connect(&mut server);
        let (file, pool) = invalid.pool(4096);
        let _buffer = pool.create_buffer(
            offset,
            width,
            height,
            stride,
            format,
            &invalid.queue.handle(),
            Arc::new(AtomicUsize::new(0)),
        );
        invalid.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            invalid.data.upgrade().is_none(),
            "accepted invalid buffer {offset}/{width}/{height}/{stride}/{format:?}"
        );
        healthy.sync(&mut server);
        wait_for_pool_cleanup(&file);
    }
}

#[test]
fn growing_pool_preserves_live_buffers_and_allows_buffers_in_the_new_extent() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let (file, pool) = client.pool(4096);
    let first_releases = Arc::new(AtomicUsize::new(0));
    let first = pool.create_buffer(
        0,
        16,
        16,
        64,
        wl_shm::Format::Argb8888,
        &client.queue.handle(),
        first_releases.clone(),
    );
    surface.attach(Some(&first), 0, 0);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let hold = server
        .surface_content(&id)
        .map(|content| content.buffer)
        .unwrap();

    file.set_len(8192).unwrap();
    pool.resize(8192);
    let second_releases = Arc::new(AtomicUsize::new(0));
    let second = pool.create_buffer(
        4096,
        16,
        16,
        64,
        wl_shm::Format::Xrgb8888,
        &client.queue.handle(),
        second_releases.clone(),
    );
    pool.destroy();
    surface.attach(Some(&second), 0, 0);
    surface.commit();
    client.sync(&mut server);
    assert_eq!(buffer_dimensions(&hold), Some((16, 16).into()));
    let offset = with_buffer_contents(
        &server
            .surface_content(&id)
            .map(|content| content.buffer)
            .unwrap(),
        |_, _, data| data.offset,
    )
    .unwrap();
    assert_eq!(offset, 4096);
    assert_eq!(first_releases.load(Ordering::Relaxed), 0);
    drop(hold);
    client.sync(&mut server);
    assert_eq!(first_releases.load(Ordering::Relaxed), 1);
    surface.destroy();
    first.destroy();
    second.destroy();
    client.sync(&mut server);
    wait_for_pool_cleanup(&file);
}

#[test]
fn disconnect_with_current_and_pending_buffers_preserves_only_an_active_hold() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let current = client.buffer(16, 16, wl_shm::Format::Argb8888);
    let pending = client.buffer(16, 16, wl_shm::Format::Argb8888);
    current.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let hold = server
        .surface_content(&id)
        .map(|content| content.buffer)
        .unwrap();
    pending.attach(&surface);
    client.sync(&mut server);

    client.disconnect(&mut server);
    assert!(
        server
            .surface_content(&id)
            .map(|content| content.buffer)
            .is_none()
    );
    assert_eq!(buffer_dimensions(&hold), Some((16, 16).into()));
    wait_for_pool_cleanup(&pending.file);
    assert!(pool_is_mapped(current.file.metadata().unwrap().ino()));
    drop(hold);
    wait_for_pool_cleanup(&current.file);
}

#[test]
fn destroying_a_synchronized_child_releases_its_cached_buffer() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let buffer = client.buffer(16, 16, wl_shm::Format::Argb8888);
    let replacement = client.buffer(16, 16, wl_shm::Format::Xrgb8888);
    buffer.attach(&child);
    child.commit();
    replacement.attach(&child);
    child.commit();
    client.sync(&mut server);
    role.destroy();
    child.destroy();
    client.sync(&mut server);
    assert_eq!(buffer.releases(), 1);
    assert_eq!(replacement.releases(), 1);
    buffer.proxy.destroy();
    replacement.proxy.destroy();
    client.sync(&mut server);
    wait_for_pool_cleanup(&buffer.file);
    wait_for_pool_cleanup(&replacement.file);
}

#[test]
fn repeated_content_cycles_release_buffers_mappings_and_pool_fds() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    for _ in 0..64 {
        let buffer = client.buffer(32, 16, wl_shm::Format::Argb8888);
        buffer.attach(&surface);
        surface.commit();
        client.sync(&mut server);
        assert_eq!(buffer.releases(), 0);
        surface.attach(None, 0, 0);
        surface.commit();
        client.sync(&mut server);
        assert_eq!(buffer.releases(), 1);
        buffer.proxy.destroy();
        client.sync(&mut server);
        wait_for_pool_cleanup(&buffer.file);
    }
}
