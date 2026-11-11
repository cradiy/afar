use super::*;
use elara_control::{Client, ClientError, json};

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    windows: &[(
        &wl_surface::WlSurface,
        &xdg_toplevel::XdgToplevel,
        &wl_buffer::WlBuffer,
    )],
    configuration: &std::path::Path,
) {
    let socket = elara_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let mut control = Client::connect(&socket).unwrap();
    let before = control.call("state.get", json!({})).unwrap();
    let old = std::fs::read_to_string(configuration).unwrap();
    let replace = |content: &str| {
        let temporary = configuration.with_extension("layout");
        std::fs::write(&temporary, content).unwrap();
        std::fs::rename(&temporary, configuration).unwrap();
    };
    replace(&old.replace("default \"floating\"", "default \"master-stack\""));
    let reloaded = control.call("config.reload", json!({})).unwrap();
    assert!(reloaded["outcome"] == "applied" || reloaded["outcome"] == "unchanged");
    let mut buffers = Vec::new();
    for (index, (surface, top, _)) in windows.iter().enumerate() {
        until(connection, queue, state, |state| {
            let (width, height, resizing) = state.window_configurations[&top.id().protocol_id()];
            width > 64 && height > 64 && !resizing
        });
        let (width, height, _) = state.window_configurations[&top.id().protocol_id()];
        let mut file = File::from(memfd_create("native-layout", MemfdFlags::CLOEXEC).unwrap());
        let bytes = vec![0xff; (width * height * 4) as usize];
        file.write_all(&bytes).unwrap();
        let pool =
            state
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            surface,
            &buffer,
            0xfff7_1000 + index as u32,
        );
        buffers.push((file, pool, buffer));
    }
    let tiled = control.call("state.get", json!({})).unwrap();
    assert_eq!(tiled["focused_window"], before["focused_window"]);
    let focused = tiled["focused_window"].clone();
    assert!(
        matches!(control.call("command.execute", json!({"action":"window.move", "target":focused, "args":{"dx":1,"dy":0}})), Err(ClientError::Server(error)) if error.code == "unsupported_operation")
    );
    control
        .call(
            "command.execute",
            json!({"action":"focus.direction", "args":{"direction":"left"}}),
        )
        .unwrap();
    assert_ne!(
        control.call("state.get", json!({})).unwrap()["focused_window"],
        focused
    );
    control
        .call(
            "command.execute",
            json!({"action":"window.focus", "target":focused, "args":{}}),
        )
        .unwrap();
    for (phase, enabled) in [true, false].into_iter().enumerate() {
        let invocation = if enabled {
            json!({"action":"window.toggle_floating", "target":focused, "args":{}})
        } else {
            json!({"action":"window.set_floating", "target":focused, "args":{"floating":false}})
        };
        control.call("command.execute", invocation).unwrap();
        queue.roundtrip(state).unwrap();
        for (index, (surface, top, original)) in windows.iter().enumerate() {
            let (width, height, resizing) = state.window_configurations[&top.id().protocol_id()];
            assert!(width > 0 && height > 0 && !resizing);
            let buffer = if (width, height) == (64, 64) {
                (*original).clone()
            } else {
                let mut file = File::from(
                    memfd_create("native-floating-override", MemfdFlags::CLOEXEC).unwrap(),
                );
                let bytes = vec![0xff; (width * height * 4) as usize];
                file.write_all(&bytes).unwrap();
                let pool = state.shm.as_ref().unwrap().create_pool(
                    file.as_fd(),
                    bytes.len() as i32,
                    qh,
                    (),
                );
                let buffer = pool.create_buffer(
                    0,
                    width,
                    height,
                    width * 4,
                    wl_shm::Format::Argb8888,
                    qh,
                    (),
                );
                buffers.push((file, pool, buffer.clone()));
                buffer
            };
            maximized_move::present(
                connection,
                queue,
                state,
                qh,
                surface,
                &buffer,
                0xfff7_1100 + (phase * 16 + index) as u32,
            );
        }
        if enabled {
            assert_eq!(
                control
                    .call(
                        "command.execute",
                        json!({"action":"window.move", "target":focused, "args":{"dx":0,"dy":0}})
                    )
                    .unwrap()["outcome"],
                "unchanged"
            );
        } else {
            assert!(
                matches!(control.call("command.execute", json!({"action":"window.move", "target":focused, "args":{"dx":0,"dy":0}})), Err(ClientError::Server(error)) if error.code == "unsupported_operation")
            );
        }
    }
    let baseline = control.call("state.get", json!({})).unwrap();
    let index = baseline["windows"]
        .as_array()
        .unwrap()
        .iter()
        .position(|window| window["id"] == focused)
        .unwrap();
    assert_eq!(baseline["windows"].as_array().unwrap().len(), windows.len());
    let original_width = baseline["windows"][index]["geometry"]["width"]
        .as_i64()
        .unwrap();
    let keyboard_delta = if baseline["windows"][index]["geometry"]["x"] == 0 {
        16
    } else {
        -16
    };
    for (phase, delta) in [16, -16, keyboard_delta, -keyboard_delta]
        .into_iter()
        .enumerate()
    {
        if phase == 2 {
            marker("TILE_KEYBOARD_RESIZE");
        } else {
            control
                .call(
                    "command.execute",
                    json!({"action":"window.resize", "target":focused, "args":{"dx":delta,"dy":0}}),
                )
                .unwrap();
        }
        let expected = original_width
            + if phase == 0 {
                16
            } else if phase == 2 {
                keyboard_delta
            } else {
                0
            };
        until(connection, queue, state, |state| {
            let (width, _, resizing) =
                state.window_configurations[&windows[index].1.id().protocol_id()];
            i64::from(width) == expected && !resizing
        });
        queue.roundtrip(state).unwrap();
        for (number, (surface, top, _)) in windows.iter().enumerate() {
            let (width, height, resizing) = state.window_configurations[&top.id().protocol_id()];
            assert!(!resizing);
            let mut file =
                File::from(memfd_create("native-tiled-resize", MemfdFlags::CLOEXEC).unwrap());
            let bytes = vec![0xff; (width * height * 4) as usize];
            file.write_all(&bytes).unwrap();
            let pool =
                state
                    .shm
                    .as_ref()
                    .unwrap()
                    .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
            let buffer = pool.create_buffer(
                0,
                width,
                height,
                width * 4,
                wl_shm::Format::Argb8888,
                qh,
                (),
            );
            maximized_move::present(
                connection,
                queue,
                state,
                qh,
                surface,
                &buffer,
                0xfff7_1200 + (phase * windows.len() + number) as u32,
            );
            buffers.push((file, pool, buffer));
        }
        let resized = control.call("state.get", json!({})).unwrap();
        assert_eq!(resized["focused_window"], focused);
        assert_eq!(resized["windows"][index]["geometry"]["width"], expected);
        assert!(
            resized["windows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|window| window["pending"].is_null())
        );
    }
    replace(&old);
    let restored = control.call("config.reload", json!({})).unwrap();
    assert!(restored["outcome"] == "applied" || restored["outcome"] == "unchanged");
    for (index, (surface, top, original)) in windows.iter().enumerate() {
        until(connection, queue, state, |state| {
            state.window_configurations[&top.id().protocol_id()] == (64, 64, false)
        });
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            surface,
            original,
            0xfff7_2000 + index as u32,
        );
    }
    let after = control.call("state.get", json!({})).unwrap();
    assert_eq!(after["focused_window"], before["focused_window"]);
    for original in before["windows"].as_array().unwrap() {
        let restored = after["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == original["id"])
            .unwrap();
        assert_eq!(restored["geometry"], original["geometry"]);
    }
    for (_, pool, buffer) in buffers {
        buffer.destroy();
        pool.destroy();
    }
    queue.roundtrip(state).unwrap();
    super::scrolling::run(connection, queue, state, qh, windows, configuration);
    println!(
        "native session: KDL master-stack presents real tile buffers, preserves focus and window identities, supports directional navigation, per-window floating overrides and presented keyboard/automation divider resizing, rejects floating movement on tiles and restores original floating geometry"
    );
}
