use super::*;
use afar_control::{Client, Value, json};
use wayland_client::event_created_child;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1 as config_head, zwlr_output_configuration_v1 as config,
    zwlr_output_head_v1 as head, zwlr_output_manager_v1 as manager, zwlr_output_mode_v1 as mode,
};

pub(super) struct Head {
    pub output: wl_output::WlOutput,
    name: String,
    location: (i32, i32),
    transform: wl_output::Transform,
}

#[derive(Default)]
pub(super) struct LayoutControl {
    pub manager: Option<manager::ZwlrOutputManagerV1>,
    heads: HashMap<String, head::ZwlrOutputHeadV1>,
    serial: Option<u32>,
    result: Option<config::Event>,
    enabled: HashMap<wayland_client::backend::ObjectId, bool>,
    modes: HashMap<wayland_client::backend::ObjectId, Vec<mode::ZwlrOutputModeV1>>,
    sizes: HashMap<wayland_client::backend::ObjectId, (i32, i32)>,
    current_modes: HashMap<wayland_client::backend::ObjectId, mode::ZwlrOutputModeV1>,
    transforms: HashMap<wayland_client::backend::ObjectId, wl_output::Transform>,
}

impl LayoutControl {
    fn transaction(&mut self, qh: &QueueHandle<Probe>) -> config::ZwlrOutputConfigurationV1 {
        self.result = None;
        self.manager
            .as_ref()
            .unwrap()
            .create_configuration(self.serial.unwrap(), qh, ())
    }
}

impl Dispatch<manager::ZwlrOutputManagerV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &manager::ZwlrOutputManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::Done { serial } = event {
            state.output_layout.serial = Some(serial);
        }
    }
    event_created_child!(Probe, manager::ZwlrOutputManagerV1, [0 => (head::ZwlrOutputHeadV1, ())]);
}

impl Dispatch<head::ZwlrOutputHeadV1, ()> for Probe {
    fn event(
        state: &mut Self,
        object: &head::ZwlrOutputHeadV1,
        event: head::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            head::Event::Name { name } => {
                state.output_layout.heads.insert(name, object.clone());
            }
            head::Event::Finished => {
                state.output_layout.heads.retain(|_, head| head != object);
                state.output_layout.enabled.remove(&object.id());
            }
            head::Event::Enabled { enabled } => {
                state
                    .output_layout
                    .enabled
                    .insert(object.id(), enabled != 0);
            }
            head::Event::Mode { mode } => state
                .output_layout
                .modes
                .entry(object.id())
                .or_default()
                .push(mode),
            head::Event::CurrentMode { mode } => {
                state.output_layout.current_modes.insert(object.id(), mode);
            }
            head::Event::Transform { transform } => {
                state
                    .output_layout
                    .transforms
                    .insert(object.id(), transform.into_result().unwrap());
            }
            _ => (),
        }
    }
    event_created_child!(Probe, head::ZwlrOutputHeadV1, [3 => (mode::ZwlrOutputModeV1, ())]);
}

impl Dispatch<config::ZwlrOutputConfigurationV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &config::ZwlrOutputConfigurationV1,
        event: config::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.output_layout.result = Some(event);
    }
}

delegate_noop!(Probe: ignore config_head::ZwlrOutputConfigurationHeadV1);
impl Dispatch<mode::ZwlrOutputModeV1, ()> for Probe {
    fn event(
        state: &mut Self,
        object: &mode::ZwlrOutputModeV1,
        event: mode::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let mode::Event::Size { width, height } = event {
            state
                .output_layout
                .sizes
                .insert(object.id(), (width, height));
        }
    }
}

impl Head {
    pub(super) fn new(output: wl_output::WlOutput) -> Self {
        Self {
            output,
            name: String::new(),
            location: (0, 0),
            transform: wl_output::Transform::Normal,
        }
    }

    pub(super) fn event(&mut self, event: &wl_output::Event) {
        match event {
            wl_output::Event::Name { name } => self.name.clone_from(name),
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                self.location = (*x, *y);
                self.transform = transform.into_result().unwrap();
            }
            _ => (),
        }
    }
}

fn snapshot(client: &mut Client, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let state = client.call("state.get", json!({})).unwrap();
        if predicate(&state) {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "multi-output transition timed out: {state}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn output<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    snapshot["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|output| output["name"] == name)
        .unwrap()
}

fn window(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    buffer: &wl_buffer::WlBuffer,
) -> (
    wl_surface::WlSurface,
    xdg_surface::XdgSurface,
    xdg_toplevel::XdgToplevel,
) {
    let qh = queue.handle();
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let id = surface.id().protocol_id();
    let xdg = state
        .xdg
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &qh, id);
    let top = xdg.get_toplevel(&qh, ());
    surface.commit();
    until(connection, queue, state, |state| {
        state.configured.contains(&id)
    });
    surface.attach(Some(buffer), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    surface.commit();
    queue.roundtrip(state).unwrap();
    (surface, xdg, top)
}

fn present(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    surface: &wl_surface::WlSurface,
    tag: u32,
    head: &str,
) {
    let qh = queue.handle();
    surface.damage_buffer(0, 0, 64, 64);
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, &qh, tag);
    surface.frame(&qh, ());
    surface.commit();
    until(connection, queue, state, |state| {
        state.presented.contains_key(&tag)
    });
    let expected = state
        .output_heads
        .values()
        .find(|output| output.name == head)
        .unwrap()
        .output
        .id()
        .protocol_id();
    assert_eq!(
        state.presentation_outputs[&tag],
        [expected],
        "presentation belongs to the wrong CRTC"
    );
}

pub(super) fn run(automatic: bool) {
    let executable = std::env::var_os("AFAR_NATIVE_BINARY").unwrap();
    if automatic {
        std::fs::write("/config/vkms/test/connectors/o1/status", b"2\n").unwrap();
    } else {
        let duplicate = Command::new(&executable)
            .args([
                "--drm-device",
                "/dev/dri/card0",
                "--connector",
                "Virtual-1",
                "--connector",
                "Virtual-1",
            ])
            .output()
            .unwrap();
        assert!(!duplicate.status.success());
        assert!(
            String::from_utf8_lossy(&duplicate.stderr)
                .contains("connector Virtual-1 was requested twice")
        );
    }
    let directory = tempfile::tempdir().unwrap();
    let seat_socket = directory.path().join("seat.sock");
    let wayland_socket = directory.path().join("wayland.sock");
    let control_socket = directory.path().join("control.sock");
    let log = directory.path().join("afar.log");
    let config = directory.path().join("config.kdl");
    let automatic_names;
    let (first, second, first_port) = if automatic {
        let card = std::env::var("AFAR_NATIVE_EXPECT_CARD").unwrap_or_else(|_| "0".into());
        let prefix = format!("card{card}-");
        automatic_names = {
            let mut names: Vec<_> = std::fs::read_dir("/sys/class/drm")
                .unwrap()
                .filter_map(|entry| {
                    let name = entry.unwrap().file_name().into_string().unwrap();
                    name.strip_prefix(&prefix)
                        .map(|connector| format!("drm-226-{card}-{connector}"))
                })
                .collect();
            names.sort();
            names
        };
        assert_eq!(automatic_names.len(), 2);
        (
            automatic_names[0].as_str(),
            automatic_names[1].as_str(),
            "o0",
        )
    } else {
        ("drm-226-0-Virtual-2", "drm-226-0-Virtual-1", "o1")
    };
    let desktop = "autostart #false\nanimations { enabled #false; }\nlayout { default \"floating\"; }";
    std::fs::write(
        &config,
        format!("{desktop}\noutput {first:?} {{ scale 1.5; }}\noutput {second:?} {{ scale 2; }}\n"),
    )
    .unwrap();
    let listener = UnixListener::bind(&seat_socket).unwrap();
    let broker = thread::spawn(move || broker(listener, Arc::new(AtomicUsize::new(0))));
    let mut command = Command::new(executable);
    if automatic {
        command
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET");
    } else {
        command.args([
            "--drm-device",
            "/dev/dri/card0",
            "--connector",
            "Virtual-2",
            "--connector",
            "Virtual-1",
        ]);
    }
    let mut child = ChildGuard(
        command
            .arg("--socket")
            .arg(&wayland_socket)
            .arg("--control-socket")
            .arg(&control_socket)
            .arg("--config")
            .arg(&config)
            .env("LIBSEAT_BACKEND", "seatd")
            .env("SEATD_SOCK", &seat_socket)
            .env("RUST_LOG", "warn,afar=info,afar_core=info")
            .stdin(Stdio::null())
            .stderr(Stdio::from(File::create(&log).unwrap()))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !wayland_socket.exists() || !control_socket.exists() {
        assert!(
            Instant::now() < deadline && child.0.try_wait().unwrap().is_none(),
            "native startup failed: {}",
            std::fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(10));
    }
    let mut control = Client::connect(&control_socket).unwrap();
    let initial_count = if automatic { 1 } else { 2 };
    let initial = snapshot(&mut control, |state| {
        state["outputs"].as_array().unwrap().len() == initial_count && state["active"] == true
    });
    assert_eq!(initial["focused_output"], first);
    assert_eq!(output(&initial, first)["scale"], 1.5);
    assert_eq!(output(&initial, first)["x"], 0);
    let first_width =
        (output(&initial, first)["pixel_width"].as_f64().unwrap() / 1.5).round() as i64;
    let connection =
        Connection::from_socket(UnixStream::connect(&wayland_socket).unwrap()).unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut state = Probe {
        diagnostic: Some(log.clone()),
        compositor_pid: Some(child.0.id()),
        ..Default::default()
    };
    until(&connection, &mut queue, &mut state, |state| {
        state.output_heads.len() == initial_count
            && state
                .output_heads
                .values()
                .all(|head| !head.name.is_empty())
            && state.presentation.is_some()
    });
    let mut file = File::from(memfd_create("afar-multi-output", MemfdFlags::CLOEXEC).unwrap());
    file.write_all(&[0x55; 64 * 64 * 4]).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 64 * 64 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Xrgb8888, &qh, ());
    let left = window(&connection, &mut queue, &mut state, &buffer);
    present(&connection, &mut queue, &mut state, &left.0, 1, first);

    let connected = if automatic {
        let before = control.call("state.get", json!({})).unwrap();
        let original = state.output_heads.values().next().unwrap().output.clone();
        let focus = state.focus;
        std::fs::write("/config/vkms/test/connectors/o1/status", b"1\n").unwrap();
        let connected = snapshot(&mut control, |state| {
            state["outputs"].as_array().unwrap().len() == 2
        });
        assert_eq!(connected["focused_output"], first);
        assert_eq!(connected["focused_window"], before["focused_window"]);
        until(&connection, &mut queue, &mut state, |state| {
            state.output_heads.values().any(|head| head.name == second)
        });
        assert!(
            state
                .output_heads
                .values()
                .any(|head| head.output == original)
        );
        present(&connection, &mut queue, &mut state, &left.0, 5, first);
        assert_eq!(state.focus, focus);
        connected
    } else {
        initial
    };
    assert_eq!(output(&connected, second)["scale"], 2.);
    assert_eq!(output(&connected, second)["x"], first_width);

    // An interactive shell on the second head selects it through the ordinary
    // layer-shell focus path. A new native window must inherit that output.
    let panel = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let right_head = state
        .output_heads
        .values()
        .find(|head| head.name == second)
        .unwrap()
        .output
        .clone();
    let role = state.layers.manager.as_ref().unwrap().get_layer_surface(
        &panel,
        Some(&right_head),
        shell::Layer::Top,
        "afar-multi-output-test".into(),
        &qh,
        (),
    );
    role.set_size(64, 64);
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::Exclusive);
    panel.commit();
    until(&connection, &mut queue, &mut state, |state| {
        !state.layers.configures.is_empty()
    });
    role.ack_configure(state.layers.configures.last().unwrap().0);
    panel.attach(Some(&buffer), 0, 0);
    panel.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.focus == Some(panel.id().protocol_id())
    });
    assert_eq!(
        control.call("state.get", json!({})).unwrap()["focused_output"],
        second
    );
    let right = window(&connection, &mut queue, &mut state, &buffer);
    role.destroy();
    panel.destroy();
    queue.roundtrip(&mut state).unwrap();
    let windows = control.call("state.get", json!({})).unwrap();
    let right_id = windows["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["output"] == second)
        .unwrap()["id"]
        .clone();
    control
        .call(
            "command.execute",
            json!({"action":"window.focus","target":right_id,"args":{}}),
        )
        .unwrap();
    present(&connection, &mut queue, &mut state, &right.0, 2, second);
    for (surface, tag) in [(&left.0, 3), (&right.0, 4)] {
        surface.damage_buffer(0, 0, 64, 64);
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, &qh, tag);
        surface.commit();
    }
    until(&connection, &mut queue, &mut state, |state| {
        state.presented.contains_key(&3) && state.presented.contains_key(&4)
    });
    for (tag, name) in [(3, first), (4, second)] {
        let head = state
            .output_heads
            .values()
            .find(|head| head.name == name)
            .unwrap();
        assert_eq!(
            state.presentation_outputs[&tag],
            [head.output.id().protocol_id()]
        );
    }
    control
        .call("output.set_scale", json!({"name":first,"scale":2.}))
        .unwrap();
    let scaled = control.call("state.get", json!({})).unwrap();
    assert_eq!(scaled["focused_output"], second);
    let scaled_width =
        (output(&scaled, first)["pixel_width"].as_f64().unwrap() / 2.).round() as i64;
    assert_eq!(output(&scaled, second)["x"], scaled_width);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(
        state
            .output_heads
            .values()
            .find(|head| head.name == second)
            .unwrap()
            .location,
        (scaled_width as i32, 0)
    );
    let runtime = control
        .call("config.get", json!({"source":"runtime"}))
        .unwrap();
    let document = runtime["kdl"]
        .as_str()
        .unwrap()
        .parse::<kdl::KdlDocument>()
        .unwrap();
    for name in [first, second] {
        let node = document
            .nodes()
            .iter()
            .find(|node| {
                node.name().value() == "output"
                    && node.get(0).and_then(kdl::KdlValue::as_string) == Some(name)
            })
            .unwrap();
        assert_eq!(
            node.children()
                .unwrap()
                .get("scale")
                .unwrap()
                .get(0)
                .unwrap()
                .as_float(),
            Some(2.)
        );
    }

    for (left_scale, right_scale) in [(1.25, 1.5), (1.5, 2.)] {
        let source = format!(
            "{desktop}\noutput {first:?} {{ scale {left_scale}; }}\noutput {second:?} {{ scale {right_scale}; }}\n"
        );
        control
            .call("config.apply", json!({"kdl":source,"persist":false}))
            .unwrap();
        let configured = control.call("state.get", json!({})).unwrap();
        assert_eq!(output(&configured, first)["scale"], left_scale);
        assert_eq!(output(&configured, second)["scale"], right_scale);
        assert_eq!(
            output(&configured, second)["x"],
            (output(&configured, first)["pixel_width"].as_f64().unwrap() / left_scale).round()
                as i64
        );
        assert_eq!(configured["focused_output"], second);
        assert_eq!(configured["focused_window"], right_id);
    }

    let status_path = format!("/config/vkms/test/connectors/{first_port}/status");
    for round in 0..3 {
        let focus = right.0.id().protocol_id();
        std::fs::write(&status_path, b"2\n").unwrap();
        let removed = snapshot(&mut control, |state| {
            state["outputs"].as_array().unwrap().len() == 1
        });
        assert_eq!(removed["active"], true);
        assert_eq!(removed["focused_output"], second);
        assert_eq!(removed["focused_window"], right_id);
        assert_eq!(output(&removed, second)["x"], 0);
        present(
            &connection,
            &mut queue,
            &mut state,
            &right.0,
            10 + round * 2,
            second,
        );
        assert_eq!(state.focus, Some(focus));
        assert_eq!(
            state
                .output_heads
                .values()
                .find(|head| head.name == second)
                .unwrap()
                .location,
            (0, 0)
        );
        std::fs::write(&status_path, b"1\n").unwrap();
        let restored = snapshot(&mut control, |state| {
            state["outputs"].as_array().unwrap().len() == 2
        });
        assert_eq!(restored["focused_output"], second);
        assert_eq!(restored["focused_window"], right_id);
        // A reconnected head uses its configured scale.
        assert_eq!(output(&restored, first)["scale"], 1.5);
        assert_eq!(output(&restored, second)["x"], first_width);
        present(
            &connection,
            &mut queue,
            &mut state,
            &right.0,
            11 + round * 2,
            second,
        );
        assert_eq!(state.focus, Some(focus));
    }
    if automatic {
        queue.roundtrip(&mut state).unwrap();
        let transaction = state.output_layout.transaction(&qh);
        let layout = &state.output_layout;
        transaction
            .enable_head(&layout.heads[first], &qh, ())
            .set_position(-(first_width as i32), 64);
        transaction
            .enable_head(&layout.heads[second], &qh, ())
            .set_position(0, 64);
        transaction.apply();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_layout.result.is_some()
        });
        assert!(matches!(
            state.output_layout.result,
            Some(config::Event::Succeeded)
        ));
        transaction.destroy();
        let check_layout = |control: &mut Client| {
            let current = control.call("state.get", json!({})).unwrap();
            assert_eq!(output(&current, first)["x"], -first_width);
            assert_eq!(output(&current, first)["y"], 64);
            assert_eq!(output(&current, second)["x"], 0);
            assert_eq!(output(&current, second)["y"], 64);
            assert_eq!(current["focused_window"], right_id);
        };
        check_layout(&mut control);
        present(&connection, &mut queue, &mut state, &right.0, 20, second);
        control
            .call("output.set_scale", json!({"name":first,"scale":2.}))
            .unwrap();
        check_layout(&mut control);
        std::fs::write(&status_path, b"2\n").unwrap();
        let removed = snapshot(&mut control, |state| {
            state["outputs"].as_array().unwrap().len() == 1
        });
        assert_eq!(output(&removed, second)["y"], 64);
        std::fs::write(&status_path, b"1\n").unwrap();
        let restored = snapshot(&mut control, |state| {
            state["outputs"].as_array().unwrap().len() == 2
        });
        let right_edge =
            (output(&restored, second)["pixel_width"].as_f64().unwrap() / 2.).ceil() as i32;
        assert_eq!(output(&restored, first)["x"], right_edge);
        assert_eq!(output(&restored, first)["y"], 64);
        assert_eq!(output(&restored, second)["y"], 64);
        assert_eq!(restored["focused_window"], right_id);
        present(&connection, &mut queue, &mut state, &right.0, 21, second);
        println!(
            "PASS: wlr output positions survive scaling and hotplug while the existing client keeps presenting"
        );

        use smithay::reexports::drm::control::Device as _;
        let card = std::env::var("AFAR_NATIVE_EXPECT_CARD").unwrap_or_else(|_| "0".into());
        let device = output_power::Control(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!("/dev/dri/card{card}"))
                .unwrap(),
        );
        let crtcs = device.resource_handles().unwrap();
        let framebuffers = || {
            crtcs
                .crtcs()
                .iter()
                .map(|id| device.get_crtc(*id).unwrap().framebuffer())
                .collect::<Vec<_>>()
        };
        let capture_output = state
            .output_heads
            .values()
            .find(|head| head.name == second)
            .unwrap()
            .output
            .clone();
        let mut static_image = None;
        let mut previous = framebuffers();
        let mut replaced = 0;
        for id in 100..108 {
            let image = capture::snapshot_output(
                &connection,
                &mut queue,
                &mut state,
                &qh,
                &capture_output,
                id,
            );
            let current = framebuffers();
            if id >= 102 {
                assert!(static_image.as_ref() == Some(&image));
                replaced += usize::from(current != previous);
            }
            static_image = Some(image);
            previous = current;
        }
        assert_eq!(
            replaced, 0,
            "static captures replaced the scanout framebuffer"
        );
        let active_crtcs = || {
            crtcs
                .crtcs()
                .iter()
                .filter(|id| device.get_crtc(**id).unwrap().framebuffer().is_some())
                .count()
        };
        let await_scanout = |expected| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while active_crtcs() != expected {
                assert!(
                    Instant::now() < deadline,
                    "expected {expected} scanning outputs"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        await_scanout(2);
        let first_head = state.output_layout.heads[first].clone();
        let second_head = state.output_layout.heads[second].clone();
        for dry_run in [true, false] {
            let transaction = state.output_layout.transaction(&qh);
            transaction.disable_head(&first_head);
            transaction
                .enable_head(&second_head, &qh, ())
                .set_position(0, 80);
            if dry_run {
                transaction.test();
            } else {
                transaction.apply();
            }
            until(&connection, &mut queue, &mut state, |state| {
                state.output_layout.result.is_some()
            });
            assert!(matches!(
                state.output_layout.result,
                Some(config::Event::Succeeded)
            ));
            transaction.destroy();
            let current = control.call("state.get", json!({})).unwrap();
            assert_eq!(
                current["outputs"].as_array().unwrap().len(),
                if dry_run { 2 } else { 1 }
            );
            assert_eq!(output(&current, second)["y"], if dry_run { 64 } else { 80 });
            assert_eq!(state.output_layout.enabled[&first_head.id()], dry_run);
            assert_eq!(state.output_layout.heads[first], first_head);
        }
        await_scanout(1);
        assert_eq!(state.output_heads.len(), 1);
        present(&connection, &mut queue, &mut state, &right.0, 22, second);
        let transaction = state.output_layout.transaction(&qh);
        transaction.disable_head(&first_head);
        transaction.disable_head(&second_head);
        transaction.apply();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_layout.result.is_some()
        });
        assert!(matches!(
            state.output_layout.result,
            Some(config::Event::Failed)
        ));
        transaction.destroy();
        let transaction = state.output_layout.transaction(&qh);
        transaction.enable_head(&first_head, &qh, ()).set_scale(2.);
        transaction.enable_head(&second_head, &qh, ());
        transaction.apply();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_layout.result.is_some()
        });
        assert!(matches!(
            state.output_layout.result,
            Some(config::Event::Succeeded)
        ));
        transaction.destroy();
        await_scanout(2);
        let current = control.call("state.get", json!({})).unwrap();
        assert_eq!(current["focused_window"], right_id);
        assert_eq!(output(&current, first)["scale"], 2.);
        assert_eq!(state.output_layout.heads[first], first_head);
        assert!(state.output_layout.enabled[&first_head.id()]);
        println!(
            "PASS: output management disables and restores scanout with a stable head, merges geometry changes and preserves the last output"
        );

        let previous_mode = state.output_layout.current_modes[&second_head.id()].clone();
        let previous_size = state.output_layout.sizes[&previous_mode.id()];
        let mode = state.output_layout.modes[&second_head.id()]
            .iter()
            .find(|mode| {
                let size = state.output_layout.sizes[&mode.id()];
                size.0 < previous_size.0 && size.1 < previous_size.1
            })
            .unwrap()
            .clone();
        let next_size = state.output_layout.sizes[&mode.id()];
        let left_geometry = output(&current, first).clone();
        let modes_in_scanout = || {
            crtcs
                .crtcs()
                .iter()
                .map(|id| device.get_crtc(*id).unwrap().mode())
                .collect::<Vec<_>>()
        };
        let original_scanout = modes_in_scanout();
        use wl_output::Transform::{self, Flipped90, Normal};
        for (index, (requested, test_only, transform)) in [
            (&mode, true, Transform::_90),
            (&mode, false, Transform::_90),
            (&previous_mode, false, Flipped90),
            (&previous_mode, false, Normal),
        ]
        .into_iter()
        .enumerate()
        {
            let transaction = state.output_layout.transaction(&qh);
            transaction.enable_head(&first_head, &qh, ());
            let head = transaction.enable_head(&second_head, &qh, ());
            head.set_mode(requested);
            head.set_scale(if requested == &mode { 1.25 } else { 2. });
            head.set_transform(transform);
            if test_only {
                transaction.test();
            } else {
                transaction.apply();
            }
            until(&connection, &mut queue, &mut state, |state| {
                state.output_layout.result.is_some()
            });
            assert!(
                matches!(state.output_layout.result, Some(config::Event::Succeeded)),
                "mode request failed: {}",
                std::fs::read_to_string(&log).unwrap()
            );
            transaction.destroy();
            let expected = if test_only { &previous_mode } else { requested };
            let expected_transform = if test_only { Normal } else { transform };
            let desired_size = state.output_layout.sizes[&expected.id()];
            assert_eq!(
                &state.output_layout.current_modes[&second_head.id()],
                expected
            );
            assert_eq!(
                state.output_layout.transforms[&second_head.id()],
                expected_transform
            );
            let rotated_head = state
                .output_heads
                .values()
                .find(|head| head.name == second)
                .unwrap();
            assert_eq!(rotated_head.transform, expected_transform);
            assert_eq!(
                state.surface_transforms.get(&right.0.id()).copied(),
                (!test_only).then_some(expected_transform),
            );
            assert!(!state.surface_transforms.contains_key(&left.0.id()));
            if matches!(expected_transform, Transform::_90 | Flipped90) {
                let output = rotated_head.output.clone();
                let (size, pixels) = capture::snapshot_output(
                    &connection,
                    &mut queue,
                    &mut state,
                    &qh,
                    &output,
                    301 + index as u32,
                );
                assert_eq!(size, (desired_size.1 as u32, desired_size.0 as u32));
                assert!(
                    pixels.contains(&0xff555555),
                    "capture did not show the rotated output's window"
                );
            }
            let snapshot = control.call("state.get", json!({})).unwrap();
            let changed = output(&snapshot, second);
            assert_eq!(
                (
                    changed["pixel_width"].as_i64().unwrap() as i32,
                    changed["pixel_height"].as_i64().unwrap() as i32
                ),
                desired_size
            );
            assert_eq!(changed["scale"], if expected == &mode { 1.25 } else { 2. });
            assert_eq!(output(&snapshot, first), &left_geometry);
            assert_eq!(snapshot["focused_window"], right_id);
            if desired_size == next_size {
                let scanout = modes_in_scanout();
                let changed: Vec<_> = scanout
                    .iter()
                    .zip(&original_scanout)
                    .filter_map(|(next, previous)| (next != previous).then_some(next))
                    .collect();
                assert_eq!(changed.len(), 1, "expected exactly one CRTC to change");
                assert!(
                    changed[0].is_some_and(|mode| {
                        (i32::from(mode.size().0), i32::from(mode.size().1)) == desired_size
                    }),
                    "successful apply did not install the requested resolution"
                );
            } else {
                assert_eq!(modes_in_scanout(), original_scanout);
            }
            if !test_only {
                present(
                    &connection,
                    &mut queue,
                    &mut state,
                    &right.0,
                    24 + index as u32,
                    second,
                );
            }
        }
        println!(
            "PASS: output mode, scale and orientation test preserves scanout; apply updates surface preferences, rotation and reflection with upright capture"
        );

        let transaction = state.output_layout.transaction(&qh);
        transaction.disable_head(&first_head);
        transaction.enable_head(&second_head, &qh, ());
        transaction.apply();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_layout.result.is_some()
        });
        assert!(matches!(
            state.output_layout.result,
            Some(config::Event::Succeeded)
        ));
        transaction.destroy();
        let second_status = "/config/vkms/test/connectors/o1/status";
        std::fs::write(second_status, b"2\n").unwrap();
        snapshot(&mut control, |state| {
            state["outputs"].as_array().unwrap().is_empty()
        });
        until(&connection, &mut queue, &mut state, |state| {
            state.output_layout.heads.len() == 1
        });
        let transaction = state.output_layout.transaction(&qh);
        transaction.enable_head(&first_head, &qh, ());
        transaction.apply();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_layout.result.is_some()
        });
        assert!(matches!(
            state.output_layout.result,
            Some(config::Event::Succeeded)
        ));
        transaction.destroy();
        assert_eq!(
            control.call("state.get", json!({})).unwrap()["active"],
            true
        );
        present(&connection, &mut queue, &mut state, &right.0, 23, first);
        std::fs::write(second_status, b"1\n").unwrap();
        println!(
            "PASS: a disabled head can restore a desktop after its last live output disconnects"
        );
    }
    for window in [left, right] {
        window.2.destroy();
        window.1.destroy();
        window.0.destroy();
    }
    queue.roundtrip(&mut state).unwrap();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(child.0.id() as i32).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "native cleanup failed: {}",
                std::fs::read_to_string(&log).unwrap()
            );
            break;
        }
        assert!(Instant::now() < deadline, "native cleanup timed out");
        thread::sleep(Duration::from_millis(10));
    }
    broker.join().unwrap();
    assert!(!wayland_socket.exists() && !control_socket.exists());
    if automatic {
        println!(
            "PASS: native automatic output discovery admits a second head in the running session, presents both CRTCs and preserves survivor focus through three hotplug cycles"
        );
    } else {
        println!(
            "PASS: native dual-head startup follows connector order, presents both CRTCs, reflows scaled heads and preserves survivor focus through three hotplug cycles"
        );
    }
}
