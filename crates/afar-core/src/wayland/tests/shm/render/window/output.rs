use std::time::Instant;

use super::*;
use smithay::backend::{input::InputTime, winit::WinitEvent};
use wayland_client::protocol::wl_output;
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

pub(super) fn additional(
    server: &mut WaylandServer,
    name: &str,
    configuration: OutputConfiguration,
) -> smithay::output::WeakOutput {
    assert!(server.publish_output(
        OutputDescription {
            name: name.into(),
            ..OutputDescription::nested()
        },
        configuration
    ));
    server
        .outputs()
        .find(|(output, _)| output.name() == name)
        .unwrap()
        .0
        .downgrade()
}

#[derive(Debug, PartialEq)]
enum Event {
    Global(u32, String, u32),
    Removed(u32),
    Geometry(
        u32,
        i32,
        i32,
        i32,
        i32,
        wl_output::Subpixel,
        String,
        String,
        wl_output::Transform,
    ),
    Mode(u32, wl_output::Mode, i32, i32, i32),
    Scale(u32, i32),
    Done(u32),
    Name(u32, String),
    Description(u32, String),
    Position(u32, i32, i32),
    Size(u32, i32, i32),
    Enter(u32, u32),
    Leave(u32, u32),
}
type Log = Arc<Mutex<Vec<Event>>>;
impl Dispatch<wl_registry::WlRegistry, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => Event::Global(name, interface, version),
            wl_registry::Event::GlobalRemove { name } => Event::Removed(name),
            _ => panic!("unexpected registry event"),
        });
    }
}
impl Dispatch<wl_output::WlOutput, Log> for Probe {
    fn event(
        _: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = output.id().protocol_id();
        log.lock().unwrap().push(match event {
            wl_output::Event::Geometry {
                x,
                y,
                physical_width,
                physical_height,
                subpixel,
                make,
                model,
                transform,
            } => Event::Geometry(
                id,
                x,
                y,
                physical_width,
                physical_height,
                subpixel.into_result().unwrap(),
                make,
                model,
                transform.into_result().unwrap(),
            ),
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => Event::Mode(id, flags.into_result().unwrap(), width, height, refresh),
            wl_output::Event::Scale { factor } => Event::Scale(id, factor),
            wl_output::Event::Done => Event::Done(id),
            wl_output::Event::Name { name } => Event::Name(id, name),
            wl_output::Event::Description { description } => Event::Description(id, description),
            _ => panic!("unexpected output event"),
        });
    }
}
delegate_noop!(Probe: zxdg_output_manager_v1::ZxdgOutputManagerV1);
impl Dispatch<zxdg_output_v1::ZxdgOutputV1, Log> for Probe {
    fn event(
        _: &mut Self,
        output: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = output.id().protocol_id();
        log.lock().unwrap().push(match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => Event::Position(id, x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => Event::Size(id, width, height),
            zxdg_output_v1::Event::Name { name } => Event::Name(id, name),
            zxdg_output_v1::Event::Description { description } => {
                Event::Description(id, description)
            }
            _ => panic!("xdg-output v3 must use wl_output.done"),
        });
    }
}
impl Dispatch<wl_surface::WlSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = surface.id().protocol_id();
        log.lock().unwrap().push(match event {
            wl_surface::Event::Enter { output } => Event::Enter(id, output.id().protocol_id()),
            wl_surface::Event::Leave { output } => Event::Leave(id, output.id().protocol_id()),
            _ => panic!("unexpected surface event"),
        });
    }
}
fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 0,
        size: (6, 4).into(),
        scale: 1.0,
        location: (0, 0).into(),
    }
}
fn discover(client: &mut TestClient, server: &mut WaylandServer) -> (wl_registry::WlRegistry, Log) {
    let log = Log::default();
    let registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), log.clone());
    client.sync(server);
    (registry, log)
}
fn global(log: &Log, name: &str, version: u32) -> u32 {
    log.lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Global(id, interface, v) if interface == name => {
                assert_eq!(*v, version);
                Some(*id)
            }
            _ => None,
        })
        .unwrap()
}
fn bind(
    client: &mut TestClient,
    server: &mut WaylandServer,
    registry: &wl_registry::WlRegistry,
    log: &Log,
) -> (
    wl_output::WlOutput,
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::ZxdgOutputV1,
) {
    let manager: zxdg_output_manager_v1::ZxdgOutputManagerV1 = registry.bind(
        global(log, "zxdg_output_manager_v1", 3),
        3,
        &client.queue.handle(),
        (),
    );
    let output: wl_output::WlOutput = registry.bind(
        global(log, "wl_output", 4),
        4,
        &client.queue.handle(),
        log.clone(),
    );
    let xdg = manager.get_xdg_output(&output, &client.queue.handle(), log.clone());
    client.sync(server);
    (output, manager, xdg)
}
fn take(log: &Log) -> Vec<Event> {
    std::mem::take(&mut *log.lock().unwrap())
}
fn surface(client: &TestClient, log: &Log) -> wl_surface::WlSurface {
    client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), log.clone())
}
fn native(
    client: &mut TestClient,
    server: &mut WaylandServer,
    log: &Log,
) -> (Native, TestBuffer, WindowId) {
    let native = Native::on_surface(client, surface(client, log));
    let buffer = client.buffer(4, 2, wl_shm::Format::Xrgb8888);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    (native, buffer, id)
}

#[test]
fn registered_outputs_keep_window_membership_scale_and_mode_targets_independent() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (first_output, _first_manager, _first_xdg) =
        bind(&mut client, &mut server, &registry, &log);
    let (first, _first_buffer, first_id) = native(&mut client, &mut server, &log);
    assert!(server.place_window(&first_id, (0, 0).into()));

    // Exercise the core registry before the desktop backend admits multiple heads.
    let second_config = OutputConfiguration {
        size: (16, 12).into(),
        scale: 2.,
        location: (6, 0).into(),
        ..configuration()
    };
    let second = server.install_output(
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        second_config,
        crate::wayland::output_scale::Scaling::new(2.),
        crate::wayland::output_power::OutputPower::new(false),
    );
    server.state.refresh_output_configuration();
    client.sync(&mut server);
    let (second_output, _second_manager, _second_xdg) =
        bind(&mut client, &mut server, &registry, &log);
    assert_eq!(
        server.window(&first_id).unwrap().output_name().as_deref(),
        Some("afar-nested-0")
    );
    server.state.outputs.focus(&second.downgrade());
    let (second_window, _second_buffer, second_id) = native(&mut client, &mut server, &log);
    assert!(server.place_window(&second_id, (6, 0).into()));
    client.sync(&mut server);
    let events = take(&log);
    assert!(events.contains(&Event::Enter(
        first.surface.id().protocol_id(),
        first_output.id().protocol_id()
    )));
    assert!(events.contains(&Event::Enter(
        second_window.surface.id().protocol_id(),
        second_output.id().protocol_id()
    )));
    assert!(!events.contains(&Event::Enter(
        first.surface.id().protocol_id(),
        second_output.id().protocol_id()
    )));

    server
        .set_output_scale("afar-nested-0", OutputScale::new(1.5).unwrap())
        .unwrap();
    client.sync(&mut server);
    let events = take(&log);
    assert!(events.contains(&Event::Scale(first_output.id().protocol_id(), 2)));
    assert!(!events.iter().any(
        |event| matches!(event, Event::Scale(id, _) if *id == second_output.id().protocol_id())
    ));
    assert_eq!(server.output_configuration(), Some(second_config));
    assert_eq!(
        server
            .outputs()
            .map(|(output, _)| output.name())
            .collect::<Vec<_>>(),
        ["DP-1", "afar-nested-0"]
    );
    for (id, size) in [(&first_id, (4, 3)), (&second_id, (8, 6))] {
        assert!(server.change_window_mode(id, WindowModeAction::SetMaximized(true)));
        assert_eq!(server.window_pending(id).unwrap().size, Some(size.into()));
    }
    server.shutdown().unwrap();
    assert_eq!(server.outputs().len(), 0);
}

#[test]
fn metadata_batches_fractional_logical_geometry_and_mode_history_stay_consistent() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (output, _manager, xdg) = bind(&mut client, &mut server, &registry, &log);
    let oid = output.id().protocol_id();
    let xid = xdg.id().protocol_id();
    let received = take(&log);
    assert!(received.contains(&Event::Geometry(
        oid,
        0,
        0,
        0,
        0,
        wl_output::Subpixel::Unknown,
        "Afar".into(),
        "Nested".into(),
        wl_output::Transform::Normal
    )));
    for id in [oid, xid] {
        assert!(received.contains(&Event::Name(id, "afar-nested-0".into())));
        assert!(received.contains(&Event::Description(id, "Afar nested output".into())));
    }
    assert!(received.contains(&Event::Mode(
        oid,
        wl_output::Mode::Current | wl_output::Mode::Preferred,
        6,
        4,
        0
    )));
    assert!(received.contains(&Event::Size(xid, 6, 4)));
    assert_eq!(received.last(), Some(&Event::Done(oid)));
    let changed = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 0,
        size: (9, 7).into(),
        scale: 1.5,
        location: (-4, 5).into(),
    };
    assert!(server.configure_output(&server.output_identity().unwrap(), changed));
    client.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Scale(oid, 2)));
    assert!(received.contains(&Event::Position(xid, -4, 5)));
    assert!(received.contains(&Event::Size(xid, 6, 5)));
    assert_eq!(received.last(), Some(&Event::Done(oid)));
    assert_eq!(
        received
            .iter()
            .filter(|event| **event == Event::Done(oid))
            .count(),
        1
    );
    assert!(!server.configure_output(&server.output_identity().unwrap(), changed));
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    for width in 10..110 {
        server.configure_output(
            &server.output_identity().unwrap(),
            OutputConfiguration {
                size: (width, 7).into(),
                ..changed
            },
        );
    }
    client.sync(&mut server);
    let mut late = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut late, &mut server);
    let (_o, _m, _x) = bind(&mut late, &mut server, &registry, &log);
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|event| matches!(event, Event::Mode(..)))
            .count(),
        1,
        "late binding must not replay every host resize as a mode"
    );
}

#[test]
fn connector_modes_keep_preference_and_fractional_refresh_across_current_mode_changes() {
    use smithay::output::{Mode, PhysicalProperties, Subpixel};
    let preferred = Mode {
        size: (6, 4).into(),
        refresh: 60_000,
    };
    let fractional = Mode {
        refresh: 59_940,
        ..preferred
    };
    let larger = Mode {
        size: (8, 6).into(),
        refresh: 60_000,
    };
    let mut server = WaylandServer::new().unwrap();
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: fractional.size,
        refresh_millihertz: fractional.refresh,
        scale: 1.5,
        location: (-5, 7).into(),
    };
    assert!(server.publish_output(
        OutputDescription {
            name: "drm-226-1-DP-1".into(),
            description: "Fixture monitor".into(),
            physical: PhysicalProperties {
                size: (540, 340).into(),
                subpixel: Subpixel::HorizontalRgb,
                make: "FixtureVendor".into(),
                model: "FixturePanel".into(),
                serial_number: "0001".into()
            },
            modes: OutputModeSet::Fixed {
                modes: vec![preferred, fractional, larger],
                preferred: Some(preferred)
            },
        },
        configuration
    ));
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (output, _manager, xdg) = bind(&mut client, &mut server, &registry, &log);
    let oid = output.id().protocol_id();
    let xid = xdg.id().protocol_id();
    let received = take(&log);
    assert!(received.contains(&Event::Geometry(
        oid,
        -5,
        7,
        540,
        340,
        wl_output::Subpixel::HorizontalRgb,
        "FixtureVendor".into(),
        "FixturePanel".into(),
        wl_output::Transform::Normal
    )));
    for id in [oid, xid] {
        assert!(received.contains(&Event::Name(id, "drm-226-1-DP-1".into())));
        assert!(received.contains(&Event::Description(id, "Fixture monitor".into())));
    }
    assert!(received.contains(&Event::Mode(oid, wl_output::Mode::Current, 6, 4, 59_940)));
    assert!(received.contains(&Event::Mode(oid, wl_output::Mode::Preferred, 6, 4, 60_000)));
    assert!(received.contains(&Event::Mode(oid, wl_output::Mode::empty(), 8, 6, 60_000)));
    assert!(received.contains(&Event::Position(xid, -5, 7)));
    assert!(received.contains(&Event::Size(xid, 4, 3)));
    assert_eq!(received.last(), Some(&Event::Done(oid)));
    let (native, _buffer, id) = native(&mut client, &mut server, &log);
    assert!(server.place_window(&id, (-5, 7).into()));
    client.sync(&mut server);
    assert!(take(&log).contains(&Event::Enter(native.surface.id().protocol_id(), oid)));
    let faster = OutputConfiguration {
        refresh_millihertz: 60_000,
        ..configuration
    };
    assert!(server.configure_output(&server.output_identity().unwrap(), faster));
    client.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Mode(
        oid,
        wl_output::Mode::Current | wl_output::Mode::Preferred,
        6,
        4,
        60_000
    )));
    assert!(!received.iter().any(|event| matches!(
        event,
        Event::Name(..) | Event::Description(..) | Event::Enter(..) | Event::Leave(..)
    )));
    for event in &received {
        if let Event::Size(..) = event {
            assert_eq!(event, &Event::Size(xid, 4, 3));
        }
    }
    assert_eq!(
        received
            .iter()
            .filter(|event| **event == Event::Done(oid))
            .count(),
        1
    );
    let selected = OutputConfiguration {
        size: larger.size,
        ..faster
    };
    assert!(server.configure_output(&server.output_identity().unwrap(), selected));
    client.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Mode(oid, wl_output::Mode::Current, 8, 6, 60_000)));
    assert!(received.contains(&Event::Size(xid, 5, 4)));
    assert!(!server.configure_output(&server.output_identity().unwrap(), selected));
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    let mut late = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut late, &mut server);
    let (output, _manager, _xdg) = bind(&mut late, &mut server, &registry, &log);
    let oid = output.id().protocol_id();
    let received = take(&log);
    assert_eq!(
        received
            .iter()
            .filter(|event| matches!(event, Event::Mode(..)))
            .count(),
        3,
        "selecting a mode must not erase the connector's other modes"
    );
    assert!(received.contains(&Event::Mode(oid, wl_output::Mode::Preferred, 6, 4, 60_000)));
    assert!(received.contains(&Event::Mode(oid, wl_output::Mode::Current, 8, 6, 60_000)));
}

#[test]
fn scene_membership_follows_effective_subsurface_commits_and_window_placement() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (output, _manager, _xdg) = bind(&mut client, &mut server, &registry, &log);
    take(&log);
    let (native, _buffer, id) = native(&mut client, &mut server, &log);
    assert!(take(&log).is_empty());
    server.place_window(&id, (1, 1).into());
    client.sync(&mut server);
    let root = native.surface.id().protocol_id();
    let oid = output.id().protocol_id();
    assert_eq!(take(&log), [Event::Enter(root, oid)]);
    let child = surface(&client, &log);
    let sub = client.subsurface(&child, &native.surface);
    sub.set_position(4, 0);
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    buffer.attach(&child);
    child.commit();
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    native.surface.commit();
    client.sync(&mut server);
    let cid = child.id().protocol_id();
    assert_eq!(take(&log), [Event::Enter(cid, oid)]);
    sub.set_position(10, 0);
    child.commit();
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(cid, oid)]);
    server.place_window(&id, (7, 1).into());
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(root, oid)]);
    server.place_window(&id, (0, 0).into());
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Enter(root, oid)]);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(root, oid)]);
}

#[test]
fn animated_window_reconciles_output_membership_without_client_commits() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (output, _manager, _xdg) = bind(&mut client, &mut server, &registry, &log);
    additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            size: (12, 4).into(),
            location: (6, 0).into(),
            ..configuration()
        },
    );
    client.sync(&mut server);
    let (_neighbor, _manager, _xdg) = bind(&mut client, &mut server, &registry, &log);
    let (native, _buffer, id) = native(&mut client, &mut server, &log);
    native.xdg.set_window_geometry(0, 0, 4, 2);
    let child = surface(&client, &log);
    let role = client.subsurface(&child, &native.surface);
    role.set_position(3, 0);
    let buffer = scene::solid(&client, (1, 1), 0xff00ff00);
    buffer.attach(&child);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    server.place_window(&id, (1, 1).into());
    client.sync(&mut server);
    take(&log);

    server.enable_motion();
    let target = server.window(&id).unwrap().mapping().unwrap();
    let scroll = |server: &mut WaylandServer, x, width| {
        server
            .arrange_windows(|_| {
                vec![WindowPlacement::Scrolling {
                    target: target.clone(),
                    geometry: Rectangle::new((x, 1).into(), (width, 2).into()),
                    mode_origin: (x, 1).into(),
                }]
            })
            .unwrap();
    };
    let root = native.surface.id().protocol_id();
    let child = child.id().protocol_id();
    let oid = output.id().protocol_id();

    scroll(&mut server, 12, 4);
    client.sync(&mut server);
    assert!(take(&log).is_empty(), "the window has not moved yet");
    server.advance_motion(Instant::now() + Duration::from_secs(1));
    client.sync(&mut server);
    let leaves = take(&log);
    assert_eq!(leaves.len(), 2);
    assert!(leaves.contains(&Event::Leave(root, oid)));
    assert!(leaves.contains(&Event::Leave(child, oid)));

    scroll(&mut server, 1, 4);
    client.sync(&mut server);
    assert!(take(&log).is_empty(), "the window is still offscreen");
    server.advance_motion(Instant::now() + Duration::from_secs(1));
    client.sync(&mut server);
    let enters = take(&log);
    assert_eq!(enters.len(), 2);
    assert!(enters.contains(&Event::Enter(root, oid)));
    assert!(enters.contains(&Event::Enter(child, oid)));

    // Growing a tiled window keeps the old buffer unstretched at 1:1 while
    // waiting for a client commit; shrinking clips the child past the right edge.
    scroll(&mut server, 1, 8);
    server.advance_motion(Instant::now() + Duration::from_secs(1));
    client.sync(&mut server);
    assert!(take(&log).is_empty());

    scroll(&mut server, 1, 2);
    server.advance_motion(Instant::now() + Duration::from_secs(1));
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(child, oid)]);

    scroll(&mut server, 12, 2);
    server.set_animations(crate::wayland::Animations::new(false, 1.).unwrap());
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(root, oid)]);
}

#[test]
fn late_and_duplicate_bindings_receive_only_their_surface_membership() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut a = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut a, &mut server);
    let (native, _buffer, id) = native(&mut a, &mut server, &log);
    server.place_window(&id, (0, 0).into());
    a.sync(&mut server);
    assert!(
        !log.lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::Enter(..)))
    );
    let (output, _manager, _xdg) = bind(&mut a, &mut server, &registry, &log);
    assert!(log.lock().unwrap().contains(&Event::Enter(
        native.surface.id().protocol_id(),
        output.id().protocol_id()
    )));
    let mut b = TestClient::connect(&mut server);
    let (rb, eb) = discover(&mut b, &mut server);
    let (_ob, _mb, _xb) = bind(&mut b, &mut server, &rb, &eb);
    assert!(
        !eb.lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::Enter(..)))
    );
    let extra: wl_output::WlOutput = registry.bind(
        global(&log, "wl_output", 4),
        4,
        &a.queue.handle(),
        log.clone(),
    );
    a.sync(&mut server);
    assert!(log.lock().unwrap().contains(&Event::Enter(
        native.surface.id().protocol_id(),
        extra.id().protocol_id()
    )));
    output.release();
    a.sync(&mut server);
    take(&log);
    server.remove_output(&server.output_identity().unwrap());
    a.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Leave(
        native.surface.id().protocol_id(),
        extra.id().protocol_id()
    )));
    assert!(!received.contains(&Event::Leave(
        native.surface.id().protocol_id(),
        output.id().protocol_id()
    )));
}

#[test]
fn cursor_membership_uses_hotspot_and_visibility_without_changing_keyboard_focus() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (output, _m, _x) = bind(&mut client, &mut server, &registry, &log);
    let (native, _buffer, id) = native(&mut client, &mut server, &log);
    server.place_window(&id, (0, 0).into());
    server.set_keyboard_focus(Some(&id));
    let (pointer, events) = pointer::bind(&mut client, &mut server);
    server.pointer_motion((3.0, 1.0).into(), InputTime::now());
    client.sync(&mut server);
    let serial = events
        .lock()
        .unwrap()
        .iter()
        .find_map(|event| {
            if let pointer::Event::Enter(_, _, _, serial) = event {
                Some(*serial)
            } else {
                None
            }
        })
        .unwrap();
    let cursor = surface(&client, &log);
    let buffer = client.buffer(2, 1, wl_shm::Format::Argb8888);
    buffer.attach(&cursor);
    cursor.commit();
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    let cid = cursor.id().protocol_id();
    let oid = output.id().protocol_id();
    assert!(take(&log).contains(&Event::Enter(cid, oid)));
    assert!(
        server
            .begin_keyboard_window_interaction(&id, crate::wayland::KeyboardWindowOperation::Move)
    );
    client.sync(&mut server);
    assert!(take(&log).contains(&Event::Leave(cid, oid)));
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    cursor.commit();
    client.sync(&mut server);
    assert!(
        !take(&log)
            .iter()
            .any(|event| matches!(event, Event::Enter(surface, _) if *surface == cid))
    );
    assert!(server.finish_keyboard_window_interaction(&id));
    client.sync(&mut server);
    assert!(take(&log).contains(&Event::Enter(cid, oid)));
    pointer.set_cursor(serial, Some(&cursor), 10, 0);
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(cid, oid)]);
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Enter(cid, oid)]);
    pointer.set_cursor(serial, None, 0, 0);
    client.sync(&mut server);
    assert_eq!(take(&log), [Event::Leave(cid, oid)]);
    assert_eq!(server.keyboard_focus(), Some(&id));
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    assert!(
        server
            .begin_keyboard_window_interaction(&id, crate::wayland::KeyboardWindowOperation::Move)
    );
    client.sync(&mut server);
    take(&log);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert!(
        !take(&log)
            .iter()
            .any(|event| matches!(event, Event::Enter(surface, _) if *surface == cid)),
        "losing the operation target briefly restored its old cursor surface"
    );
}

#[test]
fn removed_outputs_and_late_xdg_requests_cannot_affect_a_replacement() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (registry, log) = discover(&mut client, &mut server);
    let (old, manager, old_xdg) = bind(&mut client, &mut server, &registry, &log);
    let (native, _buffer, id) = native(&mut client, &mut server, &log);
    server.place_window(&id, (0, 0).into());
    client.sync(&mut server);
    let old_global = global(&log, "wl_output", 4);
    take(&log);
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Removed(old_global)));
    assert!(received.contains(&Event::Leave(
        native.surface.id().protocol_id(),
        old.id().protocol_id()
    )));
    assert_eq!(server.window(&id).unwrap().location(), Some((0, 0).into()));
    assert!(server.window(&id).unwrap().is_mapped());
    let inert = manager.get_xdg_output(&old, &client.queue.handle(), log.clone());
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    server.publish_output(OutputDescription::nested(), configuration());
    client.sync(&mut server);
    let fresh_global = global(&log, "wl_output", 4);
    let fresh: wl_output::WlOutput =
        registry.bind(fresh_global, 4, &client.queue.handle(), log.clone());
    assert_ne!(fresh.id(), old.id());
    let new_xdg = manager.get_xdg_output(&fresh, &client.queue.handle(), log.clone());
    client.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Enter(
        native.surface.id().protocol_id(),
        fresh.id().protocol_id()
    )));
    assert!(!received.iter().any(|event|matches!(event,Event::Enter(_,oid)|Event::Mode(oid,..) if *oid==old.id().protocol_id())));
    server.configure_output(
        &server.output_identity().unwrap(),
        OutputConfiguration {
            scale: 2.0,
            ..configuration()
        },
    );
    client.sync(&mut server);
    let received = take(&log);
    assert!(received.contains(&Event::Size(new_xdg.id().protocol_id(), 3, 2)));
    assert!(
        !received
            .iter()
            .any(|event| matches!(event,Event::Size(oid,..) if *oid==old_xdg.id().protocol_id()))
    );
    inert.destroy();
    old_xdg.destroy();
    old.release();
    client.sync(&mut server);
}

#[test]
fn role_surface_and_client_teardown_leave_surviving_descendants_and_clients_consistent() {
    for case in 0..4 {
        let mut server = WaylandServer::new().unwrap();
        server.publish_output(OutputDescription::nested(), configuration());
        let mut client = TestClient::connect(&mut server);
        let (registry, log) = discover(&mut client, &mut server);
        let (output, _m, _x) = bind(&mut client, &mut server, &registry, &log);
        let (native, _buffer, id) = native(&mut client, &mut server, &log);
        server.place_window(&id, (0, 0).into());
        let child = surface(&client, &log);
        let sub = client.subsurface(&child, &native.surface);
        sub.set_position(-1, 0);
        let buffer = pixels(&client, 1);
        buffer.attach(&child);
        child.commit();
        native.surface.commit();
        client.sync(&mut server);
        let (_pointer, _events) = pointer::bind(&mut client, &mut server);
        server.pointer_motion((0.5, 0.5).into(), InputTime::now());
        client.sync(&mut server);
        take(&log);
        match case {
            0 => native.top.destroy(),
            1 => native.surface.destroy(),
            2 => sub.destroy(),
            _ => child.destroy(),
        };
        client.sync(&mut server);
        let received = take(&log);
        if case < 2 {
            assert!(server.pointer_focus().is_none());
        } else {
            assert_eq!(
                server.pointer_focus().as_ref(),
                Some(server.window(&id).unwrap().surface_id())
            );
        }
        if case < 3 {
            assert!(
                received.contains(&Event::Leave(
                    child.id().protocol_id(),
                    output.id().protocol_id()
                )),
                "case {case}"
            );
        }
        let mut healthy = TestClient::connect(&mut server);
        let (rh, eh) = discover(&mut healthy, &mut server);
        let (_o, _m, _x) = bind(&mut healthy, &mut server, &rh, &eh);
        client.disconnect(&mut server);
        healthy.sync(&mut server);
        assert!(
            !eh.lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, Event::Enter(..) | Event::Leave(..)))
        );
    }
}

#[test]
fn host_zero_size_suspends_metadata_and_close_requires_explicit_republication() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    server.handle_output_event(
        &WinitEvent::Resized {
            size: (0, 0).into(),
            scale_factor: 1.0,
        },
        (0, 0).into(),
    );
    assert_eq!(server.output_configuration(), Some(configuration()));
    server.handle_output_event(&WinitEvent::CloseRequested, (0, 0).into());
    assert!(server.output_configuration().is_none());
    server.handle_output_event(
        &WinitEvent::Resized {
            size: (6, 4).into(),
            scale_factor: 1.0,
        },
        (0, 0).into(),
    );
    assert!(server.output_configuration().is_none());
    assert!(server.publish_output(OutputDescription::nested(), configuration()));
    server.shutdown().unwrap();
    assert!(!server.publish_output(OutputDescription::nested(), configuration()));
}

#[test]
fn removed_output_accepts_in_flight_bindings_until_its_original_clients_disconnect() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let retired = server.state.outputs.focused().unwrap().output.downgrade();
    let mut first = TestClient::connect(&mut server);
    let (first_registry, first_log) = discover(&mut first, &mut server);
    let mut second = TestClient::connect(&mut server);
    let (second_registry, second_log) = discover(&mut second, &mut server);
    server.remove_output(&server.output_identity().unwrap());
    assert!(
        retired.upgrade().is_none(),
        "protocol retirement must not retain the output or its resources"
    );
    // These clients received the advertisement before removal, but have not
    // consumed the removal event when they send their output/xdg-output binds.
    let _first = bind(&mut first, &mut server, &first_registry, &first_log);
    assert!(
        take(&first_log)
            .iter()
            .all(|event| matches!(event, Event::Global(..) | Event::Removed(..))),
        "late bindings must be inert"
    );
    let mut newer = TestClient::connect(&mut server);
    let (_, newer_log) = discover(&mut newer, &mut server);
    assert!(!newer_log.lock().unwrap().iter().any(|event| {
        matches!(event, Event::Global(_, interface, _) if interface == "wl_output")
    }));
    first.socket.shutdown(std::net::Shutdown::Both).unwrap();
    newer.sync(&mut server);
    assert!(
        server.retired_output_globals.len() == 1,
        "the remaining original client may still bind its cached advertisement"
    );
    let _second = bind(&mut second, &mut server, &second_registry, &second_log);
    second.socket.shutdown(std::net::Shutdown::Both).unwrap();
    newer.sync(&mut server);
    assert!(
        server.retired_output_globals.is_empty(),
        "later clients must not retain retired protocol registrations"
    );
}
