use super::*;
use wayland_protocols::xdg::toplevel_icon::v1::client::{
    xdg_toplevel_icon_manager_v1 as manager, xdg_toplevel_icon_v1 as icon,
};

#[derive(Default)]
struct Global {
    name: Option<u32>,
    sizes: Vec<i32>,
    done: usize,
}
type Shared = Arc<Mutex<Global>>;
impl Dispatch<wl_registry::WlRegistry, Shared> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &Shared,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "xdg_toplevel_icon_manager_v1"
        {
            assert_eq!(version, 1);
            global.lock().unwrap().name = Some(name);
        }
    }
}
impl Dispatch<manager::XdgToplevelIconManagerV1, Shared> for Probe {
    fn event(
        _: &mut Self,
        _: &manager::XdgToplevelIconManagerV1,
        event: manager::Event,
        data: &Shared,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut data = data.lock().unwrap();
        match event {
            manager::Event::IconSize { size } => data.sizes.push(size),
            manager::Event::Done => data.done += 1,
            _ => unreachable!(),
        }
    }
}
delegate_noop!(Probe: icon::XdgToplevelIconV1);
fn manager(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> manager::XdgToplevelIconManagerV1 {
    let global = Shared::default();
    let registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    let name = global.lock().unwrap().name.unwrap();
    let manager = registry.bind(name, 1, &client.queue.handle(), global.clone());
    client.sync(server);
    let data = global.lock().unwrap();
    assert_eq!(data.done, 1);
    assert!(data.sizes.is_empty());
    manager
}

#[test]
fn toplevel_icon_copies_pixels_before_commit_and_releases_destroyed_client_storage() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_desktop_observations();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let native = Native::new(&client);
    client.sync(&mut server);
    let id = native.id(&server, &client);
    let icon = manager.create_icon(&client.queue.handle(), ());
    let (file, pool) = client.pool(40);
    let proxy = pool.create_buffer(
        8,
        2,
        2,
        12,
        wl_shm::Format::Argb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    write_pixels(&file, 8, &[0xffff0000, 0xff00ff00]);
    write_pixels(&file, 20, &[0xff0000ff, 0x80800000]);
    icon.set_name("org.example.Editor".into());
    icon.add_buffer(&proxy, 2);
    manager.set_icon(&native.top, Some(&icon));
    client.sync(&mut server);
    assert!(
        server.window(&id).unwrap().icon().is_none(),
        "icon state must await the root surface commit"
    );
    icon.destroy();
    manager.destroy();
    proxy.destroy();
    client.sync(&mut server);
    wait_for_pool_cleanup(&file);
    write_pixels(&file, 8, &[0, 0, 0, 0, 0]);
    native.surface.commit();
    client.sync(&mut server);
    let stored = server.window(&id).unwrap().icon().unwrap().clone();
    assert_eq!(stored.name(), Some("org.example.Editor"));
    assert_eq!(stored.images().len(), 1);
    assert_eq!(
        (stored.images()[0].size(), stored.images()[0].scale()),
        (2, 2)
    );
    assert_eq!(
        stored.images()[0].pixels(),
        [0xffff0000, 0xff00ff00, 0xff0000ff, 0x80800000]
    );
    server.observe_desktop(|_, changes| {
        assert!(matches!(changes.windows.get(&id), Some(WindowChange::Full)))
    });
    native.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).is_none());
    assert_eq!(
        stored.images()[0].pixels()[0],
        0xffff0000,
        "an owner-held snapshot survives window destruction"
    );
}

#[test]
fn toplevel_icon_replaces_variants_shares_immutable_data_and_double_buffers_resets() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_desktop_observations();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server);
    let first = Native::new(&client);
    let second = Native::new(&client);
    let window_image = client.buffer(8, 6, wl_shm::Format::Xrgb8888);
    first.map(&mut client, &mut server, &window_image);
    second.map(&mut client, &mut server, &window_image);
    let aid = first.id(&server, &client);
    let bid = second.id(&server, &client);
    let icon = manager.create_icon(&client.queue.handle(), ());
    let old = client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    let replacement = client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&replacement.file, 0, &[0x00123456; 4]);
    icon.add_buffer(&old.proxy, 1);
    icon.add_buffer(&replacement.proxy, 1);
    old.proxy.destroy();
    icon.add_buffer(&replacement.proxy, 2);
    manager.set_icon(&first.top, Some(&icon));
    manager.set_icon(&second.top, Some(&icon));
    first.surface.commit();
    client.sync(&mut server);
    let stored = server.window(&aid).unwrap().icon().unwrap().clone();
    assert!(server.window(&bid).unwrap().icon().is_none());
    assert_eq!(
        stored
            .images()
            .iter()
            .map(|image| (image.size(), image.scale()))
            .collect::<Vec<_>>(),
        [(2, 1), (2, 2)]
    );
    assert_eq!(
        stored.images()[0].pixels(),
        [0xff123456; 4],
        "XRGB input becomes opaque ARGB"
    );
    assert_eq!(
        replacement.releases(),
        0,
        "icons do not use wl_buffer.release"
    );
    second.surface.commit();
    client.sync(&mut server);
    assert!(Arc::ptr_eq(
        &stored,
        server.window(&bid).unwrap().icon().unwrap()
    ));
    server.observe_desktop(|_, _| ());
    manager.set_icon(&first.top, Some(&icon));
    first.surface.commit();
    client.sync(&mut server);
    server.observe_desktop(|_, changes| {
        assert!(!matches!(
            changes.windows.get(&aid),
            Some(WindowChange::Full)
        ))
    });
    first.surface.attach(None, 0, 0);
    first.surface.commit();
    client.sync(&mut server);
    first.map(&mut client, &mut server, &window_image);
    assert!(Arc::ptr_eq(
        &stored,
        server.window(&aid).unwrap().icon().unwrap()
    ));
    manager.set_icon(&first.top, None);
    client.sync(&mut server);
    assert!(server.window(&aid).unwrap().icon().is_some());
    first.surface.commit();
    client.sync(&mut server);
    assert!(server.window(&aid).unwrap().icon().is_none());
    assert!(server.window(&bid).unwrap().icon().is_some());
    let empty = manager.create_icon(&client.queue.handle(), ());
    manager.set_icon(&second.top, Some(&empty));
    second.surface.commit();
    client.sync(&mut server);
    assert!(server.window(&bid).unwrap().icon().is_none());
    empty.destroy();
    icon.destroy();
    replacement.proxy.destroy();
    client.sync(&mut server);
}

#[test]
fn toplevel_icon_errors_disconnect_only_the_sender_and_never_panic_on_immutable_requests() {
    for case in 0..7 {
        let mut server = WaylandServer::new().unwrap();
        let mut healthy = TestClient::connect(&mut server);
        let mut client = TestClient::connect(&mut server);
        let manager = manager(&mut client, &mut server);
        let native = Native::new(&client);
        let icon = manager.create_icon(&client.queue.handle(), ());
        let buffer = client.buffer(
            if case == 2 {
                3
            } else if case == 6 {
                1025
            } else {
                2
            },
            if case == 6 { 1025 } else { 2 },
            wl_shm::Format::Argb8888,
        );
        match case {
            0 => {
                manager.set_icon(&native.top, Some(&icon));
                icon.set_name("after-freeze".into());
            }
            1 => {
                manager.set_icon(&native.top, Some(&icon));
                icon.add_buffer(&buffer.proxy, 1);
            }
            2 => icon.add_buffer(&buffer.proxy, 1),
            3 => icon.add_buffer(&buffer.proxy, 0),
            4 => {
                let single = client
                    .probe
                    .single_pixel
                    .as_ref()
                    .unwrap()
                    .create_u32_rgba_buffer(
                        u32::MAX,
                        0,
                        0,
                        0,
                        &client.queue.handle(),
                        Arc::new(AtomicUsize::new(0)),
                    );
                icon.add_buffer(&single, 1);
            }
            5 => {
                icon.add_buffer(&buffer.proxy, 1);
                manager.set_icon(&native.top, Some(&icon));
                buffer.proxy.destroy();
            }
            6 => {
                icon.add_buffer(&buffer.proxy, 1);
                manager.set_icon(&native.top, Some(&icon));
            }
            _ => unreachable!(),
        }
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        let dispatch = client
            .queue
            .blocking_dispatch(&mut client.probe)
            .unwrap_err();
        if case == 6 {
            assert!(
                matches!(dispatch, wayland_client::DispatchError::Backend(wayland_client::backend::WaylandError::Io(error)) if error.raw_os_error() == Some(12))
            );
        } else {
            let error = client.connection.protocol_error().unwrap();
            let code = match case {
                0 | 1 => icon::Error::Immutable,
                5 => icon::Error::NoBuffer,
                _ => icon::Error::InvalidBuffer,
            } as u32;
            assert_eq!(
                (error.object_interface.as_str(), error.code),
                ("xdg_toplevel_icon_v1", code),
                "case {case}"
            );
        }
        let survivor = healthy.create_surface();
        survivor.commit();
        healthy.sync(&mut server);
        assert!(healthy.server_surface(&server, &survivor).is_alive());
    }
}
