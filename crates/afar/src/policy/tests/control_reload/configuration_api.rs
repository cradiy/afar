use super::*;
use std::path::Path;

fn apply(harness: &mut Harness, source: &str, persist: bool) -> Value {
    let source = source.to_owned();
    harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call("config.apply", json!({"kdl":source,"persist":persist}))
            .unwrap()
    })
}

fn get(harness: &mut Harness, source: &str) -> Value {
    let source = source.to_owned();
    harness.run(move |socket| {
        ControlClient::connect(&socket)
            .unwrap()
            .call("config.get", json!({"source":source}))
            .unwrap()
    })
}

fn settings(reply: &Value) -> Settings {
    Settings::parse(Path::new("config.kdl"), reply["kdl"].as_str().unwrap()).unwrap()
}

#[test]
fn runtime_configuration_is_readable_without_writing_and_reload_replaces_it() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (1200, 900), 1.25);
    let saved = std::fs::read_to_string(&harness.path).unwrap();
    let reply = apply(
        &mut harness,
        "// session only\nkeyboard { operation { fine-step 7; } }\nanimations { speed 0.5; }",
        false,
    );
    assert_eq!(reply["outcome"], "applied");
    assert_eq!(std::fs::read_to_string(&harness.path).unwrap(), saved);
    assert_eq!(get(&mut harness, "file")["kdl"], saved);
    let runtime = get(&mut harness, "runtime");
    assert_eq!(
        runtime["configuration_revision"],
        reply["configuration_revision"]
    );
    let current = settings(&runtime);
    assert_eq!(current.steps.fine, 7);
    assert_eq!(current.animations.speed(), 0.5);
    assert_eq!(
        current
            .configured_output("afar-nested-0")
            .scale
            .unwrap()
            .value(),
        1.25
    );
    assert_eq!(
        current.layout.selected,
        crate::config::LayoutKind::Scrolling
    );
    apply(&mut harness, runtime["kdl"].as_str().unwrap(), false);
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call(
                "output.set_scale",
                json!({"name":"afar-nested-0","scale":1.5}),
            )
            .unwrap();
    });
    assert_eq!(
        settings(&get(&mut harness, "runtime"))
            .configured_output("afar-nested-0")
            .scale
            .unwrap()
            .value(),
        1.5
    );
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert_eq!(
            client.call("config.reload", json!({})).unwrap()["outcome"],
            "applied"
        );
    });
    assert_eq!(settings(&get(&mut harness, "runtime")).steps.fine, 1);
    let restarted = FileSelection::resolve(Some(harness.path.clone()))
        .unwrap()
        .load_required()
        .unwrap();
    assert_eq!(restarted.steps.fine, 1);
    assert_eq!(
        restarted.layout.selected,
        crate::config::LayoutKind::Floating
    );
}

#[test]
fn persistent_saves_preserve_the_document_permissions_and_file_watching() {
    use std::os::unix::fs::PermissionsExt;
    let mut harness = Harness::new();
    std::fs::set_permissions(&harness.path, std::fs::Permissions::from_mode(0o640)).unwrap();
    apply(
        &mut harness,
        "keyboard { operation { fine-step 7; } }",
        false,
    );
    let document = "// saved literally\npointer { edge-threshold 15; }\nspawn-at-startup \"test-application\"\n";
    let result = apply(&mut harness, document, true);
    assert_eq!(result["outcome"], "applied");
    assert_eq!(get(&mut harness, "file")["kdl"], document);
    let runtime = get(&mut harness, "runtime");
    assert_eq!(runtime["kdl"], document);
    assert_eq!(settings(&runtime).steps.fine, 1);
    assert_eq!(settings(&runtime).pointer.edge_threshold, 15);
    assert!(harness.owner.policy.take_spawn().is_none());
    assert_eq!(
        std::fs::metadata(&harness.path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o640
    );
    let restarted = FileSelection::resolve(Some(harness.path.clone()))
        .unwrap()
        .load_required()
        .unwrap();
    assert_eq!(restarted.pointer.edge_threshold, 15);
    assert_eq!(restarted.steps.fine, 1);
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert_eq!(
            client.call("config.reload", json!({})).unwrap()["outcome"],
            "unchanged"
        );
    });
    assert_eq!(
        harness.owner.policy.configuration_revision().to_string(),
        result["configuration_revision"]
    );
    // A save must restore file watching, including after an unchanged reload.
    std::fs::write(&harness.path, "keyboard { operation { fine-step 8; } }").unwrap();
    harness.until(|owner| owner.policy.shortcut_settings().borrow().steps.fine == 8);
    assert_eq!(settings(&get(&mut harness, "runtime")).steps.fine, 8);
}

#[test]
fn rejected_documents_and_failed_writes_preserve_the_active_configuration() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (1200, 900), 1.);
    apply(
        &mut harness,
        "keyboard { operation { fine-step 7; } }",
        false,
    );
    let before = get(&mut harness, "runtime");
    let saved = std::fs::read_to_string(&harness.path).unwrap();
    for source in ["keyboard {", "output \"afar-nested-0\" { scale 1000; }"] {
        let source = source.to_owned();
        harness.run(move |socket| {
            let mut client = ControlClient::connect(&socket).unwrap();
            for persist in [false, true] {
                assert!(matches!(client.call("config.apply", json!({"kdl":source,"persist":persist})), Err(ClientError::Server(error)) if error.code == "invalid_config"));
            }
        });
        assert_eq!(std::fs::read_to_string(&harness.path).unwrap(), saved);
        assert_eq!(get(&mut harness, "runtime"), before);
    }
    let generation = harness.owner.reload.as_source_ref().generation();
    std::fs::write(&harness.path, "keyboard {").unwrap();
    harness.until(|owner| {
        owner.reload.as_source_ref().generation() > generation
            && !owner.reload.as_source_ref().preparing()
    });
    assert_eq!(get(&mut harness, "file")["kdl"], "keyboard {");
    assert_eq!(get(&mut harness, "runtime"), before);
    let generation = harness.owner.reload.as_source_ref().generation();
    std::fs::remove_file(&harness.path).unwrap();
    std::fs::create_dir(&harness.path).unwrap();
    harness.until(|owner| {
        owner.reload.as_source_ref().generation() > generation
            && !owner.reload.as_source_ref().preparing()
    });
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert!(matches!(client.call("config.apply", json!({"kdl":"","persist":true})), Err(ClientError::Server(error)) if error.code == "invalid_config"));
    });
    assert!(harness.path.is_dir());
    assert_eq!(get(&mut harness, "runtime"), before);
    assert_eq!(
        std::fs::read_dir(harness.path.parent().unwrap())
            .unwrap()
            .filter(|entry| entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".afar-"))
            .count(),
        0
    );
}

#[test]
fn deferred_reads_exclude_pending_settings_and_saving_creates_a_missing_file() {
    let mut harness = Harness::new();
    harness.owner.server.set_input_active(false);
    let original = get(&mut harness, "runtime");
    let source = "keyboard { operation { fine-step 9; } }";
    let result = apply(&mut harness, source, false);
    assert_eq!(result["outcome"], "deferred");
    assert_eq!(get(&mut harness, "runtime"), original);
    harness.owner.server.set_input_active(true);
    harness
        .owner
        .policy
        .dispatch_shortcuts(&mut harness.owner.server)
        .unwrap();
    harness.sync();
    assert_eq!(settings(&get(&mut harness, "runtime")).steps.fine, 9);
    let generation = harness.owner.reload.as_source_ref().generation();
    std::fs::remove_file(&harness.path).unwrap();
    harness.until(|owner| {
        owner.reload.as_source_ref().generation() > generation
            && !owner.reload.as_source_ref().preparing()
    });
    let result = apply(&mut harness, source, true);
    assert_eq!(result["outcome"], "unchanged");
    assert_eq!(get(&mut harness, "file")["kdl"], source);
    assert_eq!(
        get(&mut harness, "runtime")["configuration_revision"],
        result["configuration_revision"]
    );
    harness.owner.server.set_input_active(false);
    let pending = "keyboard { operation { fine-step 12; } }";
    assert_eq!(apply(&mut harness, pending, true)["outcome"], "deferred");
    assert_eq!(get(&mut harness, "file")["kdl"], pending);
    assert_eq!(settings(&get(&mut harness, "runtime")).steps.fine, 9);
    harness.owner.server.set_input_active(true);
    harness
        .owner
        .policy
        .dispatch_shortcuts(&mut harness.owner.server)
        .unwrap();
    harness.sync();
    assert_eq!(settings(&get(&mut harness, "runtime")).steps.fine, 12);
}

#[test]
fn configuration_api_rejects_ambiguous_parameters_and_runtime_survives_requester_disconnect() {
    let mut harness = Harness::new();
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        for (method, params) in [
            ("config.get", json!({})),
            ("config.get", json!({"source":"unknown"})),
            ("config.get", json!({"source":"file","extra":true})),
            ("config.apply", json!({"kdl":""})),
            ("config.apply", json!({"kdl":"","persist":"false"})),
            ("config.apply", json!({"kdl":"","persist":false,"extra":1})),
        ] {
            assert!(matches!(client.call(method, params), Err(ClientError::Server(error)) if error.code == "invalid_params"));
        }
    });
    let mut peer = UnixStream::connect(&harness.socket).unwrap();
    writeln!(peer, "{}", json!({"v":1,"id":"apply","method":"config.apply","params":{"kdl":"keyboard { operation { fine-step 11; } }","persist":false}})).unwrap();
    let generation = harness.owner.reload.as_source_ref().generation();
    harness.until(|owner| owner.reload.as_source_ref().generation() > generation);
    drop(peer);
    harness.until(|owner| !owner.reload.as_source_ref().preparing());
    assert_eq!(settings(&get(&mut harness, "runtime")).steps.fine, 11);
}
