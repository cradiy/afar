use super::*;
use afar_control::{Client, DesktopEvent, Value, json};

pub(super) fn start() -> (Client, Value) {
    let socket = afar_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let mut client = Client::connect(&socket).unwrap();
    let snapshot = client.subscribe().unwrap();
    (client, snapshot)
}

pub(super) fn apply(snapshot: &mut Value, event: DesktopEvent) -> Vec<Value> {
    let previous = snapshot["revision"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert_eq!(event.revision.parse::<u64>().unwrap(), previous + 1);
    let mut lifecycle = false;
    let mut reordered = false;
    let mut order = None;
    let mut finished = Vec::new();
    for change in event.changes {
        match change["type"].as_str().unwrap() {
            "window.upsert" => {
                let windows = snapshot["windows"].as_array_mut().unwrap();
                let window = change["window"].clone();
                if let Some(previous) = windows
                    .iter_mut()
                    .find(|previous| previous["id"] == window["id"])
                {
                    *previous = window;
                } else {
                    windows.push(window);
                    lifecycle = true;
                }
            }
            "window.remove" => {
                snapshot["windows"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|window| window["id"] != change["id"]);
                lifecycle = true;
            }
            "order.changed" => {
                order = Some(change["windows"].as_array().unwrap().clone());
                reordered = true;
            }
            "focus.changed" => snapshot["focused_window"] = change["focused_window"].clone(),
            "outputs.changed" => snapshot["outputs"] = change["outputs"].clone(),
            "focused_output.changed" => {
                snapshot["focused_output"] = change["focused_output"].clone()
            }
            "session.changed" => {
                snapshot["active"] = change["active"].clone();
                snapshot["locked"] = change["locked"].clone();
            }
            "configuration.changed" => snapshot["configuration"] = change["configuration"].clone(),
            "configuration.finished" => finished.push(change),
            other => panic!("Unknown desktop change: {other}"),
        }
    }
    if let Some(order) = order {
        let windows = snapshot["windows"].as_array().unwrap();
        let ordered: Vec<_> = order
            .iter()
            .map(|id| {
                windows
                    .iter()
                    .find(|window| &window["id"] == id)
                    .unwrap()
                    .clone()
            })
            .collect();
        assert_eq!(ordered.len(), windows.len());
        snapshot["windows"] = json!(ordered);
    }
    assert!(
        !lifecycle || reordered,
        "mapping lifetime changed without an order update"
    );
    let windows = snapshot["windows"].as_array().unwrap();
    for window in windows {
        assert!(
            window["parent"].is_null()
                || windows
                    .iter()
                    .any(|parent| parent["id"] == window["parent"])
        );
    }
    assert!(
        snapshot["focused_window"].is_null()
            || windows
                .iter()
                .any(|window| window["id"] == snapshot["focused_window"])
    );
    snapshot["revision"] = json!(event.revision);
    finished
}

pub(super) fn follow(client: &mut Client, snapshot: &mut Value, expected: &Value) -> Vec<Value> {
    let target = expected["revision"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let mut finished = Vec::new();
    while snapshot["revision"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap()
        < target
    {
        finished.extend(apply(snapshot, client.next_event().unwrap()));
    }
    assert_eq!(
        snapshot, expected,
        "event replay disagrees with the coherent query snapshot"
    );
    finished
}

pub(super) fn watch_cli(control: &mut Client, socket: &std::path::Path) {
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::ExitStatusExt,
    };
    let Some(binary) = std::env::var_os("AFAR_NATIVE_CONTROL_BINARY") else {
        return;
    };
    let mut child = ChildGuard(
        Command::new(binary)
            .args(["--socket", socket.to_str().unwrap(), "watch"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let mut observed: Value = line.parse().unwrap();
    let target = observed["focused_window"].clone();
    control
        .call(
            "command.execute",
            json!({"action":"window.move","target":target,"args":{"dx":8,"dy":0}}),
        )
        .unwrap();
    let expected = control.call("state.get", json!({})).unwrap();
    while observed["revision"] != expected["revision"] {
        line.clear();
        assert!(output.read_line(&mut line).unwrap() > 0);
        let frame: Value = line.parse().unwrap();
        assert_eq!(frame["v"], 1);
        assert_eq!(frame["event"], "desktop.changed");
        apply(
            &mut observed,
            DesktopEvent {
                revision: frame["data"]["revision"].as_str().unwrap().into(),
                changes: frame["data"]["changes"].as_array().unwrap().clone(),
            },
        );
    }
    assert_eq!(observed, expected);
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(child.0.id() as i32).unwrap(),
        rustix::process::Signal::INT,
    )
    .unwrap();
    assert_eq!(child.0.wait().unwrap().signal(), Some(2));
    control
        .call(
            "command.execute",
            json!({"action":"window.move","target":target,"args":{"dx":-8,"dy":0}}),
        )
        .unwrap();
    println!(
        "native session: afar-ctl watch flushes an initial state and ordered event lines; SIGINT terminates its idle read"
    );
}
