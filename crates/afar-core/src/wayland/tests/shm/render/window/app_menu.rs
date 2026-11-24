use super::*;
use afar_protocols::afar_appmenu::client::{
    afar_appmenu_manager_v1::AfarAppmenuManagerV1,
    afar_appmenu_v1::{self, AfarAppmenuV1, Mode},
};
use afar_protocols::appmenu::client::{
    org_kde_kwin_appmenu::OrgKdeKwinAppmenu, org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager,
};

type Global = Arc<Mutex<Option<(u32, u32)>>>;
impl Dispatch<wl_registry::WlRegistry, Global> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &Global,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "org_kde_kwin_appmenu_manager"
        {
            *global.lock().unwrap() = Some((name, version));
        }
    }
}
delegate_noop!(Probe: OrgKdeKwinAppmenuManager);
delegate_noop!(Probe: OrgKdeKwinAppmenu);

fn manager(
    client: &mut TestClient,
    server: &mut WaylandServer,
    version: u32,
) -> OrgKdeKwinAppmenuManager {
    let global = Global::default();
    let registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    let (name, advertised) = global.lock().unwrap().unwrap();
    assert_eq!(advertised, 2);
    registry.bind(name, version, &client.queue.handle(), ())
}

fn address(service: &str, path: &str) -> AppMenuAddress {
    AppMenuAddress {
        service_name: service.into(),
        object_path: path.into(),
    }
}

type NativeGlobal = Arc<Mutex<Option<AfarAppmenuManagerV1>>>;
type Presentation = Arc<Mutex<Vec<(u32, Mode)>>>;

delegate_noop!(Probe: AfarAppmenuManagerV1);

impl Dispatch<wl_registry::WlRegistry, NativeGlobal> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        manager: &NativeGlobal,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "afar_appmenu_manager_v1"
        {
            assert_eq!(version, 1);
            *manager.lock().unwrap() = Some(registry.bind(name, 1, queue, ()));
        }
    }
}

impl Dispatch<AfarAppmenuV1, Presentation> for Probe {
    fn event(
        _: &mut Self,
        _: &AfarAppmenuV1,
        event: afar_appmenu_v1::Event,
        presentation: &Presentation,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let afar_appmenu_v1::Event::Presentation { serial, mode } = event {
            presentation
                .lock()
                .unwrap()
                .push((serial, mode.into_result().unwrap()));
        }
    }
}

#[test]
fn native_app_menu_keeps_local_fallback_across_replacement_and_remapping() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_native_app_menu();
    let mut client = TestClient::connect(&mut server);
    let manager = NativeGlobal::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), manager.clone());
    client.sync(&mut server);
    let manager = manager.lock().unwrap().take().unwrap();
    let native = Native::new(&client);
    let updates = Presentation::default();
    let menu = manager.get_menu(&native.top, &client.queue.handle(), updates.clone());
    manager.destroy();
    menu.set_address(1, ":1.42".into(), "/First".into());
    client.sync(&mut server);
    let buffer = client.buffer(8, 6, wl_shm::Format::Xrgb8888);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    let window = server.window(&id).unwrap();
    let mapping = window.mapping().unwrap();
    let (first, generation) = window.native_app_menu().unwrap();
    assert_eq!(first, &address(":1.42", "/First"));
    assert!(server.set_app_menu_presented(&mapping, generation, true));
    client.sync(&mut server);
    assert_eq!(
        *updates.lock().unwrap(),
        [(1, Mode::Local), (1, Mode::Global)]
    );

    menu.set_address(2, ":1.42".into(), "/Second".into());
    client.sync(&mut server);
    let (second, current) = server.window(&id).unwrap().native_app_menu().unwrap();
    assert_eq!(second, &address(":1.42", "/Second"));
    assert!(!server.set_app_menu_presented(&mapping, generation, true));
    assert!(server.set_app_menu_presented(&mapping, current, true));
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    native.map(&mut client, &mut server, &buffer);
    let remapped = server.window(&id).unwrap().mapping().unwrap();
    assert!(!server.set_app_menu_presented(&mapping, current, true));
    assert!(server.set_app_menu_presented(&remapped, current, true));
    server.revoke_app_menu_presentations();
    menu.clear(3);
    client.sync(&mut server);
    assert_eq!(
        *updates.lock().unwrap(),
        [
            (1, Mode::Local),
            (1, Mode::Global),
            (2, Mode::Local),
            (2, Mode::Global),
            (2, Mode::Local),
            (2, Mode::Global),
            (2, Mode::Local),
            (3, Mode::Local)
        ]
    );
    assert!(server.window(&id).unwrap().native_app_menu().is_none());
    menu.set_address(4, ":1.42".into(), "/Third".into());
    menu.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).unwrap().native_app_menu().is_none());
}

#[test]
fn app_menu_tracks_the_last_setter_across_object_release_unmap_and_surface_destruction() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_desktop_observations();
    let mut client = TestClient::connect(&mut server);
    let manager = manager(&mut client, &mut server, 2);
    let surface = client.create_surface();
    let first = manager.create(&surface, &client.queue.handle(), ());
    first.set_address("org.example.First".into(), "/MenuBar".into());
    client.sync(&mut server);
    let native = Native::on_surface(&client, surface);
    let image = client.buffer(8, 6, wl_shm::Format::Xrgb8888);
    native.map(&mut client, &mut server, &image);
    let id = native.id(&server, &client);
    assert_eq!(
        server.window(&id).unwrap().app_menu(),
        Some(address("org.example.First", "/MenuBar"))
    );
    server.observe_desktop(|_, _| ());
    let next = manager.create(&native.surface, &client.queue.handle(), ());
    next.set_address("org.example.First".into(), "/MenuBar".into());
    first.release();
    manager.release();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().app_menu(),
        Some(address("org.example.First", "/MenuBar"))
    );
    server.observe_desktop(|_, changes| {
        assert!(
            changes.windows.is_empty(),
            "same-address replacement emitted a change"
        )
    });

    next.set_address(":1.42".into(), "/Menus/Current".into());
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().app_menu(),
        Some(address(":1.42", "/Menus/Current"))
    );
    server.observe_desktop(|_, changes| {
        assert!(matches!(changes.windows.get(&id), Some(WindowChange::Full)))
    });
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    native.map(&mut client, &mut server, &image);
    let remapped = native.id(&server, &client);
    assert_eq!(
        server.window(&remapped).unwrap().app_menu(),
        Some(address(":1.42", "/Menus/Current"))
    );
    next.release();
    client.sync(&mut server);
    assert!(server.window(&remapped).unwrap().app_menu().is_none());

    let manager = self::manager(&mut client, &mut server, 2);
    let survivor = manager.create(&native.surface, &client.queue.handle(), ());
    survivor.set_address("org.example.Survivor".into(), "/".into());
    native.top.destroy();
    native.xdg.destroy();
    native.surface.destroy();
    client.sync(&mut server);
    survivor.set_address("org.example.Stale".into(), "/Stale".into());
    let replacement = Native::new(&client);
    replacement.map(&mut client, &mut server, &image);
    assert!(
        server
            .window(&replacement.id(&server, &client))
            .unwrap()
            .app_menu()
            .is_none()
    );
    survivor.release();
    client.sync(&mut server);
}

#[test]
fn invalid_menu_addresses_clear_only_the_advertising_window_and_disconnect_retires_it() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let first = Native::new(&a);
    let second = Native::new(&b);
    let image_a = a.buffer(8, 6, wl_shm::Format::Xrgb8888);
    let image_b = b.buffer(8, 6, wl_shm::Format::Xrgb8888);
    first.map(&mut a, &mut server, &image_a);
    second.map(&mut b, &mut server, &image_b);
    let aid = first.id(&server, &a);
    let bid = second.id(&server, &b);
    let ma = manager(&mut a, &mut server, 1).create(&first.surface, &a.queue.handle(), ());
    let mb = manager(&mut b, &mut server, 2).create(&second.surface, &b.queue.handle(), ());
    mb.set_address("org.example.Other".into(), "/".into());
    b.sync(&mut server);
    let overlong_service = format!("org.{}", "a".repeat(252));
    for (service, path) in [
        ("", "/MenuBar"),
        ("single", "/MenuBar"),
        ("1.invalid", "/MenuBar"),
        ("org..invalid", "/MenuBar"),
        (overlong_service.as_str(), "/MenuBar"),
        ("org.example.App", "MenuBar"),
        ("org.example.App", "/bad-path"),
        ("org.example.App", "/trailing/"),
        ("org.example.App", "/double//slash"),
    ] {
        ma.set_address("org.example.Valid".into(), "/MenuBar".into());
        a.sync(&mut server);
        ma.set_address(service.into(), path.into());
        a.sync(&mut server);
        assert!(
            server.window(&aid).unwrap().app_menu().is_none(),
            "{service:?} {path:?}"
        );
        assert_eq!(
            server.window(&bid).unwrap().app_menu(),
            Some(address("org.example.Other", "/"))
        );
    }
    ma.set_address("org.example.Valid".into(), "/MenuBar".into());
    a.sync(&mut server);
    a.socket.shutdown(std::net::Shutdown::Both).unwrap();
    b.sync(&mut server);
    assert!(server.window(&aid).is_none());
    assert_eq!(
        server.window(&bid).unwrap().app_menu(),
        Some(address("org.example.Other", "/"))
    );
}
