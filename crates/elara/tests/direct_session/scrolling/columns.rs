use super::*;

fn geometry(control: &mut Client, handle: &elara_control::Value) -> elara_control::Value {
    control.call("state.get", json!({})).unwrap()["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == *handle)
        .unwrap()["geometry"]
        .clone()
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    control: &mut Client,
    entries: [(
        &wl_surface::WlSurface,
        &xdg_toplevel::XdgToplevel,
        &wl_buffer::WlBuffer,
        &elara_control::Value,
    ); 3],
) {
    let [neighbor, top, bottom] = entries;
    let top_id = top.0.id().protocol_id();
    let bottom_id = bottom.0.id().protocol_id();
    let (width, height, _) = state.window_configurations[&bottom.1.id().protocol_id()];
    let row_height = (height - 8) / 2;
    let mut buffers = Vec::new();
    let hello = control.hello().unwrap();
    for action in ["layout.join", "layout.split", "layout.move"] {
        assert!(hello.actions.iter().any(|available| available == action));
    }
    marker("SCROLL_GROUP_JOIN");
    until(connection, queue, state, |state| {
        [top.1, bottom.1]
            .iter()
            .all(|window| state.window_configurations[&window.id().protocol_id()].1 == row_height)
    });
    for (index, entry) in [top, bottom].into_iter().enumerate() {
        let buffer = new_buffer(state, qh, width, row_height);
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            entry.0,
            &buffer.2,
            0xfec1_1000 + index as u32,
        );
        buffers.push(buffer);
    }
    let a = geometry(control, top.3);
    let b = geometry(control, bottom.3);
    assert_eq!(a["x"], b["x"]);
    assert_eq!(a["y"], 0);
    assert_eq!(b["y"], row_height + 8);
    let keys = state.keys.len();
    let releases = state.key_releases.len();
    marker("SCROLL_GROUP_TEXT");
    until(connection, queue, state, |state| {
        [36, 37].iter().all(|key| {
            state.keys[keys..].contains(&(bottom_id, *key))
                && state.key_releases[releases..].contains(&(bottom_id, *key))
        })
    });
    assert_eq!(state.focus, Some(bottom_id));
    marker("SCROLL_GROUP_FOCUS_UP");
    until(connection, queue, state, |state| {
        state.focus == Some(top_id)
    });
    marker("SCROLL_GROUP_ROW_DOWN");
    until(connection, queue, state, |_| {
        geometry(control, top.3)["y"].as_i64().unwrap()
            > geometry(control, bottom.3)["y"].as_i64().unwrap()
    });
    maximized_move::present(
        connection,
        queue,
        state,
        qh,
        top.0,
        &buffers[0].2,
        0xfec1_1002,
    );
    assert_eq!(state.focus, Some(top_id));
    marker("SCROLL_GROUP_COLUMN_LEFT");
    until(connection, queue, state, |_| {
        geometry(control, top.3)["x"].as_i64().unwrap()
            < geometry(control, neighbor.3)["x"].as_i64().unwrap()
    });
    assert_eq!(
        geometry(control, top.3)["x"],
        geometry(control, bottom.3)["x"]
    );
    maximized_move::present(
        connection,
        queue,
        state,
        qh,
        top.0,
        &buffers[0].2,
        0xfec1_1003,
    );
    let endpoint = elara_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let output = Command::new(
        std::env::var_os("ELARA_NATIVE_CONTROL_BINARY")
            .expect("native column validation requires the control CLI"),
    )
    .args([
        "--socket",
        endpoint.to_str().unwrap(),
        "command",
        "--target",
        top.3.as_str().unwrap(),
        "layout.move",
        "--direction",
        "right",
    ])
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: elara_control::Value = std::str::from_utf8(&output.stdout)
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(reply["outcome"], "applied");
    marker("SCROLL_GROUP_FULLSCREEN");
    until(connection, queue, state, |state| {
        state.window_configurations[&top.1.id().protocol_id()].0 > width
    });
    let (full_width, full_height, _) = state.window_configurations[&top.1.id().protocol_id()];
    let full = new_buffer(state, qh, full_width, full_height);
    maximized_move::present(connection, queue, state, qh, top.0, &full.2, 0xfec1_1004);
    buffers.push(full);
    until(connection, queue, state, |state| {
        state.window_configurations[&bottom.1.id().protocol_id()].1 == height
    });
    bottom.0.attach(Some(bottom.2), 0, 0);
    bottom.0.damage_buffer(0, 0, width, height);
    bottom.0.commit();
    queue.roundtrip(state).unwrap();
    marker("SCROLL_GROUP_RESTORE");
    until(connection, queue, state, |state| {
        state.window_configurations[&top.1.id().protocol_id()].1 == row_height
    });
    maximized_move::present(
        connection,
        queue,
        state,
        qh,
        top.0,
        &buffers[0].2,
        0xfec1_1005,
    );
    until(connection, queue, state, |state| {
        state.window_configurations[&bottom.1.id().protocol_id()].1 == row_height
    });
    maximized_move::present(
        connection,
        queue,
        state,
        qh,
        bottom.0,
        &buffers[1].2,
        0xfec1_1006,
    );
    assert_eq!(
        geometry(control, top.3)["x"],
        geometry(control, bottom.3)["x"]
    );
    assert_eq!(geometry(control, top.3)["y"], row_height + 8);
    marker("SCROLL_GROUP_SPLIT");
    until(connection, queue, state, |state| {
        [top.1, bottom.1]
            .iter()
            .all(|window| state.window_configurations[&window.id().protocol_id()].1 == height)
    });
    for (index, entry) in [top, bottom].into_iter().enumerate() {
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            entry.0,
            entry.2,
            0xfec1_1007 + index as u32,
        );
    }
    assert!(
        geometry(control, top.3)["x"].as_i64().unwrap()
            > geometry(control, bottom.3)["x"].as_i64().unwrap()
    );
    control
        .call(
            "command.execute",
            json!({"action":"layout.move", "target":top.3, "args":{"direction":"left"}}),
        )
        .unwrap();
    control
        .call(
            "command.execute",
            json!({"action":"window.focus", "target":bottom.3, "args":{}}),
        )
        .unwrap();
    queue.roundtrip(state).unwrap();
    for (_, pool, buffer) in buffers {
        buffer.destroy();
        pool.destroy();
    }
    println!(
        "native session: grouped rows present real buffers; ordinary j/k reach the client; modified keys navigate and reorder rows and whole columns; fullscreen restores the original row and split restores standalone sizing"
    );
}
