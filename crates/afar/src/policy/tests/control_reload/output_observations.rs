use super::*;
use afar_core::wayland::{OutputConfiguration, OutputDescription};
use smithay::utils::Transform;

#[test]
fn output_defaults_validate_all_heads_atomically_and_merge_with_named_settings() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (1000, 600), 1.);
    let first = harness.owner.server.output_name().unwrap();
    harness.owner.server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (8, 8).into(),
            scale: 1.,
            location: (1000, 0).into(),
            refresh_millihertz: 60_000,
        },
    );
    let before = harness.owner.policy.configuration_revision();
    let file_before = std::fs::read(&harness.path).unwrap();
    let rejected = format!("output {first:?} {{ scale 2; }}\noutput-defaults {{ scale 10; }}\n");
    harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert!(matches!(client.call("config.apply", json!({"kdl":rejected,"persist":true})), Err(ClientError::Server(error)) if error.code == "invalid_config"));
    });
    assert_eq!(harness.owner.policy.configuration_revision(), before);
    assert_eq!(
        std::fs::read(&harness.path).unwrap(),
        file_before,
        "invalid scale on an unfocused head was persisted"
    );
    assert!(
        harness
            .owner
            .server
            .outputs()
            .all(|(_, configuration)| configuration.scale == 1.)
    );
    let valid = r#"
output "DP-1" { transform "180"; }
output-defaults { scale 2; transform "90"; }
"#;
    let applied = harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call("config.apply", json!({"kdl":valid,"persist":false}))
            .unwrap()
    });
    assert_eq!(applied["outcome"], "applied");
    assert_eq!(harness.owner.server.output_name(), Some(first.clone()));
    for (output, configuration) in harness.owner.server.outputs() {
        assert_eq!(configuration.scale, 2.);
        assert_eq!(
            configuration.transform,
            if output.name() == first {
                Transform::_90
            } else {
                Transform::_180
            }
        );
    }
    harness
        .owner
        .server
        .set_output_scale("DP-1", afar_core::wayland::OutputScale::new(1.5).unwrap())
        .unwrap();
    let runtime = harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call("config.get", json!({"source":"runtime"}))
            .unwrap()
    });
    let exported = Settings::parse(
        std::path::Path::new("runtime.kdl"),
        runtime["kdl"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        exported.configured_output(&first).scale.unwrap().value(),
        2.
    );
    let dp1 = exported.configured_output("DP-1");
    assert_eq!(dp1.scale.unwrap().value(), 1.5);
    assert_eq!(dp1.transform, Some(Transform::_180));

    harness.owner.server.publish_output(
        OutputDescription {
            name: "HDMI-A-1".into(),
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: Transform::Normal,
            size: (500, 600).into(),
            scale: 1.,
            location: (1200, 0).into(),
            refresh_millihertz: 60_000,
        },
    );
    harness
        .owner
        .policy
        .configure_outputs_on_attach(&mut harness.owner.server)
        .unwrap();
    let attached = harness
        .owner
        .server
        .outputs()
        .find(|(output, _)| output.name() == "HDMI-A-1")
        .unwrap()
        .1;
    assert_eq!(attached.scale, 2.);
    assert_eq!(attached.transform, Transform::_90);
    let exported_default = exported.configured_output("HDMI-A-1");
    assert_eq!(exported_default.scale.unwrap().value(), 2.);
    assert_eq!(exported_default.transform, Some(Transform::_90));
}

#[test]
fn output_mode_position_and_transform_validate_atomically_and_survive_runtime_scale_export() {
    let mut harness = Harness::new();
    let mode_4k = smithay::output::Mode {
        size: (3840, 2160).into(),
        refresh: 60_000,
    };
    let mode_1080 = smithay::output::Mode {
        size: (1920, 1080).into(),
        refresh: 60_000,
    };
    harness.owner.server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            modes: afar_core::wayland::OutputModeSet::Fixed {
                modes: vec![mode_4k, mode_1080],
                preferred: Some(mode_4k),
            },
            ..OutputDescription::nested()
        },
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: mode_4k.size,
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: mode_4k.refresh,
        },
    );
    let invalid_mode = "output \"DP-1\" { mode \"1280x720@60\"; }\n";
    harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        assert!(matches!(
            client.call("config.apply", json!({"kdl": invalid_mode, "persist": false})),
            Err(ClientError::Server(error)) if error.code == "invalid_config"
        ));
    });
    let valid = r#"
output "DP-1" {
    mode "1920x1080@60"
    position x=1280 y=60
    transform "90"
    scale 1.5
}
"#;
    let applied = harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call("config.apply", json!({"kdl": valid, "persist": false}))
            .unwrap()
    });
    assert_eq!(applied["outcome"], "applied");
    let dp1 = harness
        .owner
        .server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .1;
    assert_eq!(dp1.location, (1280, 60).into());
    assert_eq!(dp1.transform, smithay::utils::Transform::_90);
    assert_eq!(dp1.scale, 1.5);
    assert_eq!(
        harness
            .owner
            .server
            .pending_configured_output_mode()
            .unwrap()
            .1,
        mode_1080
    );

    harness
        .owner
        .server
        .set_output_scale("DP-1", afar_core::wayland::OutputScale::new(2.0).unwrap())
        .unwrap();
    let runtime = harness.run(move |socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        client
            .call("config.get", json!({"source": "runtime"}))
            .unwrap()
    });
    let exported = Settings::parse(
        std::path::Path::new("runtime.kdl"),
        runtime["kdl"].as_str().unwrap(),
    )
    .unwrap();
    let dp1 = exported.configured_output("DP-1");
    assert_eq!(
        dp1.mode,
        Some(afar_core::wayland::OutputModePreference {
            width: 1920,
            height: 1080,
            refresh_millihertz: Some(60_000),
        })
    );
    assert_eq!(dp1.position, Some((1280, 60).into()));
    assert_eq!(dp1.transform, Some(Transform::_90));
    assert_eq!(dp1.scale.unwrap().value(), 2.0);
}

fn reconstruct(client: &mut ControlClient, projection: &mut Value) {
    let snapshot = client
        .call_with_events("state.get", json!({}), |event| {
            let previous = projection["revision"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap();
            assert_eq!(event.revision.parse::<u64>().unwrap(), previous + 1);
            for change in event.changes {
                match change["type"].as_str().unwrap() {
                    "outputs.changed" => projection["outputs"] = change["outputs"].clone(),
                    "focused_output.changed" => {
                        projection["focused_output"] = change["focused_output"].clone()
                    }
                    "focus.changed" => {
                        projection["focused_window"] = change["focused_window"].clone()
                    }
                    "window.upsert" => {
                        let windows = projection["windows"].as_array_mut().unwrap();
                        if let Some(window) = windows
                            .iter_mut()
                            .find(|window| window["id"] == change["window"]["id"])
                        {
                            *window = change["window"].clone();
                        } else {
                            windows.push(change["window"].clone());
                        }
                    }
                    "order.changed" => {
                        let windows = projection["windows"].as_array().unwrap();
                        projection["windows"] = change["windows"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|id| {
                                windows
                                    .iter()
                                    .find(|window| window["id"] == *id)
                                    .unwrap()
                                    .clone()
                            })
                            .collect();
                    }
                    "session.changed" => {
                        projection["active"] = change["active"].clone();
                        projection["locked"] = change["locked"].clone();
                    }
                    "spaces.changed" => {
                        projection["spaces"] = change["spaces"].clone();
                        projection["active_space"] = change["active_space"].clone();
                        projection["agent_view"] = change["agent_view"].clone();
                    }
                    other => panic!("unexpected output lifecycle event: {other}"),
                }
            }
            projection["revision"] = json!(event.revision);
            Ok(())
        })
        .unwrap();
    assert_eq!(*projection, snapshot, "subscription and state.get disagree");
}

#[test]
fn always_on_top_control_and_bindings_publish_consistent_window_records_and_order() {
    let mut harness = Harness::new();
    harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        let kdl = r#"
            layout { default "floating"; }
            bindings {
                bind "Super+F10" { window.set_always_on_top #false; }
                bind "Super+F9" { window.toggle_always_on_top; }
            }
        "#;
        client
            .call("config.apply", json!({"kdl":kdl,"persist":false}))
            .unwrap();
    });
    output(&mut harness.owner.server, (800, 600), 1.);
    let mut native = Client::new(&mut harness.owner.server);
    let first = native.window(&mut harness.owner.server, (100, 80));
    let _second = native.window(&mut harness.owner.server, (100, 80));
    harness
        .owner
        .policy
        .reconcile_windows(&mut harness.owner.server, true);
    let (mut client, mut projection, target) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        let mut projection = client.subscribe().unwrap();
        let target = projection["windows"][0]["id"].clone();
        let focused = projection["focused_window"].clone();
        assert_ne!(focused, target);
        let mut control = ControlClient::connect(&socket).unwrap();
        let params =
            json!({"action":"window.set_always_on_top","target":target,"args":{"enabled":true}});
        let applied = control.call("command.execute", params.clone()).unwrap();
        let unchanged = control.call("command.execute", params).unwrap();
        assert_eq!(applied["outcome"], "applied");
        assert_eq!(unchanged["outcome"], "unchanged");
        assert_eq!(applied["revision"], unchanged["revision"]);
        reconstruct(&mut client, &mut projection);
        assert_eq!(projection["focused_window"], focused);
        assert_eq!(projection["windows"][1]["id"], target);
        assert_eq!(projection["windows"][1]["always_on_top"], true);
        (client, projection, target)
    });

    harness.owner.server.set_keyboard_focus(Some(&first.id));
    for (key, index, enabled) in [(68, 0, false), (67, 1, true)] {
        chord(
            &mut harness.owner.server,
            &mut harness.owner.policy,
            &[125, key],
        );
        assert_eq!(harness.owner.server.keyboard_focus(), Some(&first.id));
        let target = target.clone();
        (client, projection) = harness.run(move |_| {
            reconstruct(&mut client, &mut projection);
            assert_eq!(projection["windows"][index]["id"], target);
            assert_eq!(projection["windows"][index]["always_on_top"], enabled);
            (client, projection)
        });
    }
}

#[test]
fn output_lifecycle_subscriptions_reconstruct_window_assignment_and_operation_target() {
    let mut harness = Harness::new();
    let mut native = Client::new(&mut harness.owner.server);
    let window = native.window(&mut harness.owner.server, (100, 80));
    harness.owner.server.set_window_minimized(&window.id, true);
    let (mut client, mut projection) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        let snapshot = client.subscribe().unwrap();
        (client, snapshot)
    });
    assert_eq!(projection["outputs"], json!([]));
    assert!(projection["focused_output"].is_null());
    assert!(projection.get("output").is_none());
    assert!(projection["windows"][0]["output"].is_null());
    let handle = projection["windows"][0]["id"].clone();
    for (description, configuration) in [
        (Some(OutputDescription::nested()), Some((1200, 900, 1.5))),
        (None, Some((1600, 1000, 2.0))),
        (
            Some(OutputDescription {
                name: "DP-1".into(),
                ..OutputDescription::nested()
            }),
            Some((1600, 1000, 2.0)),
        ),
        (None, None),
        (Some(OutputDescription::nested()), Some((1200, 900, 1.5))),
    ] {
        if let Some((width, height, scale)) = configuration {
            let configuration = OutputConfiguration {
                transform: smithay::utils::Transform::Normal,
                size: (width, height).into(),
                refresh_millihertz: 60000,
                scale,
                location: (0, 0).into(),
            };
            if let Some(description) = description {
                if harness.owner.server.output_configuration().is_some() {
                    harness.owner.server.replace_output(
                        &harness.owner.server.output_identity().unwrap(),
                        description,
                        configuration,
                    );
                } else {
                    harness
                        .owner
                        .server
                        .publish_output(description, configuration);
                }
            } else {
                harness.owner.server.configure_output(
                    &harness.owner.server.output_identity().unwrap(),
                    configuration,
                );
            }
        } else {
            harness
                .owner
                .server
                .remove_output(&harness.owner.server.output_identity().unwrap());
        }
        let expected = harness.owner.server.output_name();
        let handle = handle.clone();
        (client, projection) = harness.run(move |_| {
            reconstruct(&mut client, &mut projection);
            assert_eq!(projection["focused_output"], json!(expected));
            assert_eq!(projection["windows"][0]["output"], json!(expected));
            assert_eq!(projection["windows"][0]["id"], handle);
            assert_eq!(projection["windows"][0]["minimized"], true);
            (client, projection)
        });
    }
}

#[test]
fn focus_output_events_and_snapshots_agree_and_new_apps_follow_accepted_focus() {
    let mut harness = Harness::new();
    output(&mut harness.owner.server, (1000, 600), 1.);
    let first = harness.owner.server.output_identity().unwrap();
    let mut native = Client::new(&mut harness.owner.server);
    let left = native.window(&mut harness.owner.server, (100, 80));
    let second = crate::policy::tests::output_layout::second(&mut harness.owner.server);
    harness.owner.server.select_output(&second);
    let right = native.window(&mut harness.owner.server, (100, 80));
    harness
        .owner
        .policy
        .reconcile_windows(&mut harness.owner.server, true);
    let (mut client, mut projection) = harness.run(|socket| {
        let mut client = ControlClient::connect(&socket).unwrap();
        let snapshot = client.subscribe().unwrap();
        (client, snapshot)
    });
    assert_eq!(projection["focused_output"], "DP-1");
    for (target, name) in [(&left.id, "afar-nested-0"), (&right.id, "DP-1")] {
        assert!(harness.owner.server.set_keyboard_focus(Some(target)));
        (client, projection) = harness.run(move |_| {
            reconstruct(&mut client, &mut projection);
            assert_eq!(projection["focused_output"], name);
            (client, projection)
        });
    }
    let created = native.window(&mut harness.owner.server, (120, 90));
    let handle = format!(
        "w{}",
        harness
            .owner
            .server
            .window(&created.id)
            .unwrap()
            .mapping_order()
            .unwrap()
    );
    harness
        .owner
        .policy
        .reconcile_windows(&mut harness.owner.server, true);
    (client, projection) = harness.run(move |_| {
        reconstruct(&mut client, &mut projection);
        assert_eq!(projection["focused_output"], "DP-1");
        let window = projection["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == handle)
            .unwrap();
        assert_eq!(window["output"], "DP-1");
        assert_eq!(projection["focused_window"], handle);
        (client, projection)
    });
    harness.owner.server.set_keyboard_focus(None);
    harness.owner.server.set_window_minimized(&left.id, true);
    assert!(!harness.owner.server.set_keyboard_focus(Some(&left.id)));
    (client, projection) = harness.run(move |_| {
        reconstruct(&mut client, &mut projection);
        assert_eq!(projection["focused_output"], "DP-1");
        assert!(projection["focused_window"].is_null());
        (client, projection)
    });
    assert!(harness.owner.server.remove_output(&second));
    harness.run(move |_| {
        reconstruct(&mut client, &mut projection);
        assert_eq!(projection["focused_output"], "afar-nested-0");
        assert!(projection["focused_window"].is_null());
    });
    assert_eq!(harness.owner.server.output_identity(), Some(first));
}
