use super::*;
use smithay::output::WeakOutput;

fn heads() -> (WaylandServer, WeakOutput, WeakOutput) {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_management();
    server.enable_output_positioning();
    output(&mut server);
    let first = server.output_identity().unwrap();
    server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (1600, 1000).into(),
            scale: 2.,
            location: (1200, 0).into(),
            refresh_millihertz: 144_000,
        },
    );
    let second = server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .0
        .downgrade();
    (server, first, second)
}

impl Watcher {
    fn named(&self, name: &str) -> head::ZwlrOutputHeadV1 {
        self.log
            .lock()
            .unwrap()
            .heads
            .iter()
            .find(|head| {
                let info = head.data::<HeadLog>().unwrap().lock().unwrap();
                !info.finished && info.name == name
            })
            .unwrap()
            .clone()
    }

    fn enable(
        &self,
        config: &configuration::ZwlrOutputConfigurationV1,
        name: &str,
    ) -> configured_head::ZwlrOutputConfigurationHeadV1 {
        config.enable_head(&self.named(name), &self.client.queue.handle(), ())
    }
}

#[test]
fn all_heads_are_advertised_and_geometry_batches_have_one_complete_done_boundary() {
    let (mut server, first, second) = heads();
    let mut watcher = Watcher::new(&mut server);
    assert_eq!(
        watcher.log.lock().unwrap().snapshots.as_slice(),
        &[vec![("DP-1".into(), 2.), ("afar-nested-0".into(), 1.)]]
    );
    let (tested, results) = watcher.transaction();
    let stage = |watcher: &Watcher, config: &configuration::ZwlrOutputConfigurationV1| {
        let left = watcher.enable(config, "afar-nested-0");
        left.set_scale(1.5);
        left.set_position(-800, 100);
        let right = watcher.enable(config, "DP-1");
        right.set_scale(2.5);
        right.set_position(0, 100);
    };
    stage(&watcher, &tested);
    tested.test();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(watcher.log.lock().unwrap().snapshots.len(), 1);
    assert!(!server.output_positions_are_manual());
    assert_eq!(
        server.output_configuration().unwrap().location,
        (0, 0).into()
    );
    let (applied, results) = watcher.transaction();
    stage(&watcher, &applied);
    applied.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    let batches = watcher.log.lock().unwrap();
    assert_eq!(
        batches.snapshots.len(),
        2,
        "one configuration must not expose intermediate per-head states"
    );
    assert_eq!(
        batches.snapshots[1],
        [("DP-1".into(), 2.5), ("afar-nested-0".into(), 1.5)]
    );
    drop(batches);
    assert!(server.output_positions_are_manual());
    assert_eq!(
        server.output_configuration().unwrap().location,
        (-800, 100).into()
    );
    for (name, position) in [("afar-nested-0", (-800, 100)), ("DP-1", (0, 100))] {
        let head = watcher.named(name);
        assert_eq!(
            head.data::<HeadLog>().unwrap().lock().unwrap().position,
            position
        );
    }
    let (unchanged, results) = watcher.transaction();
    watcher.enable(&unchanged, "afar-nested-0");
    watcher.enable(&unchanged, "DP-1");
    server.select_output(&second);
    server.state.refresh_output_management();
    unchanged.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(watcher.log.lock().unwrap().snapshots.len(), 2);
    server.select_output(&first);
    server.state.refresh_output_management();
    watcher.client.sync(&mut server);
    assert_eq!(watcher.log.lock().unwrap().snapshots.len(), 2);
}

#[test]
fn an_unsupported_head_rejects_the_whole_batch_without_pinning_other_runtime_scales() {
    let (mut server, first, _) = heads();
    let mut watcher = Watcher::new(&mut server);
    for invalid in 0..3 {
        let (config, results) = watcher.transaction();
        let first = watcher.enable(&config, "afar-nested-0");
        first.set_scale(1.5);
        first.set_position(-800, 0);
        if invalid == 0 {
            config.disable_head(&watcher.named("DP-1"));
        } else {
            let changed = watcher.enable(&config, "DP-1");
            if invalid == 1 {
                changed.set_scale(2000.);
            } else {
                changed.set_position(i32::MAX, 0);
            }
        }
        config.apply();
        watcher.client.sync(&mut server);
        assert_eq!(*results.lock().unwrap(), ["failed"]);
        assert_eq!(watcher.log.lock().unwrap().snapshots.len(), 1);
        assert!(!server.output_positions_are_manual());
        config.destroy();
    }
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &first)
        .unwrap()
        .1;
    assert!(server.configure_output(
        &first,
        OutputConfiguration {
            scale: 1.25,
            ..configuration
        }
    ));
    watcher.client.sync(&mut server);
    assert_eq!(
        server.output_configuration().unwrap().scale,
        1.25,
        "a rejected batch must not pin an earlier head's runtime override"
    );
}

#[test]
fn replacing_one_head_cancels_stale_batches_and_preserves_the_other_heads_objects() {
    let (mut server, first, second) = heads();
    let mut watcher = Watcher::new(&mut server);
    let retained = watcher.named("afar-nested-0");
    let old = watcher.named("DP-1");
    let (stale, results) = watcher.transaction();
    watcher.enable(&stale, "afar-nested-0").set_scale(1.5);
    watcher.enable(&stale, "DP-1").set_scale(2.5);
    watcher.client.sync(&mut server);
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &second)
        .unwrap()
        .1;
    assert!(server.replace_output(
        &second,
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        configuration
    ));
    stale.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["cancelled"]);
    assert!(old.data::<HeadLog>().unwrap().lock().unwrap().finished);
    assert_eq!(watcher.named("afar-nested-0"), retained);
    assert_ne!(watcher.named("DP-1"), old);
    let (applied, results) = watcher.transaction();
    watcher.enable(&applied, "afar-nested-0").set_scale(1.5);
    watcher.enable(&applied, "DP-1").set_scale(2.5);
    applied.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);
    assert_eq!(
        watcher.log.lock().unwrap().snapshots.last().unwrap(),
        &[("DP-1".into(), 2.5), ("afar-nested-0".into(), 1.5)]
    );
    assert!(server.remove_output(&first));
    watcher.client.sync(&mut server);
    assert!(retained.data::<HeadLog>().unwrap().lock().unwrap().finished);
    assert_eq!(
        watcher.log.lock().unwrap().snapshots.last().unwrap(),
        &[("DP-1".into(), 2.5)]
    );
}

#[test]
fn missing_and_duplicate_heads_disconnect_only_the_malformed_multi_head_client() {
    let (mut server, _, _) = heads();
    let mut healthy = Watcher::new(&mut server);
    for duplicate in [false, true] {
        let broken = Watcher::new(&mut server);
        let (config, _) = broken.transaction();
        broken.enable(&config, "afar-nested-0");
        if duplicate {
            config.disable_head(&broken.named("afar-nested-0"));
        } else {
            config.apply();
        }
        broken.client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(broken.client.data.upgrade().is_none());
        healthy.client.sync(&mut server);
        assert_eq!(healthy.log.lock().unwrap().snapshots.len(), 1);
    }
}

#[test]
fn a_finished_mode_cannot_configure_its_still_live_head() {
    let (mut server, first, _) = heads();
    let broken = Watcher::new(&mut server);
    let old = broken
        .named("afar-nested-0")
        .data::<HeadLog>()
        .unwrap()
        .lock()
        .unwrap()
        .mode
        .clone()
        .unwrap();
    let configuration = server
        .outputs()
        .find(|(output, _)| *output == &first)
        .unwrap()
        .1;
    server.configure_output(
        &first,
        OutputConfiguration {
            size: (1000, 800).into(),
            ..configuration
        },
    );
    // The client queues its old mode while finished is still in transit.
    // SetMode must reject that retired object even though its head remains live.
    let (config, _) = broken.transaction();
    broken.enable(&config, "DP-1");
    broken.enable(&config, "afar-nested-0").set_mode(&old);
    broken.client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(broken.client.data.upgrade().is_none());
    let mut healthy = Watcher::new(&mut server);
    healthy.client.sync(&mut server);
    assert_eq!(healthy.log.lock().unwrap().snapshots.len(), 1);
}

mod lock_probe {
    use super::*;
    use wayland_client::protocol::wl_output;
    use wayland_protocols::ext::session_lock::v1::client::{
        ext_session_lock_manager_v1 as manager, ext_session_lock_surface_v1 as lock_surface,
        ext_session_lock_v1 as lock,
    };

    #[derive(Default)]
    pub(super) struct LockGlobals {
        pub(super) manager: Option<manager::ExtSessionLockManagerV1>,
        pub(super) outputs: Vec<wl_output::WlOutput>,
    }
    pub(super) type SharedLockGlobals = Arc<Mutex<LockGlobals>>;
    #[derive(Default)]
    pub(super) struct LockEvents {
        pub(super) locked: usize,
        pub(super) finished: usize,
        pub(super) configures: usize,
    }
    pub(super) type LockLog = Arc<Mutex<LockEvents>>;

    impl Dispatch<wl_registry::WlRegistry, SharedLockGlobals> for Probe {
        fn event(
            _: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            globals: &SharedLockGlobals,
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                let mut globals = globals.lock().unwrap();
                match interface.as_str() {
                    "ext_session_lock_manager_v1" => {
                        globals.manager = Some(registry.bind(name, 1, qh, ()));
                    }
                    "wl_output" => {
                        globals.outputs.push(registry.bind(name, version.min(4), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<lock::ExtSessionLockV1, LockLog> for Probe {
        fn event(
            _: &mut Self,
            _: &lock::ExtSessionLockV1,
            event: lock::Event,
            log: &LockLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let mut log = log.lock().unwrap();
            match event {
                lock::Event::Locked => log.locked += 1,
                lock::Event::Finished => log.finished += 1,
                _ => {}
            }
        }
    }

    impl Dispatch<lock_surface::ExtSessionLockSurfaceV1, LockLog> for Probe {
        fn event(
            _: &mut Self,
            surface: &lock_surface::ExtSessionLockSurfaceV1,
            event: lock_surface::Event,
            log: &LockLog,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let lock_surface::Event::Configure { serial, .. } = event {
                log.lock().unwrap().configures += 1;
                surface.ack_configure(serial);
            }
        }
    }
}

#[test]
fn compositor_park_and_unpark_preserve_management_head_and_respect_session_lock() {
    let (mut server, first, second) = heads();
    server.enable_session_lock();
    let mut watcher = Watcher::new(&mut server);
    let internal_head = watcher.named("afar-nested-0");
    let external_head = watcher.named("DP-1");

    // Customize internal output geometry via wlr-output-management before parking it.
    let (config, results) = watcher.transaction();
    let internal_cfg = watcher.enable(&config, "afar-nested-0");
    internal_cfg.set_scale(1.5);
    internal_cfg.set_position(-800, 100);
    watcher.enable(&config, "DP-1");
    config.apply();
    watcher.client.sync(&mut server);
    assert_eq!(*results.lock().unwrap(), ["succeeded"]);

    // Part 1: Parking internal head removes it from desktop outputs (clamshell)
    // while keeping its management head object alive with enabled=false.
    assert!(server.park_output(&first));
    watcher.client.sync(&mut server);
    assert_eq!(server.outputs().len(), 1);
    assert_eq!(server.output_name().as_deref(), Some("DP-1"));
    assert_eq!(watcher.named("afar-nested-0"), internal_head);
    assert_eq!(watcher.named("DP-1"), external_head);
    assert!(!internal_head.data::<HeadLog>().unwrap().lock().unwrap().enabled);
    assert!(external_head.data::<HeadLog>().unwrap().lock().unwrap().enabled);

    // Unparking restores the internal output with its saved geometry and same head object.
    let restored = server
        .unpark_output(
            &first,
            &OutputDescription {
                name: "afar-nested-0".into(),
                ..OutputDescription::nested()
            },
        )
        .expect("parked head should unpark");
    watcher.client.sync(&mut server);
    assert_eq!(server.outputs().len(), 2);
    assert_eq!(watcher.named("afar-nested-0"), internal_head);
    let head_state = internal_head.data::<HeadLog>().unwrap().lock().unwrap();
    assert!(head_state.enabled);
    assert_eq!(head_state.scale, 1.5);
    assert_eq!(head_state.position, (-800, 100));
    drop(head_state);

    // Part 2: Parking down to 0 outputs and unparking under an active session lock
    // preserves lock state and re-advertises outputs for the lock client.
    let mut locker = TestClient::connect(&mut server);
    let globals = lock_probe::SharedLockGlobals::default();
    locker
        .connection
        .display()
        .get_registry(&locker.queue.handle(), globals.clone());
    locker.sync(&mut server);
    let manager = globals.lock().unwrap().manager.clone().unwrap();
    let lock_log = lock_probe::LockLog::default();
    let _lock = manager.lock(&locker.queue.handle(), lock_log.clone());
    locker.sync(&mut server);
    assert!(server.session_locked());

    assert!(server.park_output(&second));
    assert!(server.park_output(&restored));
    assert_eq!(server.outputs().len(), 0);
    assert!(server.confirm_headless_session_lock());
    locker.sync(&mut server);
    assert!(server.session_locked());
    assert_eq!(lock_log.lock().unwrap().locked, 1);
    assert_eq!(lock_log.lock().unwrap().finished, 0);

    let unparked = server
        .unpark_output(
            &restored,
            &OutputDescription {
                name: "afar-nested-0".into(),
                ..OutputDescription::nested()
            },
        )
        .expect("internal head should unpark under session lock");
    locker.sync(&mut server);
    assert!(server.session_locked());
    assert_eq!(server.outputs().len(), 1);
    let restored_wl_output = globals.lock().unwrap().outputs.last().unwrap().clone();
    let lock_surface = locker.create_surface();
    let _lock_role = _lock.get_lock_surface(
        &lock_surface,
        &restored_wl_output,
        &locker.queue.handle(),
        lock_log.clone(),
    );
    locker.sync(&mut server);
    assert!(lock_log.lock().unwrap().configures > 0);
    let _ = unparked;
}
