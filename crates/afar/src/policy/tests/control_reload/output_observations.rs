use super::*;
use afar_core::wayland::{OutputConfiguration, OutputDescription};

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
                        let window = projection["windows"]
                            .as_array_mut()
                            .unwrap()
                            .iter_mut()
                            .find(|window| window["id"] == change["window"]["id"])
                            .unwrap();
                        *window = change["window"].clone();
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
