use super::*;
use crate::{
    config::{FileSelection, reload::ReloadSource},
    control::Observations,
};
use afar_control::{
    Client as ControlClient, ClientError, DesktopEvent, Endpoint, Source, Value, json,
};
use calloop::{Dispatcher, EventLoop};
use std::{
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::PathBuf,
    thread,
};

mod configuration_api;
mod output_observations;

struct Owner {
    server: WaylandServer,
    policy: DesktopPolicy,
    observations: Observations,
    reload: Dispatcher<'static, ReloadSource, Owner>,
}

struct Harness {
    loop_: EventLoop<'static, Owner>,
    owner: Owner,
    socket: PathBuf,
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.kdl");
        std::fs::write(
            &path,
            crate::config::DEFAULT.replace("default \"scrolling\"", "default \"floating\""),
        )
        .unwrap();
        let endpoint = Endpoint::bind(Some(directory.path()), None).unwrap();
        let socket = endpoint.path().to_owned();
        let source = Source::new(endpoint).unwrap();
        let mut server = WaylandServer::new().unwrap();
        let observations = Observations::new(&mut server, source.publisher());
        let policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
        let loop_ = EventLoop::<Owner>::try_new().unwrap();
        let reload = Dispatcher::new(
            ReloadSource::new(FileSelection::resolve(Some(path.clone())).unwrap()).unwrap(),
            |event, validation, owner: &mut Owner| {
                owner.observations.configuration_event(
                    event,
                    validation,
                    &mut owner.server,
                    &mut owner.policy,
                )
            },
        );
        loop_.handle().register_dispatcher(reload.clone()).unwrap();
        let mut owner = Owner {
            server,
            policy,
            observations,
            reload,
        };
        owner.observations.configuration_requested(
            owner.reload.as_source_ref().generation(),
            &owner.policy,
            None,
        );
        loop_
            .handle()
            .insert_source(source, |incoming, _, owner| {
                let afar_control::Incoming {
                    request,
                    mut responder,
                } = incoming;
                if matches!(
                    request.method.as_str(),
                    "config.check" | "config.reload" | "config.apply" | "config.get"
                ) {
                    let reload = owner.reload.clone();
                    return owner.observations.configuration_request(
                        request,
                        responder,
                        &mut owner.server,
                        &mut owner.policy,
                        &mut reload.as_source_mut(),
                    );
                }
                let reply = (|| {
                    if request.method == "events.subscribe" {
                        responder.subscribe()?;
                    }
                    let reload = owner.reload.clone();
                    match owner.observations.begin(
                        request,
                        &mut owner.server,
                        &mut owner.policy,
                        &reload.as_source_ref(),
                    )? {
                        crate::control::Processed::Snapshot(snapshot) => Ok(snapshot),
                        crate::control::Processed::OutputScale(reply) => {
                            owner.policy.reconcile_windows(&mut owner.server, true);
                            owner
                                .observations
                                .sync(&mut owner.server, &owner.policy, &reload.as_source_ref())
                                .unwrap();
                            reply
                        }
                        crate::control::Processed::Mutation(result) => {
                            owner
                                .observations
                                .sync(&mut owner.server, &owner.policy, &reload.as_source_ref())
                                .unwrap();
                            owner.observations.finish(result)
                        }
                        _ => panic!("unexpected application launch"),
                    }
                })();
                responder.respond(reply)
            })
            .unwrap();
        let mut harness = Self {
            loop_,
            owner,
            socket,
            path,
            _directory: directory,
        };
        harness.until(|owner| !owner.reload.as_source_ref().preparing());
        harness
    }

    fn sync(&mut self) {
        let reload = self.owner.reload.clone();
        self.owner
            .observations
            .sync(
                &mut self.owner.server,
                &self.owner.policy,
                &reload.as_source_ref(),
            )
            .unwrap();
    }

    fn until(&mut self, ready: impl Fn(&Owner) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(&self.owner) {
            assert!(Instant::now() < deadline, "configuration control stalled");
            self.loop_
                .dispatch(Duration::from_millis(10), &mut self.owner)
                .unwrap();
            self.sync();
        }
    }

    fn run<T: Send + 'static>(&mut self, run: impl FnOnce(PathBuf) -> T + Send + 'static) -> T {
        let socket = self.socket.clone();
        let worker = thread::spawn(move || run(socket));
        self.until(|_| worker.is_finished());
        worker.join().unwrap()
    }

    fn writer(&self, contents: &str) -> File {
        let mut writer = File::options()
            .write(true)
            .truncate(true)
            .open(&self.path)
            .unwrap();
        writer.write_all(contents.as_bytes()).unwrap();
        writer
            .write_all(b"\nlayout { default \"floating\"; }\n")
            .unwrap();
        // Explicit reload reads the selected file while no completed save is queued.
        writer
    }
}

fn reload(client: &mut ControlClient) -> (Result<Value, ClientError>, Vec<Value>) {
    let mut changes = Vec::new();
    let reply = client.call_with_events("config.reload", json!({}), |event| {
        changes.extend(event.changes);
        Ok(())
    });
    (reply, changes)
}

#[test]
fn reloads_publish_before_replies_and_preserve_active_settings_on_rejection_and_disconnect() {
    let mut harness = Harness::new();
    let mut writer = harness.writer("keyboard { operation { fine-step 7; } }");
    let (mut client, applied, changes) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client.subscribe().unwrap();
        let (reply, changes) = reload(&mut client);
        (client, reply.unwrap(), changes)
    });
    assert_eq!(applied["outcome"], "applied");
    assert!(
        changes
            .iter()
            .any(|change| change["type"] == "configuration.finished"
                && change["candidate"] == applied["candidate"]
                && change["outcome"] == "applied")
    );
    let configuration = changes
        .iter()
        .rev()
        .find(|change| change["type"] == "configuration.changed")
        .unwrap();
    assert_eq!(
        configuration["configuration"]["revision"],
        applied["configuration_revision"]
    );
    assert!(configuration["configuration"]["pending"].is_null());
    let (returned, unchanged) = harness.run(move |_| {
        let reply = reload(&mut client).0.unwrap();
        (client, reply)
    });
    client = returned;
    assert_eq!(unchanged["outcome"], "unchanged");
    assert_eq!(
        unchanged["configuration_revision"],
        applied["configuration_revision"]
    );
    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer.write_all(b"pointer { edge-threshold -1; }").unwrap();
    harness.run(move |_| {
        let (error, changes) = reload(&mut client);
        assert!(matches!(error, Err(ClientError::Server(error)) if error.code == "invalid_config" && error.data.as_ref().unwrap()["line"].as_u64().unwrap() > 0));
        assert!(changes.iter().any(|change|change["type"] == "configuration.finished" && change["outcome"] == "rejected" && change["error"]["code"] == "invalid_config"));
    });
    assert_eq!(
        harness.owner.policy.configuration_revision().to_string(),
        applied["configuration_revision"]
    );

    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer
        .write_all(b"keyboard { operation { fine-step 9; } }\nlayout { default \"floating\"; }")
        .unwrap();
    let mut peer = BufReader::new(UnixStream::connect(&harness.socket).unwrap());
    peer.get_mut()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    peer.get_mut().write_all(b"{\"v\":1,\"id\":\"reload\",\"method\":\"config.reload\",\"params\":{}}\n{\"v\":1,\"id\":\"state\",\"method\":\"state.get\",\"params\":{}}\n").unwrap();
    let previous = harness.owner.reload.as_source_ref().generation();
    harness.until(|owner| owner.reload.as_source_ref().generation() > previous);
    let mut line = String::new();
    peer.read_line(&mut line).unwrap();
    let pending: Value = line.parse().unwrap();
    assert_eq!(pending["id"], "state");
    assert_eq!(
        pending["result"]["configuration"]["pending"]["phase"],
        "preparing"
    );
    drop(peer);
    harness.until(|owner| !owner.reload.as_source_ref().preparing());
    assert_eq!(
        harness.owner.policy.configuration_revision(),
        applied["configuration_revision"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            + 1
    );
    let before_removal = harness.owner.reload.as_source_ref().generation();
    drop(writer);
    std::fs::remove_file(&harness.path).unwrap();
    harness.until(|owner| {
        owner.reload.as_source_ref().generation() > before_removal
            && !owner.reload.as_source_ref().preparing()
    });
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert!(matches!(client.call("config.reload", json!({})), Err(ClientError::Server(error)) if error.code == "invalid_config"));
    });
}

#[test]
fn deferred_reload_is_final_and_supersession_preserves_the_current_keyboard_operation() {
    use super::switching::tap;
    let mut harness = Harness::new();
    let owner = &mut harness.owner;
    output(&mut owner.server, (800, 600), 1.);
    let mut wayland = Client::new(&mut owner.server);
    let window = wayland.window(&mut owner.server, (100, 80));
    owner.policy.reconcile_windows(&mut owner.server, true);
    owner.server.place_window(&window.id, (100, 100).into());
    assert!(owner.server.begin_keyboard_window_interaction(
        &window.id,
        afar_core::wayland::KeyboardWindowOperation::Move
    ));
    let mut writer = harness.writer("keyboard { operation { fine-step 7; } }");
    let (mut client, first) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client.subscribe().unwrap();
        let (reply, changes) = reload(&mut client);
        let reply = reply.unwrap();
        assert_eq!(reply["outcome"], "deferred");
        assert!(
            changes
                .iter()
                .any(|change| change["configuration"]["pending"]["phase"] == "deferred")
        );
        assert!(
            !changes
                .iter()
                .any(|change| change["type"] == "configuration.finished")
        );
        (client, reply)
    });
    let owner = &mut harness.owner;
    chord(&mut owner.server, &mut owner.policy, &[29, 106]);
    assert_eq!(
        owner.server.window(&window.id).unwrap().location(),
        Some((101, 100).into())
    );
    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer
        .write_all(b"keyboard { operation { fine-step 8; } }\nlayout { default \"floating\"; }")
        .unwrap();
    let (returned, second) = harness.run(move |_| {
        let (reply, changes) = reload(&mut client);
        let reply = reply.unwrap();
        assert_eq!(reply["outcome"], "deferred");
        assert!(
            changes
                .iter()
                .any(|change| change["type"] == "configuration.finished"
                    && change["candidate"] == first["candidate"]
                    && change["outcome"] == "superseded")
        );
        (client, reply)
    });
    client = returned;
    let owner = &mut harness.owner;
    tap(&mut owner.server, &mut owner.policy, 28);
    harness.sync();
    harness.run(move |_| {
        let event: DesktopEvent = client.next_event().unwrap();
        assert!(
            event
                .changes
                .iter()
                .any(|change| change["type"] == "configuration.finished"
                    && change["candidate"] == second["candidate"]
                    && change["outcome"] == "applied")
        );
        // An ordinary request receives only queued events and its own reply.
        client
            .call_with_events("state.get", json!({}), |_| Ok(()))
            .unwrap();
    });
    let owner = &mut harness.owner;
    assert!(owner.server.begin_keyboard_window_interaction(
        &window.id,
        afar_core::wayland::KeyboardWindowOperation::Move
    ));
    chord(&mut owner.server, &mut owner.policy, &[29, 106]);
    assert_eq!(
        owner.server.window(&window.id).unwrap().location(),
        Some((109, 100).into())
    );
    tap(&mut owner.server, &mut owner.policy, 28);
    wayland.sync(&mut owner.server);
    drop(writer);
}

#[test]
fn pipelined_reload_supersession_publishes_its_completion_before_the_old_reply() {
    let mut harness = Harness::new();
    let _writer = harness.writer("keyboard { operation { fine-step 7; } }");
    let mut peer = BufReader::new(UnixStream::connect(&harness.socket).unwrap());
    peer.get_mut()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let frames: String = [
        ("subscribe", "events.subscribe"),
        ("first", "config.reload"),
        ("second", "config.reload"),
        ("state", "state.get"),
    ]
    .into_iter()
    .map(|(id, method)| format!("{}\n", json!({"v":1,"id":id,"method":method,"params":{}})))
    .collect();
    peer.get_mut().write_all(frames.as_bytes()).unwrap();
    let before = harness.owner.reload.as_source_ref().generation();
    harness.until(|owner| owner.reload.as_source_ref().generation() >= before + 2);
    let mut superseded_event = false;
    let mut superseded_reply = false;
    loop {
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        let frame: Value = line.parse().unwrap();
        if frame["event"] == "desktop.changed" {
            superseded_event |= frame["data"]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|change| {
                    change["type"] == "configuration.finished" && change["outcome"] == "superseded"
                });
        }
        if frame["id"] == "first" {
            assert!(superseded_event);
            assert_eq!(frame["error"]["code"], "superseded");
            superseded_reply = true;
        }
        if frame["id"] == "state" {
            break;
        }
    }
    assert!(superseded_reply);
    harness.run(move |_| {
        let mut applied = false;
        loop {
            let mut line = String::new();
            peer.read_line(&mut line).unwrap();
            let frame: Value = line.parse().unwrap();
            if frame["event"] == "desktop.changed" {
                applied |= frame["data"]["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|change| {
                        change["type"] == "configuration.finished" && change["outcome"] == "applied"
                    });
            }
            if frame["id"] == "second" {
                assert!(applied);
                assert_eq!(frame["result"]["outcome"], "applied");
                break;
            }
        }
    });
}

#[test]
fn saved_animation_settings_retime_live_windows_and_invalid_speed_preserves_the_active_config() {
    let mut harness = Harness::new();
    let owner = &mut harness.owner;
    output(&mut owner.server, (800, 600), 1.);
    let mut client = Client::new(&mut owner.server);
    let window = client.window(&mut owner.server, (100, 80));
    owner.policy.reconcile_windows(&mut owner.server, true);
    owner.server.place_window(&window.id, (100, 100).into());
    owner.server.enable_motion();
    let revision = owner.policy.configuration_revision();
    drop(harness.writer("animations { speed 0.1; }"));
    harness.until(|owner| owner.policy.configuration_revision() > revision);
    let owner = &mut harness.owner;
    owner.server.place_window(&window.id, (400, 100).into());
    assert!(
        owner
            .server
            .advance_motion(Instant::now() + Duration::from_millis(60))
    );
    let shown = owner
        .server
        .window(&window.id)
        .unwrap()
        .displayed_location()
        .unwrap()
        .x;
    assert!(
        shown > 100. && shown < 150.,
        "saved speed was not applied to new motion"
    );
    let revision = owner.policy.configuration_revision();
    let generation = owner.reload.as_source_ref().generation();
    drop(harness.writer("animations { speed 0; }\nkeyboard { operation { step 99; } }"));
    harness.until(|owner| {
        !owner.reload.as_source_ref().preparing()
            && owner.reload.as_source_ref().generation() > generation
    });
    assert_eq!(harness.owner.policy.configuration_revision(), revision);
    assert_eq!(harness.owner.policy.settings.borrow().steps.normal, 16);
    drop(harness.writer("animations { enabled #false; speed 2; }"));
    harness.until(|owner| owner.policy.configuration_revision() > revision);
    assert_eq!(
        harness
            .owner
            .server
            .window(&window.id)
            .unwrap()
            .displayed_location(),
        Some((400., 100.).into())
    );
    assert!(
        !harness
            .owner
            .server
            .advance_motion(Instant::now() + Duration::from_secs(10))
    );
    let revision = harness.owner.policy.configuration_revision();
    drop(harness.writer("animations { enabled #true; speed 10; }"));
    harness.until(|owner| owner.policy.configuration_revision() > revision);
    assert!(
        !harness
            .owner
            .server
            .advance_motion(Instant::now() + Duration::from_secs(10))
    );
}

#[test]
fn scale_ipc_and_reload_share_output_state_and_preserve_only_unchanged_overrides() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (1200, 900), 1.25);
    let mut writer = harness.writer("output-defaults { scale 1.5; }");
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert_eq!(
            client.call("config.check", json!({})).unwrap()["valid"],
            true
        );
        assert_eq!(reload(&mut client).0.unwrap()["outcome"], "applied");
        let reply = client.call("output.set_scale", json!({"name":"afar-nested-0","scale":1.999})).unwrap();
        assert_eq!(reply, json!({"name":"afar-nested-0","scale":2.}));
        let snapshot = client.call("state.get", json!({})).unwrap();
        assert_eq!(snapshot["outputs"][0]["scale"], 2.);
        for (params, code) in [
            (json!({"name":"unknown","scale":1.}), "not_found"),
            (json!({"name":"afar-nested-0","scale":0.}), "invalid_params"),
            (json!({"name":"afar-nested-0","scale":0.001}), "invalid_params"),
            (json!({"name":"afar-nested-0","scale":1000.}), "invalid_params"),
            (json!({"name":"afar-nested-0","scale":"1.5"}), "invalid_params"),
            (json!({"name":"afar-nested-0","scale":1.5,"target":"focused"}), "invalid_params"),
        ] {
            assert!(matches!(client.call("output.set_scale", params), Err(ClientError::Server(error)) if error.code == code));
        }
    });
    // A host scale notification changes the natural fallback, never the runtime override.
    output(&mut harness.owner.server, (1200, 900), 1.75);
    for (contents, expected) in [
        (
            "output-defaults { scale 1.75; }\noutput \"afar-nested-0\" { scale 1.5; }",
            2.,
        ),
        ("output-defaults { scale 1.25; }", 1.25),
        ("", 1.75),
    ] {
        writer.set_len(0).unwrap();
        writer.seek(SeekFrom::Start(0)).unwrap();
        write!(writer, "{contents}\nlayout {{ default \"floating\"; }}\n").unwrap();
        harness.run(|socket| {
            let mut client = ControlClient::connect(&socket).unwrap();
            assert_eq!(reload(&mut client).0.unwrap()["outcome"], "applied");
        });
        assert_eq!(
            harness.owner.server.output_configuration().unwrap().scale,
            expected
        );
    }
    // Output removal retires the override, even if the next output has the same name.
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call(
                "output.set_scale",
                json!({"name":"afar-nested-0","scale":2.}),
            )
            .unwrap();
    });
    harness
        .owner
        .server
        .remove_output(&harness.owner.server.output_identity().unwrap());
    output(&mut harness.owner.server, (1200, 900), 1.);
    harness
        .owner
        .policy
        .configure_outputs(&mut harness.owner.server)
        .unwrap();
    assert_eq!(
        harness.owner.server.output_configuration().unwrap().scale,
        1.
    );
}

#[test]
fn invalid_scale_reload_is_atomic_and_deferred_validation_reports_the_selected_path() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (1200, 900), 1.);
    let revision = harness.owner.policy.configuration_revision();
    let mut writer =
        harness.writer("output-defaults { scale 1000; }\nkeyboard { operation { fine-step 7; } }");
    let path = harness.path.clone();
    harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        let (reply, _) = reload(&mut client);
        let Err(ClientError::Server(error)) = reply else {
            panic!("invalid output scale accepted")
        };
        assert_eq!(error.code, "invalid_config");
        assert_eq!(
            error.data.unwrap(),
            json!({"path":path,"line":1,"column":1})
        );
    });
    assert_eq!(harness.owner.policy.configuration_revision(), revision);
    assert_eq!(harness.owner.policy.settings.borrow().steps.fine, 1);
    assert_eq!(
        harness.owner.server.output_configuration().unwrap().scale,
        1.
    );
    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer
        .write_all(b"output \"afar-nested-0\" { scale 2; }\nlayout { default \"floating\"; }")
        .unwrap();
    harness.owner.server.set_input_active(false);
    let (mut client, candidate) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client.subscribe().unwrap();
        let denied = client.call_with_events(
            "output.set_scale",
            json!({"name":"afar-nested-0","scale":1.5}),
            |_| Ok(()),
        );
        assert!(
            matches!(&denied, Err(ClientError::Server(error)) if error.code == "inactive"),
            "{denied:?}"
        );
        let reply = reload(&mut client).0.unwrap();
        assert_eq!(reply["outcome"], "deferred");
        (client, reply["candidate"].clone())
    });
    // The candidate was valid when read; the output shrinks before it can apply.
    output(&mut harness.owner.server, (1, 1), 1.);
    harness.owner.server.set_input_active(true);
    harness
        .owner
        .policy
        .dispatch_shortcuts(&mut harness.owner.server)
        .unwrap();
    harness
        .owner
        .policy
        .reconcile_windows(&mut harness.owner.server, true);
    harness.sync();
    harness.run(move |_| {
        let mut changes = Vec::new();
        client
            .call_with_events("state.get", json!({}), |event| {
                changes.extend(event.changes);
                Ok(())
            })
            .unwrap();
        assert!(
            changes
                .iter()
                .any(|change| change["type"] == "configuration.finished"
                    && change["candidate"] == candidate
                    && change["outcome"] == "rejected"
                    && change["error"]["code"] == "invalid_config")
        );
    });
    assert_eq!(harness.owner.policy.configuration_revision(), revision);
    assert_eq!(
        harness.owner.server.output_configuration().unwrap().scale,
        1.
    );
}

#[test]
fn scale_ipc_is_blocked_by_a_real_wayland_session_lock() {
    let mut harness = Harness::new();
    harness.owner.server.enable_session_lock();
    output(&mut harness.owner.server, (800, 600), 1.);
    let mut wayland = Client::new(&mut harness.owner.server);
    let global = super::spawn::LockGlobal::default();
    let _registry = wayland
        .connection
        .display()
        .get_registry(&wayland.queue.handle(), global.clone());
    wayland.sync(&mut harness.owner.server);
    let _lock = global
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .lock(&wayland.queue.handle(), ());
    wayland.sync(&mut harness.owner.server);
    assert!(harness.owner.server.session_locked());
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert!(matches!(client.call("output.set_scale", json!({"name":"afar-nested-0","scale":1.5})), Err(ClientError::Server(error)) if error.code == "locked"));
    });
    assert_eq!(
        harness.owner.server.output_configuration().unwrap().scale,
        1.
    );
}

#[test]
fn keyboard_reload_rejects_bad_xkb_atomically_and_waits_for_a_held_modifier() {
    let mut harness = Harness::new();
    let original = harness.owner.server.physical_keyboard_keymap().id();
    let revision = harness.owner.policy.configuration_revision();
    let mut writer = harness.writer(
        r#"keyboard { xkb { layout "afar-layout-does-not-exist"; } operation { fine-step 7; } }"#,
    );
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        for method in ["config.check", "config.reload"] {
            assert!(matches!(client.call(method, json!({})), Err(ClientError::Server(error)) if error.code == "invalid_config" && error.data.as_ref().unwrap()["line"].as_u64().unwrap() > 0));
        }
    });
    assert_eq!(harness.owner.policy.configuration_revision(), revision);
    assert_eq!(harness.owner.policy.settings.borrow().steps.fine, 1);
    assert_eq!(
        harness.owner.server.physical_keyboard_keymap().id(),
        original
    );
    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer
        .write_all(
            br#"keyboard {
        xkb { rules "evdev"; model "pc105"; layout "us"; variant "dvorak"; options ""; }
        operation { fine-step 9; }
    }
    layout { default "floating"; }
    "#,
        )
        .unwrap();
    super::switching::key(
        &mut harness.owner.server,
        &mut harness.owner.policy,
        42,
        KeyState::Pressed,
    );
    let (mut client, candidate) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client.subscribe().unwrap();
        let reply = reload(&mut client).0.unwrap();
        assert_eq!(reply["outcome"], "deferred");
        (client, reply["candidate"].clone())
    });
    assert_eq!(
        harness.owner.server.physical_keyboard_keymap().id(),
        original
    );
    assert_eq!(harness.owner.policy.settings.borrow().steps.fine, 1);
    super::switching::key(
        &mut harness.owner.server,
        &mut harness.owner.policy,
        42,
        KeyState::Released,
    );
    harness.sync();
    harness.run(move |_| {
        let mut changes = Vec::new();
        client
            .call_with_events("state.get", json!({}), |event| {
                changes.extend(event.changes);
                Ok(())
            })
            .unwrap();
        assert!(
            changes
                .iter()
                .any(|change| change["type"] == "configuration.finished"
                    && change["candidate"] == candidate
                    && change["outcome"] == "applied")
        );
    });
    assert_ne!(
        harness.owner.server.physical_keyboard_keymap().id(),
        original
    );
    assert_eq!(harness.owner.policy.settings.borrow().steps.fine, 9);
    assert!(!harness.owner.policy.configuration_deferred());
}

#[test]
fn input_configuration_reload_is_atomic_deferred_by_pointer_holds_and_retained_without_devices() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (800, 600), 1.);
    let mut wayland = Client::new(&mut harness.owner.server);
    let window = wayland.window(&mut harness.owner.server, (100, 80));
    harness
        .owner
        .policy
        .reconcile_windows(&mut harness.owner.server, true);
    harness
        .owner
        .server
        .place_window(&window.id, (100, 100).into());
    harness
        .owner
        .server
        .pointer_motion((110., 110.).into(), InputTime::now());
    harness
        .owner
        .server
        .pointer_button(272, ButtonState::Pressed, InputTime::now());
    assert!(harness.owner.server.pointer_grabbed());
    let mut writer = harness.writer(
        r#"input {
        mouse { left-handed #true; }
        touchpad { natural-scroll #true; }
        device "Afar isolated touchpad" { tap #false; }
    }"#,
    );
    let (mut client, candidate) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client.subscribe().unwrap();
        let reply = reload(&mut client).0.unwrap();
        assert_eq!(reply["outcome"], "deferred");
        (client, reply["candidate"].clone())
    });
    assert_eq!(
        harness.owner.policy.input_configuration().mouse.left_handed,
        None
    );
    harness
        .owner
        .server
        .pointer_button(272, ButtonState::Released, InputTime::now());
    harness
        .owner
        .policy
        .dispatch_shortcuts(&mut harness.owner.server)
        .unwrap();
    harness.sync();
    let active = harness.owner.policy.input_configuration();
    assert_eq!(active.mouse.left_handed, Some(true));
    assert_eq!(active.touchpad.natural_scroll, Some(true));
    assert_eq!(active.devices["Afar isolated touchpad"].tap, Some(false));
    let revision = harness.owner.policy.configuration_revision();
    writer.set_len(0).unwrap();
    writer.seek(SeekFrom::Start(0)).unwrap();
    writer
        .write_all(b"input { mouse { accel-speed 2; } }\nkeyboard { operation { fine-step 9; } }")
        .unwrap();
    harness.run(move |_| {
        let mut changes = Vec::new();
        client
            .call_with_events("config.reload", json!({}), |event| {
                changes.extend(event.changes);
                Ok(())
            })
            .unwrap_err();
        assert!(
            changes
                .iter()
                .any(|change| change["type"] == "configuration.finished"
                    && change["candidate"] == candidate
                    && change["outcome"] == "applied")
        );
    });
    assert_eq!(harness.owner.policy.configuration_revision(), revision);
    assert_eq!(harness.owner.policy.settings.borrow().steps.fine, 1);
    assert_eq!(harness.owner.policy.input_configuration(), active);
}
