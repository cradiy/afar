use super::*;
mod multi_output;
use wayland_client::event_created_child;
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1 as configured_head,
    zwlr_output_configuration_v1 as configuration, zwlr_output_head_v1 as head,
    zwlr_output_manager_v1 as manager, zwlr_output_mode_v1 as mode,
};

type Log = Arc<Mutex<Events>>;
#[derive(Default)]
struct Events {
    manager: Option<wayland_client::Weak<manager::ZwlrOutputManagerV1>>,
    heads: Vec<head::ZwlrOutputHeadV1>,
    serial: u32,
    done: usize,
    finished: bool,
    snapshots: Vec<Vec<(String, f64)>>,
}
#[derive(Default)]
struct HeadEvents {
    name: String,
    make: Option<String>,
    model: Option<String>,
    serial_number: Option<String>,
    enabled: bool,
    scale: f64,
    position: (i32, i32),
    mode: Option<mode::ZwlrOutputModeV1>,
    adaptive_sync: Option<head::AdaptiveSyncState>,
    finished: bool,
}
type HeadLog = Arc<Mutex<HeadEvents>>;
type ResultLog = Arc<Mutex<Vec<&'static str>>>;

impl Dispatch<wl_registry::WlRegistry, Log> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        log: &Log,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwlr_output_manager_v1"
        {
            assert_eq!(version, 4);
            let manager: manager::ZwlrOutputManagerV1 = registry.bind(name, 4, qh, log.clone());
            log.lock().unwrap().manager = Some(manager.downgrade());
        }
    }
}
impl Dispatch<manager::ZwlrOutputManagerV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &manager::ZwlrOutputManagerV1,
        event: manager::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        assert!(!log.finished);
        match event {
            manager::Event::Head { head } => log.heads.push(head),
            manager::Event::Done { serial } => {
                log.serial = serial;
                log.done += 1;
                let mut snapshot: Vec<_> = log
                    .heads
                    .iter()
                    .filter_map(|head| {
                        let head = head.data::<HeadLog>().unwrap().lock().unwrap();
                        (!head.finished).then(|| (head.name.clone(), head.scale))
                    })
                    .collect();
                snapshot.sort_by(|a, b| a.0.cmp(&b.0));
                log.snapshots.push(snapshot);
            }
            manager::Event::Finished => log.finished = true,
            _ => unreachable!(),
        }
    }
    event_created_child!(Probe, manager::ZwlrOutputManagerV1, [0 => (head::ZwlrOutputHeadV1, HeadLog::default())]);
}
impl Dispatch<head::ZwlrOutputHeadV1, HeadLog> for Probe {
    fn event(
        _: &mut Self,
        object: &head::ZwlrOutputHeadV1,
        event: head::Event,
        log: &HeadLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        assert!(!log.finished);
        match event {
            head::Event::Name { name } => log.name = name,
            head::Event::Make { make } => log.make = Some(make),
            head::Event::Model { model } => log.model = Some(model),
            head::Event::SerialNumber { serial_number } => log.serial_number = Some(serial_number),
            head::Event::Enabled { enabled } => log.enabled = enabled != 0,
            head::Event::CurrentMode { mode } => log.mode = Some(mode),
            head::Event::Scale { scale } => log.scale = scale,
            head::Event::Position { x, y } => log.position = (x, y),
            head::Event::AdaptiveSync { state } => {
                if let wayland_client::WEnum::Value(state) = state {
                    log.adaptive_sync = Some(state);
                }
            }
            head::Event::Finished => {
                log.finished = true;
                object.release();
            }
            _ => (),
        }
    }
    event_created_child!(Probe, head::ZwlrOutputHeadV1, [3 => (mode::ZwlrOutputModeV1, ())]);
}
impl Dispatch<mode::ZwlrOutputModeV1, ()> for Probe {
    fn event(
        _: &mut Self,
        object: &mode::ZwlrOutputModeV1,
        event: mode::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let mode::Event::Finished = event {
            object
                .backend()
                .upgrade()
                .unwrap()
                .destroy_object(&object.id())
                .unwrap();
        }
    }
}
delegate_noop!(Probe: ignore configured_head::ZwlrOutputConfigurationHeadV1);
impl Dispatch<configuration::ZwlrOutputConfigurationV1, ResultLog> for Probe {
    fn event(
        _: &mut Self,
        _: &configuration::ZwlrOutputConfigurationV1,
        event: configuration::Event,
        log: &ResultLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            configuration::Event::Succeeded => "succeeded",
            configuration::Event::Failed => "failed",
            configuration::Event::Cancelled => "cancelled",
            _ => unreachable!(),
        });
    }
}
struct Watcher {
    client: TestClient,
    log: Log,
}
impl Watcher {
    fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let log = Log::default();
        let _registry = client
            .connection
            .display()
            .get_registry(&client.queue.handle(), log.clone());
        client.sync(server);
        client.sync(server);
        Self { client, log }
    }
    fn manager(&self) -> manager::ZwlrOutputManagerV1 {
        self.log
            .lock()
            .unwrap()
            .manager
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap()
    }
    fn head(&self) -> head::ZwlrOutputHeadV1 {
        self.log.lock().unwrap().heads.last().unwrap().clone()
    }
    fn transaction(&self) -> (configuration::ZwlrOutputConfigurationV1, ResultLog) {
        let results = ResultLog::default();
        (
            self.manager().create_configuration(
                self.log.lock().unwrap().serial,
                &self.client.queue.handle(),
                results.clone(),
            ),
            results,
        )
    }
    fn enabled(
        &self,
        config: &configuration::ZwlrOutputConfigurationV1,
    ) -> configured_head::ZwlrOutputConfigurationHeadV1 {
        config.enable_head(&self.head(), &self.client.queue.handle(), ())
    }
}
fn output(server: &mut WaylandServer) {
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (1200, 900).into(),
            scale: 1.,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
}

#[test]
fn scale_test_apply_stale_serial_and_unsupported_changes_are_atomic() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_management();
    output(&mut server);
    let mut watcher = Watcher::new(&mut server);
    let head = watcher.head();
    let info = head.data::<HeadLog>().unwrap().lock().unwrap();
    assert_eq!(info.name, "afar-nested-0");
    assert!(info.mode.is_some());
    assert_eq!(info.scale, 1.);
    drop(info);
    let (unchanged, results) = watcher.transaction();
    watcher.enabled(&unchanged);
    unchanged.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    unchanged.destroy();
    let original = server.output_configuration().unwrap();
    server.configure_output(
        &server.output_identity().unwrap(),
        OutputConfiguration {
            scale: 1.25,
            ..original
        },
    );
    watcher.client.sync(&mut server);
    assert_eq!(
        server.output_configuration().unwrap().scale,
        1.25,
        "an omitted scale must not pin a runtime override"
    );
    server.configure_output(&server.output_identity().unwrap(), original);
    watcher.client.sync(&mut server);
    let (tested, results) = watcher.transaction();
    watcher.enabled(&tested).set_scale(1.5);
    tested.test();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(server.output_configuration().unwrap().scale, 1.);
    tested.destroy();

    let (stale, stale_results) = watcher.transaction();
    watcher.enabled(&stale).set_scale(2.);
    let (apply, results) = watcher.transaction();
    watcher.enabled(&apply).set_scale(1.5);
    apply.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(server.output_configuration().unwrap().scale, 1.5);
    assert_eq!(head.data::<HeadLog>().unwrap().lock().unwrap().scale, 1.5);
    stale.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*stale_results.lock().unwrap(), ["cancelled"]);
    stale.destroy();
    apply.destroy();

    for unsupported in 0..4 {
        let (config, results) = watcher.transaction();
        if unsupported == 0 {
            config.disable_head(&head);
        } else {
            let settings = watcher.enabled(&config);
            settings.set_scale(if unsupported == 3 { 1000. } else { 2. });
            match unsupported {
                1 => settings.set_position(1, 0),
                2 => settings.set_custom_mode(800, 600, 0),
                3 => (),
                _ => unreachable!(),
            }
        }
        config.apply();
        watcher.client.sync(&mut server);
        assert_eq!(*results.lock().unwrap(), ["failed"]);
        assert_eq!(server.output_configuration().unwrap().scale, 1.5);
        config.destroy();
    }
}

#[test]
fn malformed_transactions_disconnect_only_the_offending_client() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_management();
    output(&mut server);
    let mut healthy = Watcher::new(&mut server);
    for invalid in 0..5 {
        let watcher = Watcher::new(&mut server);
        let (config, _) = watcher.transaction();
        match invalid {
            0 => config.apply(), // Missing head.
            1 => {
                watcher.enabled(&config);
                watcher.enabled(&config);
            }
            2 => {
                let head = watcher.enabled(&config);
                head.set_scale(1.5);
                head.set_scale(2.);
            }
            3 => {
                watcher.enabled(&config);
                config.test();
                watcher.enabled(&config);
            }
            4 => {
                watcher.enabled(&config).set_scale(0.);
            }
            _ => unreachable!(),
        }
        watcher.client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(watcher.client.data.upgrade().is_none());
        healthy.client.sync(&mut server);
        assert_eq!(server.output_configuration().unwrap().scale, 1.);
    }
}

#[test]
fn output_removal_cancels_transactions_and_retires_heads_without_losing_subscriptions() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_management();
    output(&mut server);
    let mut watcher = Watcher::new(&mut server);
    let old = watcher.head();
    let (config, results) = watcher.transaction();
    watcher.enabled(&config).set_scale(1.5);
    watcher.client.sync(&mut server);
    server.remove_output(&server.output_identity().unwrap());
    config.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["cancelled"]);
    assert!(old.data::<HeadLog>().unwrap().lock().unwrap().finished);
    config.destroy();
    output(&mut server);
    watcher.client.sync(&mut server);
    assert_ne!(watcher.head().id(), old.id());
    watcher.manager().stop();
    watcher.client.sync(&mut server);
    assert!(watcher.log.lock().unwrap().finished);
    let done = watcher.log.lock().unwrap().done;
    server
        .set_output_scale("afar-nested-0", OutputScale::new(2.).unwrap())
        .unwrap();
    watcher.client.sync(&mut server);
    assert_eq!(watcher.log.lock().unwrap().done, done);
    watcher.client.disconnect(&mut server);
}

#[test]
fn output_management_v4_advertises_identity_metadata_and_controls_adaptive_sync() {
    use smithay::output::PhysicalProperties;
    use std::collections::BTreeMap;

    let mut server = WaylandServer::new().unwrap();
    server.enable_output_management();
    server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            description: "Test VRR Monitor".into(),
            physical: PhysicalProperties {
                size: (600, 340).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: "Acme".into(),
                model: "ProDisplay".into(),
                serial_number: "SN-42".into(),
            },
            modes: OutputModeSet::Dynamic,
        },
        OutputConfiguration {
            transform: Transform::Normal,
            size: (1920, 1080).into(),
            refresh_millihertz: 144_000,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let identity = server.output_identity().unwrap();
    let mut watcher = Watcher::new(&mut server);

    // Version 2 metadata and version 4 default disabled adaptive_sync.
    {
        let head = watcher.head();
        let data = head.data::<HeadLog>().unwrap().lock().unwrap();
        assert_eq!(data.make.as_deref(), Some("Acme"));
        assert_eq!(data.model.as_deref(), Some("ProDisplay"));
        assert_eq!(data.serial_number.as_deref(), Some("SN-42"));
        assert_eq!(data.adaptive_sync, Some(head::AdaptiveSyncState::Disabled));
    }

    // Requesting adaptive_sync=enabled on a non-VRR connector fails cleanly.
    let (config, results) = watcher.transaction();
    watcher
        .enabled(&config)
        .set_adaptive_sync(head::AdaptiveSyncState::Enabled);
    config.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["failed"]);
    assert_eq!(server.output_vrr_policy(&identity), OutputVrr::Off);
    config.destroy();

    // Mark connector VRR-capable -> test succeeds without mutating, apply enables VRR.
    server.set_output_vrr_supported(&identity, true);
    watcher.client.sync(&mut server);

    let (config, results) = watcher.transaction();
    watcher
        .enabled(&config)
        .set_adaptive_sync(head::AdaptiveSyncState::Enabled);
    config.test();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(server.output_vrr_policy(&identity), OutputVrr::Off);
    config.destroy();

    let (config, results) = watcher.transaction();
    watcher
        .enabled(&config)
        .set_adaptive_sync(head::AdaptiveSyncState::Enabled);
    config.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(server.output_vrr_policy(&identity), OutputVrr::On);
    assert_eq!(
        watcher
            .head()
            .data::<HeadLog>()
            .unwrap()
            .lock()
            .unwrap()
            .adaptive_sync,
        Some(head::AdaptiveSyncState::Enabled)
    );
    config.destroy();

    // KDL config change to vrr=Off clears runtime override and notifies v4 clients.
    server
        .configure_outputs(&BTreeMap::from([(
            "DP-1".into(),
            ConfiguredOutput {
                vrr: Some(OutputVrr::Off),
                ..ConfiguredOutput::default()
            },
        )]))
        .unwrap();
    watcher.client.sync(&mut server);
    assert_eq!(server.output_vrr_policy(&identity), OutputVrr::Off);
    assert_eq!(
        watcher
            .head()
            .data::<HeadLog>()
            .unwrap()
            .lock()
            .unwrap()
            .adaptive_sync,
        Some(head::AdaptiveSyncState::Disabled)
    );

    // Duplicate set_adaptive_sync on the same head disconnects the offending client.
    let offending = Watcher::new(&mut server);
    let (config, _) = offending.transaction();
    let head = offending.enabled(&config);
    head.set_adaptive_sync(head::AdaptiveSyncState::Enabled);
    head.set_adaptive_sync(head::AdaptiveSyncState::Disabled);
    offending.client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(offending.client.data.upgrade().is_none());

    // Version 3 head/mode release requests succeed cleanly.
    let head = watcher.head();
    if let Some(mode) = head.data::<HeadLog>().unwrap().lock().unwrap().mode.take() {
        mode.release();
    }
    head.release();
    watcher.client.sync(&mut server);
    watcher.client.disconnect(&mut server);
}
