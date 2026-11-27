use super::*;
use crate::{
    config::{FileSelection, reload::ReloadSource},
    control::Observations,
};
use afar_control::{Value, json};

fn read(
    observations: &mut Observations,
    server: &mut WaylandServer,
    policy: &DesktopPolicy,
    reload: &ReloadSource,
) -> Value {
    observations.sync(server, policy, reload).unwrap();
    observations.snapshot()
}

#[test]
fn snapshots_preserve_mapped_identity_order_parent_visibility_and_remapping() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    let empty = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(empty["revision"], "1");
    assert_eq!(empty["windows"], json!([]));
    assert_eq!(empty["outputs"], json!([]));
    assert!(empty["focused_output"].is_null());
    output(&mut server, (1200, 900), 1.5);
    let mut client = Client::new(&mut server);
    let parent = client.window(&mut server, (160, 120));
    let child = client.window(&mut server, (80, 60));
    child.top.set_parent(Some(&parent.top));
    child.top.set_title("Child".into());
    child.top.set_app_id("snapshot.test".into());
    client.sync(&mut server);
    policy.reconcile_windows(&mut server, true);
    server.place_window(&parent.id, (10, 20).into());
    server.place_window(&child.id, (30, 40).into());
    let before = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(before["revision"], "2");
    assert_eq!(
        before["outputs"][0],
        json!({"name":"afar-nested-0","x":0,"y":0,"pixel_width":1200,"pixel_height":900,"scale":1.5})
    );
    let parent_handle = before["windows"][0]["id"].clone();
    let child_handle = before["windows"][1]["id"].clone();
    assert_eq!(before["focused_window"], child_handle);
    assert_eq!(
        before["windows"][1],
        json!({
            "id":child_handle,"space":"s1","backend":"wayland","x11_window_id":null,"title":"Child","app_id":"snapshot.test",
            "parent":parent_handle,"geometry":{"x":30,"y":40,"width":80,"height":60},
            "mode":"normal","minimized":false,"minimized_requested":false,"pending":null,"app_menu":null,"output":"afar-nested-0","always_on_top":false
        })
    );
    assert_eq!(
        read(&mut observations, &mut server, &policy, &reload),
        before
    );
    assert!(server.set_window_minimized(&parent.id, true));
    let hidden = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(hidden["windows"][0]["id"], parent_handle);
    assert_eq!(hidden["windows"][1]["id"], child_handle);
    assert_eq!(hidden["windows"][0]["minimized_requested"], true);
    assert_eq!(hidden["windows"][1]["minimized"], true);
    assert_eq!(hidden["windows"][1]["minimized_requested"], false);
    assert!(server.set_window_minimized(&child.id, false));
    child.surface.attach(None, 0, 0);
    child.surface.commit();
    client.sync(&mut server);
    let unmapped = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(unmapped["windows"].as_array().unwrap().len(), 1);
    child.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &child.surface, (90, 70));
    policy.reconcile_windows(&mut server, true);
    let remapped = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(remapped["windows"][0]["id"], parent_handle);
    assert_ne!(remapped["windows"][1]["id"], child_handle);
    assert!(remapped["windows"][1]["parent"].is_null());
    child.top.destroy();
    child._xdg.destroy();
    child.surface.destroy();
    client.sync(&mut server);
    server.remove_output(&server.output_identity().unwrap());
    let removed = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(removed["windows"].as_array().unwrap().len(), 1);
    assert_eq!(removed["outputs"], json!([]));
    assert!(removed["focused_output"].is_null());
    assert!(removed["windows"][0]["output"].is_null());
}

#[test]
fn snapshots_separate_coalesced_intent_acknowledgement_and_committed_geometry() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (20, 30).into());
    assert!(server.resize_window(&window.id, (10, 5).into()));
    assert!(server.resize_window(&window.id, (20, 5).into()));
    let pending = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(
        pending["windows"][0]["geometry"],
        json!({"x":20,"y":30,"width":100,"height":80})
    );
    assert_eq!(
        pending["windows"][0]["pending"],
        json!({"mode":"normal","size":{"width":130,"height":90}})
    );
    client.sync(&mut server);
    assert_eq!(
        read(&mut observations, &mut server, &policy, &reload),
        pending,
        "ack alone changed committed state"
    );
    client.commit(&mut server, &window.surface, (110, 85));
    assert_eq!(
        read(&mut observations, &mut server, &policy, &reload)["windows"][0]["pending"],
        pending["windows"][0]["pending"]
    );
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (130, 90));
    assert!(
        read(&mut observations, &mut server, &policy, &reload)["windows"][0]["pending"].is_null()
    );
    assert!(server.change_window_mode(
        &window.id,
        afar_core::wayland::WindowModeAction::SetMaximized(true)
    ));
    client.sync(&mut server);
    assert!(server.change_window_mode(
        &window.id,
        afar_core::wayland::WindowModeAction::ToggleFullscreen
    ));
    let mode_pending = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(mode_pending["windows"][0]["mode"], "normal");
    assert_eq!(mode_pending["windows"][0]["geometry"]["width"], 130);
    assert_eq!(
        mode_pending["windows"][0]["pending"],
        json!({"mode":"fullscreen","size":{"width":800,"height":600}})
    );
    client.commit(&mut server, &window.surface, (800, 600));
    let maximized = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(maximized["windows"][0]["mode"], "maximized");
    assert_eq!(maximized["windows"][0]["pending"]["mode"], "fullscreen");
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (800, 600));
    let fullscreen = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(fullscreen["windows"][0]["mode"], "fullscreen");
    assert!(fullscreen["windows"][0]["pending"].is_null());
}

fn invoke(
    observations: &mut Observations,
    server: &mut WaylandServer,
    policy: &mut DesktopPolicy,
    reload: &ReloadSource,
    params: Value,
) -> afar_control::Reply {
    let processed = observations.begin(
        afar_control::Request {
            id: "test".into(),
            method: "command.execute".into(),
            params: params.as_object().unwrap().clone(),
        },
        server,
        policy,
        reload,
    )?;
    let crate::control::Processed::Mutation(result) = processed else {
        panic!("command returned a snapshot");
    };
    if server.take_placement_update() {
        policy.reconcile_windows(server, true);
    }
    policy.recover_windows(server);
    observations.sync(server, policy, reload).unwrap();
    observations.finish(result)
}

#[test]
fn commands_capture_mapping_lifetimes_publish_before_reply_and_reject_invalid_parameters() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let baseline = read(&mut observations, &mut server, &policy, &reload);
    let a_handle = baseline["windows"][0]["id"].clone();
    let b_handle = baseline["windows"][1]["id"].clone();
    let moved = invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.move","target":a_handle,"args":{"dx":i32::MAX,"dy":i32::MAX}}),
    )
    .unwrap();
    assert_eq!(moved["outcome"], "applied");
    let state = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(state["revision"], moved["revision"]);
    assert_eq!(state["focused_window"], b_handle);
    assert_eq!(
        state["windows"][0]["geometry"],
        json!({"x":700,"y":520,"width":100,"height":80})
    );
    let noop = invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.move","target":a_handle,"args":{"dx":0,"dy":0}}),
    )
    .unwrap();
    assert_eq!(noop["outcome"], "unchanged");
    assert_eq!(noop["revision"], moved["revision"]);
    for params in [
        json!({"action":"window.move","args":{"dx":2147483648_u64,"dy":0}}),
        json!({"action":"window.move","args":{"dx":1.0,"dy":0}}),
        json!({"action":"window.move","args":{"dx":1,"dy":0,"extra":true}}),
        json!({"action":"window.close","args":{"extra":true}}),
        json!({"action":"window.close","args":{},"extra":true}),
        json!({"action":"window.set_always_on_top","args":{"enabled":"true"}}),
        json!({"action":"window.toggle_always_on_top","args":{"enabled":true}}),
        json!({"action":"window.close","args":{},"target":null}),
        json!({"action":"window.close","args":{},"target":"w01"}),
        json!({"action":"window.close"}),
        json!({"action":"does.not.exist","args":{}}),
        json!({"action":"layout.join","args":{"direction":"up"}}),
        json!({"action":"layout.split","args":{"direction":"down"}}),
        json!({"action":"layout.toggle_full_width","args":{"extra":true}}),
        json!({"action":"layout.cycle_width","args":{"extra":true}}),
        json!({"action":"layout.center_column","args":{"extra":true}}),
        json!({"action":"layout.move","args":{"direction":"left","extra":true}}),
    ] {
        let error =
            invoke(&mut observations, &mut server, &mut policy, &reload, params).unwrap_err();
        assert_eq!(error.code, "invalid_params");
    }
    assert_eq!(
        read(&mut observations, &mut server, &policy, &reload),
        state
    );
    let accepted = invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.resize","target":a_handle,"args":{"dx":16,"dy":8}}),
    )
    .unwrap();
    assert_eq!(accepted["outcome"], "accepted");
    let pending = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(pending["revision"], accepted["revision"]);
    assert_eq!(pending["windows"][0]["geometry"]["width"], 100);
    assert_eq!(
        pending["windows"][0]["pending"]["size"],
        json!({"width":116,"height":88})
    );
    client.sync(&mut server);
    assert_eq!(
        read(&mut observations, &mut server, &policy, &reload),
        pending
    );
    // Focus changes cannot redirect the accepted resize from A to B.
    invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.focus","target":b_handle,"args":{}}),
    )
    .unwrap();
    client.commit(&mut server, &a.surface, (116, 88));
    assert_eq!(
        server.window(&a.id).unwrap().geometry().unwrap().size,
        (116, 88).into()
    );
    assert_eq!(
        server.window(&b.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
    a.surface.attach(None, 0, 0);
    a.surface.commit();
    client.sync(&mut server);
    a.surface.commit();
    client.sync(&mut server);
    client.commit(&mut server, &a.surface, (90, 70));
    policy.reconcile_windows(&mut server, true);
    let remapped = read(&mut observations, &mut server, &policy, &reload);
    assert!(
        remapped["windows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|window| window["id"] != a_handle)
    );
    assert_eq!(
        invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":"window.close","target":a_handle,"args":{}})
        )
        .unwrap_err()
        .code,
        "stale_target"
    );
    assert_eq!(
        invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":"window.close","target":"w184467440737095516160","args":{}})
        )
        .unwrap_err()
        .code,
        "stale_target"
    );
    assert_eq!(client.probe.closed, 0);
}

#[test]
fn control_navigation_minimization_and_mode_setters_share_committed_state_and_policy() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&a.id, (20, 30).into());
    server.place_window(&b.id, (300, 30).into());
    let baseline = read(&mut observations, &mut server, &policy, &reload);
    let b_handle = baseline["windows"][1]["id"].clone();
    server.set_keyboard_focus(None);
    assert_eq!(
        invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":"window.close","args":{}})
        )
        .unwrap_err()
        .code,
        "no_focused_window"
    );
    invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"focus.cycle","args":{"previous":false}}),
    )
    .unwrap();
    assert_eq!(server.keyboard_focus(), Some(&a.id));
    invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"focus.direction","args":{"direction":"right"}}),
    )
    .unwrap();
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    let minimized = invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.set_minimized","args":{"minimized":true}}),
    )
    .unwrap();
    assert_eq!(minimized["outcome"], "applied");
    assert!(server.window(&b.id).unwrap().is_minimized());
    invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.focus","target":b_handle,"args":{}}),
    )
    .unwrap();
    assert!(!server.window(&b.id).unwrap().is_minimized());
    let maximized = invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.set_mode","args":{"mode":"maximized"}}),
    )
    .unwrap();
    assert_eq!(maximized["outcome"], "accepted");
    let repeated = invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.set_mode","args":{"mode":"maximized"}}),
    )
    .unwrap();
    assert_eq!(repeated["outcome"], "unchanged");
    assert_eq!(repeated["revision"], maximized["revision"]);
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (800, 600));
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(
        invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":"window.move","args":{"dx":1,"dy":1}})
        )
        .unwrap_err()
        .code,
        "unsupported_operation"
    );
    for action in ["window.toggle_fullscreen", "window.toggle_fullscreen"] {
        invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":action,"args":{}}),
        )
        .unwrap();
        client.sync(&mut server);
        client.commit(&mut server, &b.surface, (800, 600));
    }
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Maximized);
    invoke(
        &mut observations,
        &mut server,
        &mut policy,
        &reload,
        json!({"action":"window.toggle_maximized","args":{}}),
    )
    .unwrap();
    client.sync(&mut server);
    client.commit(&mut server, &b.surface, (100, 80));
    assert_eq!(server.window(&b.id).unwrap().mode(), WindowMode::Normal);
    let before = read(&mut observations, &mut server, &policy, &reload);
    for _ in 0..2 {
        let close = invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":"window.close","target":b_handle,"args":{}}),
        )
        .unwrap();
        assert_eq!(close["outcome"], "accepted");
        assert_eq!(close["revision"], before["revision"]);
    }
    client.sync(&mut server);
    assert_eq!(client.probe.closed, 2);
}

#[test]
fn incremental_observations_track_metadata_and_user_motion_but_ignore_pixel_only_commits() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, afar_control::Publisher::new().unwrap());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let a = client.window(&mut server, (100, 80));
    let b = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&a.id, (20, 20).into());
    server.place_window(&b.id, (300, 200).into());
    let baseline = read(&mut observations, &mut server, &policy, &reload);
    client.commit(&mut server, &a.surface, (100, 80));
    assert_eq!(
        read(&mut observations, &mut server, &policy, &reload),
        baseline,
        "pixel-only commit published an empty revision"
    );
    a.top.set_title("Renamed".into());
    a.top.set_app_id("changed.metadata".into());
    client.sync(&mut server);
    let metadata = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(metadata["windows"][0]["title"], "Renamed");
    assert_eq!(metadata["windows"][0]["app_id"], "changed.metadata");
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    client.sync(&mut server);
    server.pointer_motion((40., 40.).into(), InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Pressed, InputTime::now());
    assert!(super::pointer::press(&mut server, &policy, 0x110));
    server.pointer_motion((60., 70.).into(), InputTime::now());
    let moving = read(&mut observations, &mut server, &policy, &reload);
    assert_eq!(moving["windows"][1]["id"], baseline["windows"][0]["id"]);
    assert_eq!(moving["windows"][1]["geometry"]["x"], 40);
    assert_eq!(moving["windows"][1]["geometry"]["y"], 50);
    assert_eq!(moving["windows"][0], baseline["windows"][1]);
    assert_eq!(
        invoke(
            &mut observations,
            &mut server,
            &mut policy,
            &reload,
            json!({"action":"window.move","args":{"dx":1,"dy":1}})
        )
        .unwrap_err()
        .code,
        "busy"
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    server.keyboard_key(Keycode::new(125 + 8), KeyState::Released, InputTime::now());
    client.sync(&mut server);
}

#[test]
fn deferred_configuration_completions_survive_supersession_and_activation_before_publication() {
    use crate::config::reload::{Event, ReloadSource};
    use afar_control::{Client as ControlClient, Endpoint, Source};
    use calloop::{Dispatcher, EventLoop};
    use std::{sync::mpsc, thread};
    struct Owner {
        server: WaylandServer,
        policy: DesktopPolicy,
        observations: Observations,
        reload: Dispatcher<'static, ReloadSource, Owner>,
    }
    fn sync(owner: &mut Owner) {
        let reload = owner.reload.clone();
        let reload = reload.as_source_ref();
        owner
            .observations
            .sync(&mut owner.server, &owner.policy, &reload)
            .unwrap();
    }
    fn until(
        loop_: &mut EventLoop<'static, Owner>,
        owner: &mut Owner,
        ready: impl Fn(&Owner) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(owner) {
            assert!(
                Instant::now() < deadline,
                "configuration subscription stalled"
            );
            loop_
                .dispatch(Some(Duration::from_millis(20)), owner)
                .unwrap();
            sync(owner);
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    std::fs::write(&path, crate::config::DEFAULT).unwrap();
    let endpoint = Endpoint::bind(Some(directory.path()), None).unwrap();
    let socket = endpoint.path().to_owned();
    let source = Source::new(endpoint).unwrap();
    let mut server = WaylandServer::new().unwrap();
    let observations = Observations::new(&mut server, source.publisher());
    let policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    let mut loop_ = EventLoop::<Owner>::try_new().unwrap();
    let reload = Dispatcher::new(
        ReloadSource::new(FileSelection::resolve(Some(path.clone())).unwrap()).unwrap(),
        |event: Event, validation, owner: &mut Owner| {
            owner.observations.configuration_event(
                event,
                validation,
                &mut owner.server,
                &mut owner.policy,
            )
        },
    );
    let mut owner = Owner {
        server,
        policy,
        observations,
        reload: reload.clone(),
    };
    owner.observations.configuration_requested(
        reload.as_source_ref().generation(),
        &owner.policy,
        None,
    );
    loop_.handle().register_dispatcher(reload).unwrap();
    loop_
        .handle()
        .insert_source(source, |incoming, _, owner| {
            let afar_control::Incoming {
                request,
                mut responder,
            } = incoming;
            let reply = (|| {
                if request.method == "events.subscribe" {
                    responder.subscribe()?;
                }
                let reload = owner.reload.clone();
                let reload = reload.as_source_ref();
                match owner.observations.begin(
                    request,
                    &mut owner.server,
                    &mut owner.policy,
                    &reload,
                )? {
                    crate::control::Processed::Snapshot(snapshot) => Ok(snapshot),
                    _ => panic!("unexpected mutation"),
                }
            })();
            responder.respond(reply)
        })
        .unwrap();
    until(&mut loop_, &mut owner, |owner| {
        !owner.reload.as_source_ref().preparing()
    });
    owner.server.set_input_active(false);
    sync(&mut owner);
    let (ready, receive) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut client = ControlClient::connect(&socket).unwrap();
        ready.send(client.subscribe().unwrap()).unwrap();
        let mut completions = Vec::new();
        let mut outputs = Vec::new();
        let mut resumed = false;
        while completions.len() < 3 {
            for change in client.next_event().unwrap().changes {
                match change["type"].as_str().unwrap() {
                    "configuration.finished" => completions.push(change),
                    "outputs.changed" => outputs.push(change["outputs"].clone()),
                    "session.changed" => {
                        resumed |= change["active"] == true && change["locked"] == false
                    }
                    _ => (),
                }
            }
        }
        done.send((completions, outputs, resumed)).unwrap();
    });
    until(&mut loop_, &mut owner, |_| receive.try_recv().is_ok());
    output(&mut owner.server, (800, 600), 1.);
    sync(&mut owner);
    owner
        .server
        .remove_output(&owner.server.output_identity().unwrap());
    sync(&mut owner);
    std::fs::write(&path, "keyboard { operation { fine-step 7; } }").unwrap();
    until(&mut loop_, &mut owner, |owner| {
        owner.policy.configuration_deferred() && !owner.reload.as_source_ref().preparing()
    });
    let first = owner.reload.as_source_ref().generation();
    std::fs::write(&path, "keyboard { operation { fine-step 8; } }").unwrap();
    until(&mut loop_, &mut owner, |owner| {
        owner.reload.as_source_ref().generation() > first
            && owner.policy.configuration_deferred()
            && !owner.reload.as_source_ref().preparing()
    });
    let second = owner.reload.as_source_ref().generation();
    owner.server.set_input_active(true);
    owner.policy.dispatch_shortcuts(&mut owner.server).unwrap();
    // Admit another reload before the owner's next observation boundary.
    let third = owner.reload.as_source_mut().reload();
    owner
        .observations
        .configuration_requested(third, &owner.policy, None);
    owner.policy.discard_pending_configuration();
    sync(&mut owner);
    until(&mut loop_, &mut owner, |_| worker.is_finished());
    let (completions, outputs, resumed) = finished.recv().unwrap();
    assert!(resumed);
    assert_eq!(
        outputs,
        [
            json!([{"name":"afar-nested-0","x":0,"y":0,"pixel_width":800,"pixel_height":600,"scale":1.0}]),
            json!([])
        ]
    );
    worker.join().unwrap();
    let actual: Vec<_> = completions
        .iter()
        .map(|event| {
            (
                event["candidate"].as_str().unwrap().parse::<u64>().unwrap(),
                event["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (first, "superseded"),
            (second, "applied"),
            (third, "unchanged")
        ]
    );
}

#[test]
fn shell_set_dock_targets_validates_schema_enforces_limits_and_retires_disconnected_peers() {
    let directory = tempfile::tempdir().unwrap();
    let reload = ReloadSource::new(
        FileSelection::resolve(Some(directory.path().join("config.kdl"))).unwrap(),
    )
    .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let publisher = afar_control::Publisher::new().unwrap();
    let mut observations = Observations::new(&mut server, publisher);
    let policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();

    let call = |obs: &Observations, srv: &mut WaylandServer, conn: u64, params: Value| {
        let req = afar_control::Request {
            id: "r1".into(),
            method: "shell.set_dock_targets".into(),
            params: params.as_object().unwrap().clone(),
        };
        match obs.shell_request(req, conn, srv) {
            crate::control::Processed::Shell(reply) => reply,
            _ => unreachable!(),
        }
    };

    assert_eq!(
        call(&observations, &mut server, 1, json!({}))
            .unwrap_err()
            .code,
        "no_output"
    );
    output(&mut server, (1280, 720), 1.0);
    assert_eq!(
        call(&observations, &mut server, 1, json!({"output": "missing"}))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        call(&observations, &mut server, 1, json!({"extra": true}))
            .unwrap_err()
            .code,
        "invalid_params"
    );
    assert_eq!(
        call(
            &observations,
            &mut server,
            1,
            json!({"windows": [{"id": "w0", "x": 0, "y": 0, "width": 10, "height": 10}]})
        )
        .unwrap_err()
        .code,
        "invalid_params"
    );
    assert_eq!(
        call(
            &observations,
            &mut server,
            1,
            json!({"apps": [{"app_id": "kitty", "x": 0, "y": 0, "width": 0, "height": 10}]})
        )
        .unwrap_err()
        .code,
        "invalid_params"
    );

    let too_many: Vec<Value> = (1..=257)
        .map(|i| json!({"id": format!("w{i}"), "x": 10, "y": 10, "width": 20, "height": 20}))
        .collect();
    assert_eq!(
        call(&observations, &mut server, 1, json!({"windows": too_many}))
            .unwrap_err()
            .code,
        "resource_limit"
    );

    let ok = call(
        &observations,
        &mut server,
        99,
        json!({
            "windows": [{"id": "w1", "x": 400, "y": 660, "width": 44, "height": 44}],
            "apps": [{"app_id": "kitty", "x": 460, "y": 660, "width": 44, "height": 44}]
        }),
    )
    .unwrap();
    assert_eq!(ok, json!({"applied": true}));

    // Connection 99 is not attached to `publisher`, so `sync` retires its targets automatically.
    observations.sync(&mut server, &policy, &reload).unwrap();
}
