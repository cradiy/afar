use super::*;
use elara_control::{Client, json};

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
    let endpoint = elara_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let mut control = Client::connect(&endpoint).unwrap();
    let before = control.call("state.get", json!({})).unwrap();
    let original = std::fs::read_to_string(configuration).unwrap();
    let replace = |source: &str| {
        let next = configuration.with_extension("scrolling");
        std::fs::write(&next, source).unwrap();
        std::fs::rename(next, configuration).unwrap();
    };
    replace(&original.replace("default \"floating\"", "default \"scrolling\""));
    control.call("config.reload", json!({})).unwrap();
    queue.roundtrip(state).unwrap();
    let mut buffers = Vec::new();
    for (index, (surface, top, _)) in windows.iter().enumerate() {
        until(connection, queue, state, |state| {
            state.window_configurations[&top.id().protocol_id()].0 > 64
        });
        let (w, h, _) = state.window_configurations[&top.id().protocol_id()];
        let buffer = new_buffer(state, qh, w, h);
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            surface,
            &buffer.2,
            0xfec1_0000 + index as u32,
        );
        buffers.push(buffer);
    }
    let width = state.window_configurations[&windows[0].1.id().protocol_id()].0;
    let mut extra = Vec::new();
    for index in 0..4 {
        let surface = state.compositor.as_ref().unwrap().create_surface(qh, ());
        let id = surface.id().protocol_id();
        state.configured.retain(|configured| *configured != id);
        let xdg = state
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, qh, id);
        let top = xdg.get_toplevel(qh, ());
        top.set_app_id(format!("elara-scrolling-{index}"));
        surface.commit();
        until(connection, queue, state, |state| {
            state.configured.contains(&id)
        });
        surface.attach(Some(windows[0].2), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        until(connection, queue, state, |state| {
            state.window_configurations[&top.id().protocol_id()].0 == width
        });
        let (w, h, _) = state.window_configurations[&top.id().protocol_id()];
        let buffer = new_buffer(state, qh, w, h);
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            &surface,
            &buffer.2,
            0xfec1_0010 + index,
        );
        buffers.push(buffer);
        extra.push((surface, xdg, top));
    }
    let desktop = control.call("state.get", json!({})).unwrap();
    let entries = desktop["windows"].as_array().unwrap();
    assert_eq!(entries.len(), 6);
    assert!(
        entries
            .iter()
            .all(|window| window["geometry"]["width"] == width)
    );
    let output_width = desktop["output"]["pixel_width"].as_i64().unwrap();
    assert!(entries[0]["geometry"]["x"].as_i64().unwrap() < -output_width);
    let handles: Vec<_> = entries.iter().map(|window| window["id"].clone()).collect();
    for (index, handle) in handles.iter().enumerate() {
        control
            .call(
                "command.execute",
                json!({"action":"window.focus", "target":handle, "args":{}}),
            )
            .unwrap();
        let surface = if index < windows.len() {
            windows[index].0
        } else {
            &extra[index - windows.len()].0
        };
        maximized_move::present(
            connection,
            queue,
            state,
            qh,
            surface,
            &buffers[index].2,
            0xfec1_0020 + index as u32,
        );
        let desktop = control.call("state.get", json!({})).unwrap();
        let focused = desktop["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == *handle)
            .unwrap();
        let x = focused["geometry"]["x"].as_i64().unwrap();
        assert!(x >= 0 && x + i64::from(width) <= output_width);
        assert_eq!(desktop["focused_window"], *handle);
        assert!(
            desktop["windows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|window| window["geometry"]["width"] == width)
        );
    }
    for (phase, expected) in [
        ("SCROLL_FULLSCREEN_ENTER", output_width as i32),
        ("SCROLL_FULLSCREEN_LEAVE", width),
    ] {
        marker(phase);
        until(connection, queue, state, |state| {
            state.window_configurations[&extra[3].2.id().protocol_id()].0 == expected
        });
        let (_, h, _) = state.window_configurations[&extra[3].2.id().protocol_id()];
        let buffer = new_buffer(state, qh, expected, h);
        let tag = if expected == width {
            0xfec1_0041
        } else {
            0xfec1_0040
        };
        maximized_move::present(connection, queue, state, qh, &extra[3].0, &buffer.2, tag);
        buffers.push(buffer);
        let desktop = control.call("state.get", json!({})).unwrap();
        let focused = desktop["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == handles[5])
            .unwrap();
        assert_eq!(focused["geometry"]["width"], expected);
        assert_eq!(
            focused["mode"],
            if expected == width {
                "normal"
            } else {
                "fullscreen"
            }
        );
    }
    marker("SCROLL_ALT_TAB");
    until(connection, queue, state, |state| {
        state.focus == Some(extra[2].0.id().protocol_id())
    });
    let switched = control.call("state.get", json!({})).unwrap();
    assert_eq!(switched["focused_window"], handles[4]);
    for (surface, xdg, top) in extra {
        state
            .configured
            .retain(|configured| *configured != surface.id().protocol_id());
        top.destroy();
        xdg.destroy();
        surface.destroy();
    }
    queue.roundtrip(state).unwrap();
    replace(&original);
    control.call("config.reload", json!({})).unwrap();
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
            0xfec1_0030 + index as u32,
        );
    }
    control
        .call(
            "command.execute",
            json!({"action":"window.focus", "target":before["focused_window"], "args":{}}),
        )
        .unwrap();
    queue.roundtrip(state).unwrap();
    for (_, pool, buffer) in buffers {
        buffer.destroy();
        pool.destroy();
    }
    println!(
        "native session: six scrolling columns retain their width, reveal and present each focused buffer through IPC and physical Alt-Tab, and restore floating geometry"
    );
}

fn new_buffer(
    state: &Probe,
    qh: &QueueHandle<Probe>,
    width: i32,
    height: i32,
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let mut file = File::from(memfd_create("native-scroll", MemfdFlags::CLOEXEC).unwrap());
    let bytes = vec![0xff; (width * height * 4) as usize];
    file.write_all(&bytes).unwrap();
    let pool = state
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
    (file, pool, buffer)
}
