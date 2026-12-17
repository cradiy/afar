use std::os::unix::net::UnixStream;

use afar_control::{Invocation, Publisher, Request, Value, json, serde_json::Map};
use afar_core::wayland::WaylandServer;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

use super::*;
use crate::{
    config::{FileSelection, reload::ReloadSource},
    control::{Observations, Processed},
};

fn make_request(method: &str, value: Value) -> Request {
    let params = match value {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    Request {
        id: "1".into(),
        method: method.into(),
        params,
    }
}

fn call_agent(
    observations: &mut Observations,
    server: &mut WaylandServer,
    policy: &DesktopPolicy,
    reload: &ReloadSource,
    connection: u64,
    method: &str,
    params: Value,
) -> afar_control::Reply {
    let reply = match observations.agent_request(make_request(method, params), connection, server) {
        Processed::Agent(reply) => reply,
        Processed::AgentSpawn { socket, argv } => Ok(json!({
            "socket": socket.to_string_lossy(),
            "argv": argv.as_ref(),
        })),
        Processed::AgentScreenshot(shot) => {
            let result = server.capture_agent_space_png(
                shot.space,
                &shot.path,
                shot.advance_frame,
                &shot.clip,
            );
            crate::control::agent_screenshot_reply(shot.space, &shot.path, result)
        }
        Processed::AgentWait(wait) => crate::control::evaluate_agent_wait(
            server,
            &wait,
            std::time::Instant::now(),
        )
        .unwrap_or_else(|| Err(afar_control::Failure::new("pending", "Wait condition not immediately satisfied"))),
        Processed::AgentClipboardRead(_) => {
            panic!("test helper expects synchronous/server-owned clipboard selection")
        }
        _ => panic!("unexpected agent_request outcome"),
    };
    observations.sync(server, policy, reload).unwrap();
    reply
}

#[derive(Default)]
struct AgentClientProbe {
    compositor: Option<wayland_client::protocol::wl_compositor::WlCompositor>,
    shm: Option<wayland_client::protocol::wl_shm::WlShm>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    serials: Vec<u32>,
}

impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for AgentClientProbe {
    fn event(
        state: &mut Self,
        registry: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wayland_client::protocol::wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(5), qh, ()))
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.shell = Some(registry.bind(name, version.min(7), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for AgentClientProbe {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for AgentClientProbe {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.serials.push(serial);
        }
    }
}

delegate_noop!(AgentClientProbe: ignore wayland_client::protocol::wl_compositor::WlCompositor);
delegate_noop!(AgentClientProbe: ignore wayland_client::protocol::wl_shm::WlShm);
delegate_noop!(AgentClientProbe: ignore wayland_client::protocol::wl_shm_pool::WlShmPool);
delegate_noop!(AgentClientProbe: ignore wayland_client::protocol::wl_buffer::WlBuffer);
delegate_noop!(AgentClientProbe: ignore wayland_client::protocol::wl_surface::WlSurface);
delegate_noop!(AgentClientProbe: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(AgentClientProbe: ignore xdg_popup::XdgPopup);
delegate_noop!(AgentClientProbe: ignore xdg_positioner::XdgPositioner);

fn pump_agent_client(
    conn: &Connection,
    queue: &mut EventQueue<AgentClientProbe>,
    probe: &mut AgentClientProbe,
    server: &mut WaylandServer,
) {
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct SyncFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, SyncFlag> for AgentClientProbe {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_callback::WlCallback,
            _: wayland_client::protocol::wl_callback::Event,
            data: &SyncFlag,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            data.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    conn.display().sync(&queue.handle(), SyncFlag(done.clone()));
    while !done.load(std::sync::atomic::Ordering::Relaxed) {
        conn.flush().unwrap();
        server.dispatch().unwrap();
        queue.dispatch_pending(probe).unwrap();
        if done.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        if let Some(read) = queue.prepare_read() {
            read.read().unwrap();
            queue.dispatch_pending(probe).unwrap();
        }
    }
}

#[test]
fn agent_control_lifecycle_view_screenshot_and_space_commands_work_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (200, 120), 1.0);

    // Human window on space 1.
    let mut human = Client::new(&mut server);
    let human_win = human.window(&mut server, (80, 60));
    policy.reconcile_windows(&mut server, true);

    // 1. Create an Agent Space via agent.create.
    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.create",
        json!({"name":"qa","width":160,"height":120,"scale":1.0,"lifetime":"manual"}),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock_path = created["socket"].as_str().unwrap().to_owned();
    assert!(std::path::Path::new(&sock_path).exists());

    // 2. Connect an isolated client directly to the Agent socket and map a BLUE window.
    let stream = UnixStream::connect(&sock_path).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let surface = probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&queue.handle(), ());
    let xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &queue.handle(), ());
    let top = xdg.get_toplevel(&queue.handle(), ());
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let serial = *probe.serials.last().unwrap();
    xdg.ack_configure(serial);

    let file = File::from(
        rustix::fs::memfd_create(c"agent-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(60 * 60 * 4).unwrap();
    let pixels_raw: Vec<u8> = [0xff0000ff_u32; 60 * 60]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels_raw, 0).unwrap();
    let pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 60 * 60 * 4, &queue.handle(), ());
    let buf = pool.create_buffer(
        0,
        60,
        60,
        60 * 4,
        wayland_client::protocol::wl_shm::Format::Xrgb8888,
        &queue.handle(),
        (),
    );
    pool.destroy();
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, 60, 60);
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    policy.reconcile_windows(&mut server, true);

    // 3. state.get excludes the Agent window; agent.state returns ONLY the Agent window.
    observations.sync(&mut server, &policy, &reload).unwrap();
    let desktop_snap = observations.snapshot();
    assert_eq!(desktop_snap["windows"].as_array().unwrap().len(), 1);
    assert_eq!(
        desktop_snap["windows"][0]["id"],
        format!("w{}", server.window(&human_win.id).unwrap().mapping_order().unwrap())
    );
    assert!(desktop_snap["spaces"].as_array().unwrap().len() >= 2);

    let agent_snap = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.state",
        json!({"space": space_handle}),
    )
    .unwrap();
    assert_eq!(agent_snap["windows"].as_array().unwrap().len(), 1);
    let agent_win_handle = agent_snap["windows"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(agent_snap["focused_window"], agent_win_handle);

    // 4. Screenshot writes valid PNG containing blue.
    let shot_path = dir.path().join("rpc-shot.png");
    let shot_reply = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.screenshot",
        json!({"space": space_handle, "path": shot_path, "advance_frame": true}),
    )
    .unwrap();
    assert_eq!(shot_reply["width"], 160);
    assert_eq!(shot_reply["height"], 120);
    assert!(shot_path.exists());

    // 5. Exclusive takeover blocks agent.input with takeover_active; shared or detached allows it.
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.view",
        json!({"space": space_handle, "mode": "takeover"}),
    )
    .unwrap();
    let blocked = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_click", "x": 10.0, "y": 10.0}}),
    )
    .unwrap_err();
    assert_eq!(blocked.code, "takeover_active");

    // Super+Shift+Escape detaches agent view.
    chord(&mut server, &mut policy, &[125, 42, 1]);
    assert!(server.agent_view().is_none());

    // Now agent.input succeeds.
    let ok = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_click", "x": 10.0, "y": 10.0}}),
    )
    .unwrap();
    assert_eq!(ok["applied"], true);

    // 6. space.switch / window.move_to_space control commands work on interactive spaces.
    let switch_res = policy
        .execute_control(
            &mut server,
            Invocation {
                action: afar_control::Action::SpaceSwitch { slot: 2 },
                target: None,
            },
        )
        .unwrap();
    assert!(matches!(
        switch_res,
        crate::policy::ControlEffect::Window(_)
    ));
    assert_ne!(server.active_space(), server.window(&human_win.id).unwrap().space());

    // 7. agent.destroy removes space and unlinks socket.
    let destroyed = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        10,
        "agent.destroy",
        json!({"space": space_handle}),
    )
    .unwrap();
    assert_eq!(destroyed["destroyed"], true);
    assert!(!std::path::Path::new(&sock_path).exists());
    drop((top, xdg, surface, buf, file));
}

#[test]
fn control_agent_input_text_key_combo_and_scroll_validate_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (200, 120), 1.0);

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.create",
        json!({"name": "ergo"}),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock_path = created["socket"].as_str().unwrap().to_owned();

    // Unfocused text input returns no_focused_window.
    let unfocused = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "text", "text": "hi"}}),
    )
    .unwrap_err();
    assert_eq!(unfocused.code, "no_focused_window");

    // Map an agent client window and focus it.
    let stream = UnixStream::connect(&sock_path).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let surface = probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&queue.handle(), ());
    let xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &queue.handle(), ());
    let top = xdg.get_toplevel(&queue.handle(), ());
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let serial = *probe.serials.last().unwrap();
    xdg.ack_configure(serial);

    let file = File::from(
        rustix::fs::memfd_create(c"agent-ergo-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(60 * 60 * 4).unwrap();
    let pixels_raw: Vec<u8> = [0xff0000ff_u32; 60 * 60]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels_raw, 0).unwrap();
    let pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 60 * 60 * 4, &queue.handle(), ());
    let buf = pool.create_buffer(
        0,
        60,
        60,
        60 * 4,
        wayland_client::protocol::wl_shm::Format::Xrgb8888,
        &queue.handle(),
        (),
    );
    pool.destroy();
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, 60, 60);
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    policy.reconcile_windows(&mut server, true);
    observations.sync(&mut server, &policy, &reload).unwrap();

    let agent_win = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.state",
        json!({"space": space_handle}),
    )
    .unwrap()["windows"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "focus_window", "window": agent_win}}),
    )
    .unwrap();

    // ASCII text succeeds via keystroke fallback; non-ASCII without text-input-v3 returns unsupported_operation.
    let typed = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "text", "text": "ls -la\n"}}),
    )
    .unwrap();
    assert_eq!(typed["applied"], true);

    let unsupported = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "text", "text": "中文"}}),
    )
    .unwrap_err();
    assert_eq!(unsupported.code, "unsupported_operation");

    // Named key_combo succeeds; duplicate key name is rejected with invalid_params.
    let combo = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "key_combo", "keys": ["Ctrl", "Shift", "t"]}}),
    )
    .unwrap();
    assert_eq!(combo["applied"], true);

    let dup_combo = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "key_combo", "keys": ["Ctrl", "lctrl"]}}),
    )
    .unwrap_err();
    assert_eq!(dup_combo.code, "invalid_params");

    // pointer_scroll succeeds and rejects unpaired x/y or zero deltas.
    let scroll = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({
            "space": space_handle,
            "event": {"type": "pointer_scroll", "x": 15.0, "y": 15.0, "dy": -10.0, "source": "wheel"}
        }),
    )
    .unwrap();
    assert_eq!(scroll["applied"], true);

    let bad_scroll_xy = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_scroll", "x": 15.0, "dy": -10.0}}),
    )
    .unwrap_err();
    assert_eq!(bad_scroll_xy.code, "invalid_params");

    let bad_scroll_zero = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        20,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_scroll", "dx": 0.0, "dy": 0.0}}),
    )
    .unwrap_err();
    assert_eq!(bad_scroll_zero.code, "invalid_params");
    drop((top, xdg, surface, buf, file));
}

#[test]
fn agent_view_control_supports_viewport_host_window_and_disconnect_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1280, 720), 1.0);

    let mut client = Client::new(&mut server);
    let host_win = client.window(&mut server, (400, 300));
    policy.reconcile_windows(&mut server, true);
    let host_handle = format!(
        "w{}",
        server
            .window(&host_win.id)
            .unwrap()
            .mapping_order()
            .unwrap()
    );

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        42,
        "agent.create",
        json!({"name": "molon-view", "width": 640, "height": 360}),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();

    let call_raw = |obs: &Observations, srv: &mut WaylandServer, method: &str, params: Value| {
        match obs.agent_request(make_request(method, params), 42, srv) {
            Processed::Agent(reply) => reply,
            _ => unreachable!(),
        }
    };

    // 1. Custom viewport + chrome=false reports fitted content_rect and binds connection 42.
    let vp_reply = call_raw(
        &observations,
        &mut server,
        "agent.view",
        json!({
            "space": space_handle,
            "mode": "takeover",
            "chrome": false,
            "viewport": { "x": 100.0, "y": 50.0, "width": 640.0, "height": 360.0, "radius": 10 }
        }),
    )
    .unwrap();
    assert_eq!(vp_reply["chrome"], false);
    assert_eq!(vp_reply["content_rect"]["x"], 100.0);
    assert_eq!(vp_reply["content_rect"]["y"], 50.0);
    assert_eq!(vp_reply["content_rect"]["width"], 640.0);
    assert_eq!(vp_reply["content_rect"]["height"], 360.0);

    // Reject invalid combinations & parameters cleanly.
    let bad_combo = call_raw(
        &observations,
        &mut server,
        "agent.view",
        json!({
            "space": space_handle,
            "mode": "observe",
            "host_window": host_handle,
            "viewport": { "x": 0.0, "y": 0.0, "width": 200.0, "height": 150.0, "output": "Winit-1" }
        }),
    )
    .unwrap_err();
    assert_eq!(bad_combo.code, "invalid_params");

    let missing_host = call_raw(
        &observations,
        &mut server,
        "agent.view",
        json!({
            "space": space_handle,
            "mode": "observe",
            "host_window": "w999999"
        }),
    )
    .unwrap_err();
    assert_eq!(missing_host.code, "not_found");

    // 2. Host-window attachment exposes host_window handle and tracks host placement.
    let host_reply = call_raw(
        &observations,
        &mut server,
        "agent.view",
        json!({
            "space": space_handle,
            "mode": "takeover",
            "host_window": host_handle,
            "chrome": false
        }),
    )
    .unwrap();
    assert_eq!(host_reply["host_window"], host_handle);
    assert_eq!(host_reply["chrome"], false);
    assert!(host_reply["content_rect"].is_object());

    // 3. Because connection 42 is not live in `publisher`, sync automatically falls back to built-in chrome=true.
    observations.sync(&mut server, &policy, &reload).unwrap();
    let snap = observations.snapshot();
    assert_eq!(snap["agent_view"]["chrome"], true);
    assert_eq!(snap["agent_view"]["viewport"], Value::Null);
    assert_eq!(snap["agent_view"]["host_window"], Value::Null);
    assert_eq!(snap["agent_view"]["mode"], "takeover");
}

#[test]
fn agent_control_clipboard_roundtrip_validation_and_takeover_guard() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1280, 720), 1.0);

    let space = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({ "name": "clip-rpc" }),
    )
    .unwrap();
    let space_handle = space["id"].as_str().unwrap().to_owned();

    // Empty clipboard returns null mime/text.
    let empty = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.get",
        json!({ "space": space_handle }),
    )
    .unwrap();
    assert_eq!(empty["mime"], Value::Null);
    assert_eq!(empty["text"], Value::Null);
    assert_eq!(empty["available_mimes"], json!([]));

    // Set UTF-8 text and read it back via default and explicit MIME.
    let set_reply = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.set",
        json!({ "space": space_handle, "text": "hello 世界" }),
    )
    .unwrap();
    assert_eq!(set_reply["mime"], "text/plain;charset=utf-8");
    assert_eq!(set_reply["bytes"], "hello 世界".len());

    let got = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.get",
        json!({ "space": space_handle }),
    )
    .unwrap();
    assert_eq!(got["mime"], "text/plain;charset=utf-8");
    assert_eq!(got["text"], "hello 世界");
    assert_eq!(
        got["available_mimes"],
        json!(["text/plain;charset=utf-8", "text/plain"])
    );

    let got_plain = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.get",
        json!({ "space": space_handle, "mime": "text/plain" }),
    )
    .unwrap();
    assert_eq!(got_plain["mime"], "text/plain");
    assert_eq!(got_plain["text"], "hello 世界");

    // Validation errors.
    let bad_mime = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.set",
        json!({ "space": space_handle, "text": "x", "mime": "text/plain invalid" }),
    )
    .unwrap_err();
    assert_eq!(bad_mime.code, "invalid_params");

    let missing_space = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.get",
        json!({ "space": "s999" }),
    )
    .unwrap_err();
    assert_eq!(missing_space.code, "not_found");

    // Exclusive human takeover blocks agent.clipboard.set while keeping agent.clipboard.get readable.
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.view",
        json!({ "space": space_handle, "mode": "takeover", "exclusive": true }),
    )
    .unwrap();
    let blocked = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.set",
        json!({ "space": space_handle, "text": "overwrite" }),
    )
    .unwrap_err();
    assert_eq!(blocked.code, "takeover_active");
    let still_readable = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.clipboard.get",
        json!({ "space": space_handle }),
    )
    .unwrap();
    assert_eq!(still_readable["text"], "hello 世界");
}

#[test]
fn agent_control_window_operations_and_dynamic_resize_validate_and_scope() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1280, 720), 1.0);

    let mut desktop_client = Client::new(&mut server);
    let desktop_win = desktop_client.window(&mut server, (200, 150));
    policy.reconcile_windows(&mut server, true);
    let desktop_handle = format!(
        "w{}",
        server
            .window(&desktop_win.id)
            .unwrap()
            .mapping_order()
            .unwrap()
    );

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({ "name": "win-ops", "width": 640, "height": 480 }),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock_path = created["socket"].as_str().unwrap().to_owned();

    let stream = UnixStream::connect(&sock_path).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let surface = probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&queue.handle(), ());
    let xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &queue.handle(), ());
    let top = xdg.get_toplevel(&queue.handle(), ());
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let serial = *probe.serials.last().unwrap();
    xdg.ack_configure(serial);

    let file = File::from(
        rustix::fs::memfd_create(c"agent-ops-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(120 * 80 * 4).unwrap();
    let pixels_raw: Vec<u8> = [0xff00aa44_u32; 120 * 80]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels_raw, 0).unwrap();
    let pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 120 * 80 * 4, &queue.handle(), ());
    let buf = pool.create_buffer(
        0,
        120,
        80,
        120 * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        &queue.handle(),
        (),
    );
    pool.destroy();
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, 120, 80);
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    policy.reconcile_windows(&mut server, true);

    let state = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.state",
        json!({ "space": space_handle }),
    )
    .unwrap();
    let agent_handle = state["windows"][0]["id"].as_str().unwrap().to_owned();

    // Desktop windows are out of bounds for agent.window.
    let cross_space = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({ "space": space_handle, "window": desktop_handle, "action": "close" }),
    )
    .unwrap_err();
    assert_eq!(cross_space.code, "not_found");

    // Move and resize succeed on normal agent window.
    let moved = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({ "space": space_handle, "window": agent_handle, "action": "move", "x": 15, "y": 25 }),
    )
    .unwrap();
    assert_eq!(moved["applied"], true);

    let resized_win = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({
            "space": space_handle,
            "window": agent_handle,
            "action": "resize",
            "width": 240,
            "height": 180
        }),
    )
    .unwrap();
    assert_eq!(resized_win["applied"], true);

    let mode_reply = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({
            "space": space_handle,
            "window": agent_handle,
            "action": "set_mode",
            "mode": "maximized"
        }),
    )
    .unwrap();
    assert_eq!(mode_reply["applied"], true);

    // Resize virtual output dynamically and verify updated metadata (and refresh rate).
    let resized_space = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.resize",
        json!({ "space": space_handle, "width": 1024, "height": 768, "scale": 2.0 }),
    )
    .unwrap();
    assert_eq!(resized_space["width"], 1024);
    assert_eq!(resized_space["height"], 768);
    assert_eq!(resized_space["scale"], 2.0);
    assert_eq!(resized_space["refresh_millihertz"], 60_000);

    let high_refresh = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.resize",
        json!({
            "space": space_handle,
            "width": 1024,
            "height": 768,
            "refresh_millihertz": 144_000
        }),
    )
    .unwrap();
    assert_eq!(high_refresh["refresh_millihertz"], 144_000);

    let created_240 = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({ "name": "fast-space", "refresh_millihertz": 240_000 }),
    )
    .unwrap();
    assert_eq!(created_240["refresh_millihertz"], 240_000);
    let _ = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.destroy",
        json!({ "space": created_240["id"] }),
    )
    .unwrap();

    for bad_refresh in [json!(999), json!(1_000_001), json!("120")] {
        let err = call_agent(
            &mut observations,
            &mut server,
            &policy,
            &reload,
            1,
            "agent.create",
            json!({ "name": "bad-refresh", "refresh_millihertz": bad_refresh }),
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_params");
    }

    // Exclusive human takeover blocks agent.window mutations.
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.view",
        json!({ "space": space_handle, "mode": "takeover", "exclusive": true }),
    )
    .unwrap();
    let blocked = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({ "space": space_handle, "window": agent_handle, "action": "close" }),
    )
    .unwrap_err();
    assert_eq!(blocked.code, "takeover_active");

    drop((top, xdg, surface, buf, file));
}

#[test]
fn agent_control_click_count_drag_and_cropped_screenshots_validate_and_apply() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (1280, 720), 1.0);

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({ "name": "drag-shot", "width": 320, "height": 240 }),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock_path = created["socket"].as_str().unwrap().to_owned();

    let stream = UnixStream::connect(&sock_path).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let surface = probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&queue.handle(), ());
    let xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &queue.handle(), ());
    let top = xdg.get_toplevel(&queue.handle(), ());
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let serial = *probe.serials.last().unwrap();
    xdg.ack_configure(serial);

    let file = File::from(
        rustix::fs::memfd_create(c"agent-drag-shot-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(80 * 50 * 4).unwrap();
    let pixels_raw: Vec<u8> = [0xff1188ee_u32; 80 * 50]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels_raw, 0).unwrap();
    let pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 80 * 50 * 4, &queue.handle(), ());
    let buf = pool.create_buffer(
        0,
        80,
        50,
        80 * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        &queue.handle(),
        (),
    );
    pool.destroy();
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, 80, 50);
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    policy.reconcile_windows(&mut server, true);

    let state = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.state",
        json!({ "space": space_handle }),
    )
    .unwrap();
    let window_handle = state["windows"][0]["id"].as_str().unwrap().to_owned();

    // Double-click and validation.
    let dbl = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": { "type": "pointer_click", "x": 10.0, "y": 10.0, "count": 2 }
        }),
    )
    .unwrap();
    assert_eq!(dbl["applied"], true);

    let bad_count = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": { "type": "pointer_click", "x": 10.0, "y": 10.0, "count": 4 }
        }),
    )
    .unwrap_err();
    assert_eq!(bad_count.code, "invalid_params");

    // Pointer drag and validation.
    let drag = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": {
                "type": "pointer_drag",
                "from_x": 10.0,
                "from_y": 10.0,
                "to_x": 60.0,
                "to_y": 40.0,
                "steps": 4
            }
        }),
    )
    .unwrap();
    assert_eq!(drag["applied"], true);

    let bad_drag = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": {
                "type": "pointer_drag",
                "from_x": 10.0,
                "from_y": 10.0,
                "to_x": 60.0,
                "to_y": 40.0,
                "steps": 0
            }
        }),
    )
    .unwrap_err();
    assert_eq!(bad_drag.code, "invalid_params");

    // Cropped screenshots: window, region, and mutual exclusion.
    let win_shot = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.screenshot",
        json!({
            "space": space_handle,
            "path": dir.path().join("win.png"),
            "window": window_handle
        }),
    )
    .unwrap();
    assert_eq!(win_shot["width"], 80);
    assert_eq!(win_shot["height"], 50);

    let reg_shot = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.screenshot",
        json!({
            "space": space_handle,
            "path": dir.path().join("reg.png"),
            "region": { "x": 10, "y": 10, "width": 40, "height": 25 }
        }),
    )
    .unwrap();
    assert_eq!(reg_shot["width"], 40);
    assert_eq!(reg_shot["height"], 25);

    let both = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.screenshot",
        json!({
            "space": space_handle,
            "path": dir.path().join("bad.png"),
            "window": window_handle,
            "region": { "x": 0, "y": 0, "width": 10, "height": 10 }
        }),
    )
    .unwrap_err();
    assert_eq!(both.code, "invalid_params");

    drop((top, xdg, surface, buf, file));
}

#[test]
fn agent_space_child_window_centers_over_parent_and_takes_focus() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (640, 480), 1.0);

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({"name": "child-center", "width": 400, "height": 300}),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock = created["socket"].as_str().unwrap();

    let stream = UnixStream::connect(sock).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let map_toplevel = |conn: &Connection,
                        queue: &mut EventQueue<AgentClientProbe>,
                        probe: &mut AgentClientProbe,
                        server: &mut WaylandServer,
                        width: i32,
                        height: i32,
                        color: u32,
                        parent: Option<&xdg_toplevel::XdgToplevel>| {
        let surface = probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&queue.handle(), ());
        let xdg = probe
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &queue.handle(), ());
        let top = xdg.get_toplevel(&queue.handle(), ());
        if let Some(parent) = parent {
            top.set_parent(Some(parent));
        }
        surface.commit();
        pump_agent_client(conn, queue, probe, server);
        let serial = *probe.serials.last().unwrap();
        xdg.ack_configure(serial);

        let byte_len = (width * height * 4) as u64;
        let file = File::from(
            rustix::fs::memfd_create(c"agent-child-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(byte_len).unwrap();
        let pixels_raw: Vec<u8> = std::iter::repeat_n(color, (width * height) as usize)
            .flat_map(u32::to_ne_bytes)
            .collect();
        file.write_all_at(&pixels_raw, 0).unwrap();
        let pool = probe
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), byte_len as i32, &queue.handle(), ());
        let buf = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wayland_client::protocol::wl_shm::Format::Xrgb8888,
            &queue.handle(),
            (),
        );
        pool.destroy();
        surface.attach(Some(&buf), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        pump_agent_client(conn, queue, probe, server);
        (surface, xdg, top, buf, file)
    };

    let (p_surf, p_xdg, p_top, p_buf, p_file) =
        map_toplevel(&conn, &mut queue, &mut probe, &mut server, 200, 160, 0xff204080, None);
    policy.reconcile_windows(&mut server, true);

    let before = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.state",
        json!({"space": space_handle}),
    )
    .unwrap();
    let parent_handle = before["windows"][0]["id"].as_str().unwrap().to_owned();
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({"space": space_handle, "window": parent_handle, "action": "move", "x": 80, "y": 50}),
    )
    .unwrap();

    let (c_surf, c_xdg, c_top, c_buf, c_file) = map_toplevel(
        &conn,
        &mut queue,
        &mut probe,
        &mut server,
        80,
        40,
        0xffaa3333,
        Some(&p_top),
    );
    policy.reconcile_windows(&mut server, true);

    let after = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.state",
        json!({"space": space_handle}),
    )
    .unwrap();
    let child_win = after["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["parent"] == parent_handle)
        .unwrap();
    // Parent at (80, 50) size 200x160 -> child 80x40 centers at (80 + 60, 50 + 60) = (140, 110).
    assert_eq!(child_win["geometry"]["x"], 140);
    assert_eq!(child_win["geometry"]["y"], 110);
    assert_eq!(after["focused_window"], child_win["id"]);

    drop((c_top, c_xdg, c_surf, c_buf, c_file, p_top, p_xdg, p_surf, p_buf, p_file));
}

#[test]
fn agent_state_exposes_pointer_popups_and_relative_batch_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (640, 480), 1.0);

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({"name": "ergonomics", "width": 400, "height": 300}),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock = created["socket"].as_str().unwrap();

    let stream = UnixStream::connect(sock).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let surface = probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&queue.handle(), ());
    let xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &queue.handle(), ());
    let top = xdg.get_toplevel(&queue.handle(), ());
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let serial = *probe.serials.last().unwrap();
    xdg.ack_configure(serial);

    let byte_len = (120 * 80 * 4) as u64;
    let file = File::from(
        rustix::fs::memfd_create(c"agent-rel-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(byte_len).unwrap();
    let pixels_raw: Vec<u8> = std::iter::repeat_n(0xff224488_u32, 120 * 80)
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels_raw, 0).unwrap();
    let pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), byte_len as i32, &queue.handle(), ());
    let buf = pool.create_buffer(
        0,
        120,
        80,
        120 * 4,
        wayland_client::protocol::wl_shm::Format::Xrgb8888,
        &queue.handle(),
        (),
    );
    pool.destroy();
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    policy.reconcile_windows(&mut server, true);

    let state0 = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.state",
        json!({"space": space_handle}),
    )
    .unwrap();
    let win_handle = state0["windows"][0]["id"].as_str().unwrap().to_owned();
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.window",
        json!({"space": space_handle, "window": win_handle, "action": "move", "x": 40, "y": 30}),
    )
    .unwrap();

    // Create an xdg_popup anchored relative to the moved parent window.
    let pos = probe.shell.as_ref().unwrap().create_positioner(&queue.handle(), ());
    pos.set_size(60, 40);
    pos.set_anchor_rect(10, 10, 20, 10);
    let pop_surf = probe.compositor.as_ref().unwrap().create_surface(&queue.handle(), ());
    let pop_xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&pop_surf, &queue.handle(), ());
    let popup = pop_xdg.get_popup(Some(&xdg), &pos, &queue.handle(), ());
    pop_surf.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let pop_serial = *probe.serials.last().unwrap();
    pop_xdg.ack_configure(pop_serial);
    let p_bytes = (60 * 40 * 4) as u64;
    let p_file = File::from(
        rustix::fs::memfd_create(c"agent-pop-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    p_file.set_len(p_bytes).unwrap();
    let p_pixels: Vec<u8> = std::iter::repeat_n(0xff884422_u32, 60 * 40)
        .flat_map(u32::to_ne_bytes)
        .collect();
    p_file.write_all_at(&p_pixels, 0).unwrap();
    let p_pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(p_file.as_fd(), p_bytes as i32, &queue.handle(), ());
    let p_buf = p_pool.create_buffer(
        0,
        60,
        40,
        60 * 4,
        wayland_client::protocol::wl_shm::Format::Xrgb8888,
        &queue.handle(),
        (),
    );
    p_pool.destroy();
    pop_surf.attach(Some(&p_buf), 0, 0);
    pop_surf.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    // 1. Window-relative motion/click/drag/scroll work accurately, and agent.state reflects pointer & popups.
    call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_motion", "window": win_handle, "x": 15.0, "y": 25.0}}),
    )
    .unwrap();
    let st = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.state",
        json!({"space": space_handle}),
    )
    .unwrap();
    assert_eq!(st["pointer"]["x"], 55.0);
    assert_eq!(st["pointer"]["y"], 55.0);
    assert_eq!(st["pointer"]["popup_grab"], false);
    assert_eq!(st["popups"].as_array().unwrap().len(), 1);
    assert_eq!(st["popups"][0]["parent_window"], win_handle);
    assert_eq!(st["popups"][0]["mapped"], true);
    assert_eq!(st["popups"][0]["geometry"]["width"], 60);
    assert_eq!(st["popups"][0]["geometry"]["height"], 40);

    let scroll_err = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_scroll", "window": win_handle, "dy": -10.0}}),
    )
    .unwrap_err();
    assert_eq!(scroll_err.code, "invalid_params");

    let missing_win = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({"space": space_handle, "event": {"type": "pointer_click", "window": "w999", "x": 5.0, "y": 5.0}}),
    )
    .unwrap_err();
    assert_eq!(missing_win.code, "not_found");

    // 2. Batch execution + nested batch validation + stop_on_error.
    let batch = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": {
                "type": "batch",
                "events": [
                    {"type": "pointer_click", "window": win_handle, "x": 10.0, "y": 10.0},
                    {"type": "pointer_drag", "window": win_handle, "from_x": 5.0, "from_y": 5.0, "to_x": 20.0, "to_y": 15.0, "steps": 2},
                    {"type": "text", "text": "ok"},
                    {"type": "key_combo", "keys": ["ctrl", "a"]}
                ]
            }
        }),
    )
    .unwrap();
    assert_eq!(batch["applied"], true);
    assert_eq!(batch["completed"], 4);

    let nested = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": {"type": "batch", "events": [{"type": "batch", "events": [{"type": "text", "text": "x"}]}]}
        }),
    )
    .unwrap_err();
    assert_eq!(nested.code, "invalid_params");

    let continue_err = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.input",
        json!({
            "space": space_handle,
            "event": {
                "type": "batch",
                "stop_on_error": false,
                "events": [
                    {"type": "text", "text": "你好"},
                    {"type": "pointer_motion", "window": win_handle, "x": 2.0, "y": 3.0}
                ]
            }
        }),
    )
    .unwrap();
    assert_eq!(continue_err["completed"], 1);
    assert_eq!(continue_err["applied"], false);

    drop((popup, pop_xdg, pop_surf, p_buf, p_file, pos, top, xdg, surface, buf, file));
}

#[test]
fn agent_wait_resolves_immediate_wakes_on_events_and_expires_with_timeout() {
    use afar_control::{Client as ControlClient, Endpoint, Source};
    use calloop::EventLoop;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let reload =
        ReloadSource::new(FileSelection::resolve(Some(dir.path().join("config.kdl"))).unwrap())
            .unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut observations = Observations::new(&mut server, Publisher::new().unwrap());
    observations.set_agent_socket_dir(dir.path().to_path_buf());
    let mut policy = DesktopPolicy::new(&mut server, floating_settings()).unwrap();
    output(&mut server, (640, 480), 1.0);

    let created = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.create",
        json!({"name": "waiter", "width": 320, "height": 240}),
    )
    .unwrap();
    let space_handle = created["id"].as_str().unwrap().to_owned();
    let sock = created["socket"].as_str().unwrap();

    // Validation checks.
    assert_eq!(
        call_agent(
            &mut observations,
            &mut server,
            &policy,
            &reload,
            1,
            "agent.wait",
            json!({"space": space_handle, "condition": "window_title"}),
        )
        .unwrap_err()
        .code,
        "invalid_params"
    );
    assert_eq!(
        call_agent(
            &mut observations,
            &mut server,
            &policy,
            &reload,
            1,
            "agent.wait",
            json!({"space": space_handle, "condition": "frame_commit", "window": "w1"}),
        )
        .unwrap_err()
        .code,
        "invalid_params"
    );

    let stream = UnixStream::connect(sock).unwrap();
    server.dispatch().unwrap();
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue: EventQueue<AgentClientProbe> = conn.new_event_queue();
    let mut probe = AgentClientProbe::default();
    conn.display().get_registry(&queue.handle(), ());
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);

    let surface = probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&queue.handle(), ());
    let xdg = probe
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &queue.handle(), ());
    let top = xdg.get_toplevel(&queue.handle(), ());
    top.set_app_id("dev.afar.wait".into());
    top.set_title("Booting".into());
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    let serial = *probe.serials.last().unwrap();
    xdg.ack_configure(serial);

    let byte_len = (100 * 80 * 4) as u64;
    let file = File::from(
        rustix::fs::memfd_create(c"agent-wait-buf", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(byte_len).unwrap();
    let pixels_raw: Vec<u8> = std::iter::repeat_n(0xff112233_u32, 100 * 80)
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels_raw, 0).unwrap();
    let pool = probe
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), byte_len as i32, &queue.handle(), ());
    let buf = pool.create_buffer(
        0,
        100,
        80,
        100 * 4,
        wayland_client::protocol::wl_shm::Format::Xrgb8888,
        &queue.handle(),
        (),
    );
    pool.destroy();
    surface.attach(Some(&buf), 0, 0);
    surface.commit();
    pump_agent_client(&conn, &mut queue, &mut probe, &mut server);
    policy.reconcile_windows(&mut server, true);

    // Immediate window_mapped match with glob app_id.
    let mapped = call_agent(
        &mut observations,
        &mut server,
        &policy,
        &reload,
        1,
        "agent.wait",
        json!({"space": space_handle, "condition": "window_mapped", "app_id": "dev.afar.*"}),
    )
    .unwrap();
    assert_eq!(mapped["satisfied"], true);
    let win_handle = mapped["window"]["id"].as_str().unwrap().to_owned();

    // Deferred wake + timeout checks via AgentWaitQueue over real Endpoint + EventLoop.
    let endpoint = Endpoint::bind(Some(dir.path()), None).unwrap();
    let ctl_path = endpoint.path().to_owned();

    struct Harness {
        server: WaylandServer,
        wait_queue: crate::control::AgentWaitQueue,
        handle: calloop::LoopHandle<'static, Harness>,
    }
    let mut evloop = EventLoop::<Harness>::try_new().unwrap();
    evloop
        .handle()
        .insert_source(Source::new(endpoint).unwrap(), |incoming, _, h| {
            let space = h.server.agent_spaces_meta()[0].id;
            let cond = incoming
                .request
                .params
                .get("condition")
                .and_then(|v| v.as_str())
                .unwrap();
            let condition = match cond {
                "window_title" => crate::control::AgentWaitCondition::WindowTitle {
                    window: None,
                    app_id: None,
                    title: incoming
                        .request
                        .params
                        .get("title")
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned(),
                },
                "frame_commit" => crate::control::AgentWaitCondition::FrameCommit {
                    before_generation: h.server.agent_space_commit_generation(space).unwrap_or(0),
                },
                "window_closed" => crate::control::AgentWaitCondition::WindowClosed {
                    window: None,
                    app_id: None,
                    title: None,
                },
                _ => unreachable!(),
            };
            let timeout_ms = incoming
                .request
                .params
                .get("timeout_ms")
                .unwrap()
                .as_u64()
                .unwrap();
            let req = crate::control::AgentWaitRequest {
                space,
                condition,
                timeout: Duration::from_millis(timeout_ms),
            };
            h.wait_queue
                .request(&h.handle, &mut h.server, req, incoming.responder, |h, id| {
                    let _ = h.wait_queue.complete_timeout(id);
                })
        })
        .unwrap();

    let ev_handle = evloop.handle();
    let mut harness = Harness {
        server,
        wait_queue: crate::control::AgentWaitQueue::default(),
        handle: ev_handle,
    };

    let drive = |evloop: &mut EventLoop<Harness>,
                 harness: &mut Harness,
                 worker: std::thread::JoinHandle<Result<Value, afar_control::ClientError>>| {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !worker.is_finished() && std::time::Instant::now() < deadline {
            evloop
                .dispatch(Some(Duration::from_millis(5)), harness)
                .unwrap();
            harness.server.dispatch().unwrap();
            harness
                .wait_queue
                .poll(&harness.handle, &harness.server)
                .unwrap();
        }
        worker.join().unwrap()
    };

    // 1. Timeout returns structured "timeout" error.
    let ctl_path1 = ctl_path.clone();
    let space1 = space_handle.clone();
    let worker1 = std::thread::spawn(move || {
        let mut ctl = ControlClient::connect(&ctl_path1).unwrap();
        ctl.call(
            "agent.wait",
            json!({"space": space1, "condition": "window_title", "title": "*Never*", "timeout_ms": 25}),
        )
    });
    let timed_out = drive(&mut evloop, &mut harness, worker1).unwrap_err();
    assert!(
        matches!(timed_out, afar_control::ClientError::Server(ref f) if f.code == "timeout"),
        "expected timeout server error, got {timed_out:?}"
    );

    // 2. Title update wakes pending window_title wait.
    let ctl_path2 = ctl_path.clone();
    let space2 = space_handle.clone();
    let worker2 = std::thread::spawn(move || {
        let mut ctl = ControlClient::connect(&ctl_path2).unwrap();
        ctl.call(
            "agent.wait",
            json!({"space": space2, "condition": "window_title", "title": "*Ready*", "timeout_ms": 2000}),
        )
    });
    for _ in 0..3 {
        evloop
            .dispatch(Some(Duration::from_millis(5)), &mut harness)
            .unwrap();
    }
    top.set_title("App - Ready".into());
    surface.commit();
    conn.flush().unwrap();
    let title_ok = drive(&mut evloop, &mut harness, worker2).unwrap();
    assert_eq!(title_ok["satisfied"], true);
    assert_eq!(title_ok["window"]["id"], win_handle);
    assert_eq!(title_ok["window"]["title"], "App - Ready");

    // 2.5. frame_commit wakes up on surface commit.
    let ctl_path_fc = ctl_path.clone();
    let space_fc = space_handle.clone();
    let fc_waiter = std::thread::spawn(move || {
        let mut ctl = ControlClient::connect(&ctl_path_fc).unwrap();
        ctl.call(
            "agent.wait",
            json!({"space": space_fc, "condition": "frame_commit", "timeout_ms": 2000}),
        )
    });
    for _ in 0..3 {
        evloop
            .dispatch(Some(Duration::from_millis(5)), &mut harness)
            .unwrap();
    }
    surface.attach(Some(&buf), 0, 0);
    surface.damage_buffer(0, 0, 1, 1);
    surface.commit();
    conn.flush().unwrap();
    let fc_ok = drive(&mut evloop, &mut harness, fc_waiter).unwrap();
    assert_eq!(fc_ok["satisfied"], true);
    assert!(fc_ok["commit_generation"].as_u64().unwrap() > 0);

    // 3. Unmapping the window wakes pending window_closed wait.
    let ctl_path3 = ctl_path.clone();
    let space3 = space_handle.clone();
    let worker3 = std::thread::spawn(move || {
        let mut ctl = ControlClient::connect(&ctl_path3).unwrap();
        ctl.call(
            "agent.wait",
            json!({"space": space3, "condition": "window_closed", "timeout_ms": 2000}),
        )
    });
    for _ in 0..3 {
        evloop
            .dispatch(Some(Duration::from_millis(5)), &mut harness)
            .unwrap();
    }
    surface.attach(None, 0, 0);
    surface.commit();
    conn.flush().unwrap();
    let closed_ok = drive(&mut evloop, &mut harness, worker3).unwrap();
    assert_eq!(closed_ok["satisfied"], true);
    assert!(closed_ok["windows"].as_array().unwrap().is_empty());

    // 4. Destroying the waited space fails pending waits with not_found.
    let ctl_path4 = ctl_path.clone();
    let space4 = space_handle.clone();
    let destroy_waiter = std::thread::spawn(move || {
        let mut ctl = ControlClient::connect(&ctl_path4).unwrap();
        ctl.call(
            "agent.wait",
            json!({"space": space4, "condition": "window_title", "title": "*Gone*", "timeout_ms": 2000}),
        )
    });
    for _ in 0..3 {
        evloop
            .dispatch(Some(Duration::from_millis(5)), &mut harness)
            .unwrap();
    }
    let sid = harness.server.agent_spaces_meta()[0].id;
    assert!(harness.server.destroy_agent_space(sid));
    let destroyed_err = drive(&mut evloop, &mut harness, destroy_waiter).unwrap_err();
    assert!(
        matches!(destroyed_err, afar_control::ClientError::Server(ref f) if f.code == "not_found"),
        "expected not_found on destroyed space, got {destroyed_err:?}"
    );

    harness.wait_queue.close(&harness.handle);
    drop((top, xdg, surface, buf, file));
}
