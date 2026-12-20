use std::{
    collections::HashSet,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use smithay::backend::input::{AxisSource, ButtonState, InputTime, KeyState};
use smithay::input::keyboard::Keycode;
use wayland_client::{
    Connection, Dispatch, QueueHandle, event_created_child,
    protocol::{
        wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard,
        wl_output, wl_pointer, wl_registry, wl_seat,
    },
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};

use super::scene::{Canvas, solid};
use super::*;

#[derive(Default)]
struct DataManagerOnly {
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
}
type ClipboardRegistry = Arc<Mutex<DataManagerOnly>>;

impl Dispatch<wl_registry::WlRegistry, ClipboardRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &ClipboardRegistry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_data_device_manager"
        {
            data.lock().unwrap().manager = Some(registry.bind(name, version.min(3), qh, ()));
        }
    }
}

#[derive(Default)]
struct RegistrySnapshot {
    interfaces: HashSet<String>,
    seat_names: Vec<String>,
    output_names: Vec<String>,
    output_refreshes: Vec<i32>,
}
type AgentRegistry = Arc<Mutex<RegistrySnapshot>>;

#[derive(Default)]
struct SeatNameCollector(AgentRegistry);

#[derive(Default)]
struct OutputNameCollector(AgentRegistry);

impl Dispatch<wl_registry::WlRegistry, AgentRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &AgentRegistry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            data.lock().unwrap().interfaces.insert(interface.clone());
            match interface.as_str() {
                "wl_seat" => {
                    let _seat: wl_seat::WlSeat =
                        registry.bind(name, version.min(9), qh, SeatNameCollector(data.clone()));
                }
                "wl_output" => {
                    let _output: wl_output::WlOutput =
                        registry.bind(name, version.min(4), qh, OutputNameCollector(data.clone()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, SeatNameCollector> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        data: &SeatNameCollector,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Name { name } = event {
            data.0.lock().unwrap().seat_names.push(name);
        }
    }
}

impl Dispatch<wl_output::WlOutput, OutputNameCollector> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        data: &OutputNameCollector,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Name { name } => {
                data.0.lock().unwrap().output_names.push(name);
            }
            wl_output::Event::Mode { refresh, .. } => {
                data.0.lock().unwrap().output_refreshes.push(refresh);
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct AgentDeviceState {
    selection: Option<wl_data_offer::WlDataOffer>,
}
type AgentDeviceLog = Arc<Mutex<AgentDeviceState>>;

#[derive(Default)]
struct AgentOfferState {
    mimes: Vec<String>,
}
type AgentOfferLog = Arc<Mutex<AgentOfferState>>;

#[derive(Default)]
struct AgentSourceState {
    sends: Vec<(String, std::os::fd::OwnedFd)>,
}
type AgentSourceLog = Arc<Mutex<AgentSourceState>>;

impl Dispatch<wl_data_device::WlDataDevice, AgentDeviceLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        data: &AgentDeviceLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            data.lock().unwrap().selection = id;
        }
    }

    event_created_child!(Probe, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, AgentOfferLog::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, AgentOfferLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        data: &AgentOfferLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            data.lock().unwrap().mimes.push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, AgentSourceLog> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        data: &AgentSourceLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_source::Event::Send { mime_type, fd } = event {
            data.lock().unwrap().sends.push((mime_type, fd));
        }
    }
}

fn connect_agent_socket(server: &mut WaylandServer, sock_path: &Path) -> TestClient {
    let mut existing = HashSet::new();
    server
        .display
        .handle()
        .backend_handle()
        .with_all_clients(|id| {
            existing.insert(id);
        });
    let stream = UnixStream::connect(sock_path).unwrap();
    server.accept_agent_space_clients().unwrap();
    let mut new_id = None;
    server
        .display
        .handle()
        .backend_handle()
        .with_all_clients(|id| {
            if !existing.contains(&id) {
                new_id = Some(id);
            }
        });
    let id = new_id.expect("agent socket connection created a server client");
    let data = Arc::downgrade(
        &server
            .display
            .handle()
            .backend_handle()
            .get_client_data(id.clone())
            .unwrap(),
    );
    let connection = Connection::from_socket(stream.try_clone().unwrap()).unwrap();
    let queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());
    let mut client = TestClient {
        connection,
        queue,
        probe: Probe::default(),
        socket: stream,
        id,
        data,
        server_socket: PathBuf::new(),
    };
    client.sync(server);
    client
}

fn inspect_registry(client: &mut TestClient, server: &mut WaylandServer) -> AgentRegistry {
    let snapshot = AgentRegistry::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), snapshot.clone());
    client.sync(server);
    client.sync(server);
    snapshot
}

fn clipboard_pair(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_device::WlDataDevice,
    AgentDeviceLog,
    wayland_client::protocol::wl_keyboard::WlKeyboard,
    keyboard::Events,
) {
    let reg = ClipboardRegistry::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), reg.clone());
    client.sync(server);
    let manager = reg.lock().unwrap().manager.clone().unwrap();
    let log = AgentDeviceLog::default();
    let device = manager.get_data_device(
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        log.clone(),
    );
    let (keyboard, keys) = keyboard::bind(client, server);
    (manager, device, log, keyboard, keys)
}

fn read_offer(
    offer: &wl_data_offer::WlDataOffer,
    mime: &str,
    receiver: &mut TestClient,
    sender: &mut TestClient,
    source_log: &AgentSourceLog,
    server: &mut WaylandServer,
    payload: &[u8],
) -> Vec<u8> {
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive(mime.into(), writer.as_fd());
    drop(writer);
    receiver.sync(server);
    sender.sync(server);
    let (requested, fd) = source_log.lock().unwrap().sends.pop().unwrap();
    assert_eq!(requested, mime);
    let mut pipe = File::from(fd);
    pipe.write_all(payload).unwrap();
    drop(pipe);
    let mut actual = Vec::new();
    reader.read_to_end(&mut actual).unwrap();
    actual
}

fn setup_server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (120, 80).into(),
            location: (0, 0).into(),
            scale: 1.0,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    server
}

#[test]
fn socket_birth_attribution_isolates_registries_and_outputs_per_agent_space() {
    let mut server = setup_server();
    let agent_a = server.create_agent_space_with_output("agent-a", (120, 80).into(), 1.0);
    let agent_b = server.create_agent_space_with_output("agent-b", (120, 80).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock_a = dir.path().join("agent-a.sock");
    let sock_b = dir.path().join("agent-b.sock");
    server
        .bind_agent_space_socket(agent_a, sock_a.clone())
        .unwrap();
    server
        .bind_agent_space_socket(agent_b, sock_b.clone())
        .unwrap();

    let mut client_a = connect_agent_socket(&mut server, &sock_a);
    let mut client_b = connect_agent_socket(&mut server, &sock_b);

    let win_a = Native::new(&client_a);
    let buf_a = solid(&client_a, (30, 30), 0xff0000ff);
    win_a.map(&mut client_a, &mut server, &buf_a);
    let id_a = win_a.id(&server, &client_a);

    let win_b = Native::new(&client_b);
    let buf_b = solid(&client_b, (30, 30), 0xff00ff00);
    win_b.map(&mut client_b, &mut server, &buf_b);
    let id_b = win_b.id(&server, &client_b);

    assert_eq!(server.window(&id_a).unwrap().space(), agent_a);
    assert_eq!(
        server
            .window(&id_a)
            .unwrap()
            .output
            .as_ref()
            .map(|o| o.downgrade()),
        server.agent_space_output(agent_a)
    );
    assert_eq!(server.window(&id_b).unwrap().space(), agent_b);
    assert_eq!(
        server
            .window(&id_b)
            .unwrap()
            .output
            .as_ref()
            .map(|o| o.downgrade()),
        server.agent_space_output(agent_b)
    );

    let mut desktop_probe = TestClient::connect(&mut server);
    let mut probe_a = connect_agent_socket(&mut server, &sock_a);
    let mut probe_b = connect_agent_socket(&mut server, &sock_b);
    let desktop_reg = inspect_registry(&mut desktop_probe, &mut server);
    let reg_a = inspect_registry(&mut probe_a, &mut server);
    let reg_b = inspect_registry(&mut probe_b, &mut server);

    {
        let desktop_snap = desktop_reg.lock().unwrap();
        assert_eq!(desktop_snap.seat_names, vec!["afar-seat0"]);
        assert_eq!(desktop_snap.output_names, vec!["afar-nested-0"]);
        assert!(
            desktop_snap
                .interfaces
                .contains("zwlr_data_control_manager_v1")
        );
        assert!(
            desktop_snap
                .interfaces
                .contains("wp_security_context_manager_v1")
        );
        assert!(desktop_snap.interfaces.contains("zwlr_layer_shell_v1"));
    }

    let expected_seat_a = format!("afar-agent-seat-{}", agent_a.raw());
    let expected_output_a = format!("afar-agent-output-{}", agent_a.raw());
    let expected_seat_b = format!("afar-agent-seat-{}", agent_b.raw());
    let expected_output_b = format!("afar-agent-output-{}", agent_b.raw());

    for (reg, seat_name, output_name) in [
        (&reg_a, &expected_seat_a, &expected_output_a),
        (&reg_b, &expected_seat_b, &expected_output_b),
    ] {
        let snap = reg.lock().unwrap();
        assert_eq!(snap.seat_names, vec![seat_name.clone()]);
        assert_eq!(snap.output_names, vec![output_name.clone()]);
        assert!(!snap.interfaces.contains("zwlr_data_control_manager_v1"));
        assert!(!snap.interfaces.contains("ext_session_lock_manager_v1"));
        assert!(!snap.interfaces.contains("zwlr_layer_shell_v1"));
        assert!(!snap.interfaces.contains("wp_security_context_manager_v1"));
    }
}

#[test]
fn agent_space_renders_offscreen_and_routes_input_and_frames_without_disturbing_desktop() {
    let mut canvas = Canvas::new((120, 80), (0, 0), 1.0);
    let mut agent_canvas = Canvas::new((120, 80), (0, 0), 1.0);
    let mut server = setup_server();
    let desktop_output = server.output_identity().unwrap();
    let agent = server.create_agent_space_with_output("agent-render", (120, 80).into(), 1.0);

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let (_, desktop_ptr_events) = pointer::bind(&mut desktop, &mut server);
    let (_, desktop_kbd_events) = keyboard::bind(&mut desktop, &mut server);
    let desktop_win = Native::new(&desktop);
    let red_buf = solid(&desktop, (40, 40), 0xffff0000);
    desktop_win.map(&mut desktop, &mut server, &red_buf);
    let desktop_id = desktop_win.id(&server, &desktop);
    assert!(server.place_window(&desktop_id, (10, 10).into()));
    assert!(server.set_keyboard_focus(Some(&desktop_id)));
    server.pointer_motion((20.0, 20.0).into(), InputTime::from_millis(10));
    desktop.sync(&mut server);
    let _ = pointer::take(&desktop_ptr_events);
    let _ = keyboard::take(&desktop_kbd_events);

    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let (_, agent_ptr_events) = pointer::bind(&mut agent_client, &mut server);
    let (_, agent_kbd_events) = keyboard::bind(&mut agent_client, &mut server);
    let agent_win = Native::new(&agent_client);
    let blue_buf = solid(&agent_client, (40, 40), 0xff0000ff);
    agent_win.map(&mut agent_client, &mut server, &blue_buf);
    let agent_id = agent_win.id(&server, &agent_client);
    assert!(server.place_window(&agent_id, (10, 10).into()));
    agent_client.sync(&mut server);
    let _ = pointer::take(&agent_ptr_events);
    let _ = keyboard::take(&agent_kbd_events);

    // Inject pointer + keyboard events strictly into the Agent space.
    assert!(server.agent_space_pointer_motion(
        agent,
        (25.0, 25.0).into(),
        InputTime::from_millis(20)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(21),
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(22),
    ));
    assert!(server.agent_space_keyboard_key(
        agent,
        Keycode::new(38),
        KeyState::Pressed,
        InputTime::from_millis(23),
    ));
    assert!(server.agent_space_keyboard_key(
        agent,
        Keycode::new(38),
        KeyState::Released,
        InputTime::from_millis(24),
    ));
    agent_client.sync(&mut server);
    desktop.sync(&mut server);

    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&agent_id));
    assert_eq!(server.keyboard_focus(), Some(&desktop_id));

    let agent_ptr = pointer::take(&agent_ptr_events);
    assert!(
        agent_ptr
            .iter()
            .any(|e| matches!(e, pointer::Event::Enter(..)))
    );
    assert!(agent_ptr.iter().any(|e| matches!(
        e,
        pointer::Event::Button(
            0x110,
            wayland_client::protocol::wl_pointer::ButtonState::Pressed,
            _
        )
    )));
    let agent_kbd = keyboard::take(&agent_kbd_events);
    assert!(
        agent_kbd
            .iter()
            .any(|e| matches!(e, keyboard::Event::Enter(..)))
    );
    assert!(agent_kbd.iter().any(|e| matches!(
        e,
        keyboard::Event::Key(
            30,
            wayland_client::protocol::wl_keyboard::KeyState::Pressed,
            _,
            _
        )
    )));

    // Desktop client saw zero leaked input events.
    assert!(pointer::take(&desktop_ptr_events).is_empty());
    assert!(keyboard::take(&desktop_kbd_events).is_empty());

    // Desktop canvas shows only RED; offscreen agent canvas shows only BLUE.
    let (desktop_pixels, _, _) = canvas.render_on(&server, Some(&desktop_output));
    assert!(desktop_pixels.contains(&0xffff0000));
    assert!(!desktop_pixels.contains(&0xff0000ff));

    let (agent_pixels, damaged) = agent_canvas.draw_agent_space(&server, agent);
    assert!(damaged);
    assert!(agent_pixels.contains(&0xff0000ff));
    assert!(!agent_pixels.contains(&0xffff0000));

    // On-demand frame callback advances the agent window without touching desktop output.
    let frame_done = Arc::new(AtomicBool::new(false));
    agent_win
        .surface
        .frame(&agent_client.queue.handle(), frame_done.clone());
    agent_win.surface.commit();
    agent_client.sync(&mut server);
    assert!(!frame_done.load(Ordering::Relaxed));
    assert!(server.send_agent_space_frame_callbacks(agent, Duration::from_millis(16)) >= 1);
    agent_client.sync(&mut server);
    assert!(frame_done.load(Ordering::Relaxed));
}

#[test]
fn agent_space_clipboard_and_teardown_are_isolated_from_desktop() {
    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-clip", (120, 80).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-clip.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut d1 = TestClient::connect(&mut server);
    let mut d2 = TestClient::connect(&mut server);
    let (d1_mgr, d1_dev, _, _d1_kbd, d1_keys) = clipboard_pair(&mut d1, &mut server);
    let (_d2_mgr, _d2_dev, d2_log, _d2_kbd, _d2_keys) = clipboard_pair(&mut d2, &mut server);

    let d1_win = Native::new(&d1);
    let d1_buf = solid(&d1, (20, 20), 0xffff0000);
    d1_win.map(&mut d1, &mut server, &d1_buf);
    let d1_id = d1_win.id(&server, &d1);
    assert!(server.place_window(&d1_id, (0, 0).into()));

    let d2_win = Native::new(&d2);
    let d2_buf = solid(&d2, (20, 20), 0xff00ff00);
    d2_win.map(&mut d2, &mut server, &d2_buf);
    let d2_id = d2_win.id(&server, &d2);
    assert!(server.place_window(&d2_id, (30, 0).into()));

    let mut a1 = connect_agent_socket(&mut server, &sock);
    let mut a2 = connect_agent_socket(&mut server, &sock);
    let (a1_mgr, a1_dev, _, _a1_kbd, a1_keys) = clipboard_pair(&mut a1, &mut server);
    let (_a2_mgr, _a2_dev, a2_log, _a2_kbd, _a2_keys) = clipboard_pair(&mut a2, &mut server);

    let a1_win = Native::new(&a1);
    let a1_buf = solid(&a1, (20, 20), 0xff0000ff);
    a1_win.map(&mut a1, &mut server, &a1_buf);
    let a1_id = a1_win.id(&server, &a1);
    assert!(server.place_window(&a1_id, (0, 0).into()));

    let a2_win = Native::new(&a2);
    let a2_buf = solid(&a2, (20, 20), 0xffffff00);
    a2_win.map(&mut a2, &mut server, &a2_buf);
    let a2_id = a2_win.id(&server, &a2);
    assert!(server.place_window(&a2_id, (30, 0).into()));

    // Desktop selection by d1.
    assert!(server.set_keyboard_focus(Some(&d1_id)));
    d1.sync(&mut server);
    let d1_serial = d1_keys
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|e| match e {
            keyboard::Event::Enter(_, _, serial) => Some(*serial),
            _ => None,
        })
        .unwrap();
    let d_src_log = AgentSourceLog::default();
    let d_src = d1_mgr.create_data_source(&d1.queue.handle(), d_src_log.clone());
    d_src.offer("text/plain".into());
    d1_dev.set_selection(Some(&d_src), d1_serial);
    d1.sync(&mut server);

    // Agent selection by a1.
    assert!(server.agent_space_focus_window(agent, Some(&a1_id)));
    a1.sync(&mut server);
    let a1_serial = a1_keys
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|e| match e {
            keyboard::Event::Enter(_, _, serial) => Some(*serial),
            _ => None,
        })
        .unwrap();
    let a_src_log = AgentSourceLog::default();
    let a_src = a1_mgr.create_data_source(&a1.queue.handle(), a_src_log.clone());
    a_src.offer("text/plain".into());
    a1_dev.set_selection(Some(&a_src), a1_serial);
    a1.sync(&mut server);

    // Desktop client d2 receives only human-secret.
    assert!(server.set_keyboard_focus(Some(&d2_id)));
    d2.sync(&mut server);
    let d2_offer = d2_log.lock().unwrap().selection.clone().unwrap();
    let d2_bytes = read_offer(
        &d2_offer,
        "text/plain",
        &mut d2,
        &mut d1,
        &d_src_log,
        &mut server,
        b"human-secret",
    );
    assert_eq!(d2_bytes, b"human-secret");

    // Agent client a2 receives only agent-secret.
    assert!(server.agent_space_focus_window(agent, Some(&a2_id)));
    a2.sync(&mut server);
    let a2_offer = a2_log.lock().unwrap().selection.clone().unwrap();
    let a2_bytes = read_offer(
        &a2_offer,
        "text/plain",
        &mut a2,
        &mut a1,
        &a_src_log,
        &mut server,
        b"agent-secret",
    );
    assert_eq!(a2_bytes, b"agent-secret");

    // Clean teardown removes the socket, disconnects agent clients, and preserves desktop state.
    let a1_data = a1.data.clone();
    let a2_data = a2.data.clone();
    assert!(server.destroy_agent_space(agent));
    assert!(!sock.exists());
    assert!(a1_data.upgrade().is_none());
    assert!(a2_data.upgrade().is_none());
    assert!(server.space(agent).is_none());
    assert_eq!(server.keyboard_focus(), Some(&d2_id));
    assert!(server.window(&d2_id).is_some());
}

#[test]
fn agent_view_preview_observe_takeover_rendering_input_and_png_capture() {
    use crate::wayland::AgentViewMode;

    let mut canvas = Canvas::new((120, 80), (0, 0), 1.0);
    let mut server = setup_server();
    let desktop_output = server.output_identity().unwrap();
    let agent = server.create_agent_space_with_output("agent-view", (120, 80).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-view.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let (_, desktop_ptr_events) = pointer::bind(&mut desktop, &mut server);
    let (_, desktop_kbd_events) = keyboard::bind(&mut desktop, &mut server);
    let desktop_win = Native::new(&desktop);
    let red_buf = solid(&desktop, (40, 40), 0xffff0000);
    desktop_win.map(&mut desktop, &mut server, &red_buf);
    let desktop_id = desktop_win.id(&server, &desktop);
    assert!(server.place_window(&desktop_id, (5, 5).into()));
    assert!(server.set_keyboard_focus(Some(&desktop_id)));
    server.pointer_motion((20.0, 20.0).into(), InputTime::from_millis(10));
    desktop.sync(&mut server);
    let _ = pointer::take(&desktop_ptr_events);
    let _ = keyboard::take(&desktop_kbd_events);

    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let (_, agent_ptr_events) = pointer::bind(&mut agent_client, &mut server);
    let (_, agent_kbd_events) = keyboard::bind(&mut agent_client, &mut server);
    let agent_win = Native::new(&agent_client);
    let blue_buf = solid(&agent_client, (60, 60), 0xff0000ff);
    agent_win.map(&mut agent_client, &mut server, &blue_buf);
    let agent_id = agent_win.id(&server, &agent_client);
    assert!(server.place_window(&agent_id, (20, 10).into()));
    agent_client.sync(&mut server);
    let _ = pointer::take(&agent_ptr_events);
    let _ = keyboard::take(&agent_kbd_events);

    // 1. Offscreen PNG capture produces valid 120x80 RGBA PNG containing blue without red.
    let png_path = dir.path().join("agent.png");
    let shot = server
        .capture_agent_space_png(
            agent,
            &png_path,
            true,
            &crate::wayland::AgentScreenshotClip::Full,
        )
        .unwrap();
    assert_eq!((shot.width, shot.height), (120, 80));
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&png_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (120, 80));
    let has_blue = pixels.as_chunks::<4>().0.contains(&[0, 0, 255, 255]);
    let has_red = pixels.as_chunks::<4>().0.contains(&[255, 0, 0, 255]);
    assert!(has_blue && !has_red);

    // 2. Preview (PiP): desktop still shows RED while corner shows BLUE; AI input NOT blocked.
    let view = server
        .set_agent_view(Some(agent), AgentViewMode::Preview, false)
        .unwrap()
        .unwrap();
    assert_eq!(view.mode, AgentViewMode::Preview);
    assert!(!server.agent_space_input_blocked(agent));
    let (pip_pixels, _, _) = canvas.render_on(&server, Some(&desktop_output));
    assert!(pip_pixels.contains(&0xffff0000));
    assert!(pip_pixels.contains(&0xff0000ff));

    // 3. Observe (non-fullscreen centered stage): shows BLUE and dims RED behind stage; AI input NOT blocked.
    server
        .set_agent_view(Some(agent), AgentViewMode::Observe, false)
        .unwrap();
    assert!(!server.agent_space_input_blocked(agent));
    let (obs_pixels, _, _) = canvas.render_on(&server, Some(&desktop_output));
    assert!(obs_pixels.contains(&0xff0000ff));
    assert!(!obs_pixels.contains(&0xffff0000));
    // Built-in Observe lets Escape and outside-stage clicks detach back to Detached.
    server.pointer_motion((2.0, 2.0).into(), InputTime::from_millis(40));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(41));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(42));
    assert!(server.agent_view().is_none());

    // Pressing Escape also detaches Observe cleanly.
    server
        .set_agent_view(Some(agent), AgentViewMode::Observe, false)
        .unwrap();
    server.keyboard_key(
        Keycode::new(9),
        KeyState::Pressed,
        InputTime::from_millis(45),
    );
    server.keyboard_key(
        Keycode::new(9),
        KeyState::Released,
        InputTime::from_millis(46),
    );
    assert!(server.agent_view().is_none());

    // 4. Takeover (exclusive): blocks AI input, leaves desktop pointer, and routes physical mouse/key to Agent Space only.
    server
        .set_agent_view(Some(agent), AgentViewMode::Takeover, true)
        .unwrap();
    assert!(server.agent_space_input_blocked(agent));
    desktop.sync(&mut server);
    let _ = pointer::take(&desktop_ptr_events);
    let _ = keyboard::take(&desktop_kbd_events);
    server.pointer_motion((40.0, 30.0).into(), InputTime::from_millis(50));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(51));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(52));
    server.keyboard_key(
        Keycode::new(38),
        KeyState::Pressed,
        InputTime::from_millis(53),
    );
    server.keyboard_key(
        Keycode::new(38),
        KeyState::Released,
        InputTime::from_millis(54),
    );
    agent_client.sync(&mut server);
    desktop.sync(&mut server);
    assert!(
        pointer::take(&agent_ptr_events)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(0x110, _, _)))
    );
    assert!(
        keyboard::take(&agent_kbd_events)
            .iter()
            .any(|e| matches!(e, keyboard::Event::Key(30, _, _, _)))
    );
    assert!(pointer::take(&desktop_ptr_events).is_empty());
    assert!(keyboard::take(&desktop_kbd_events).is_empty());

    // 5. Shared takeover allows co-operation (input NOT blocked), Detach restores RED desktop.
    server
        .set_agent_view(Some(agent), AgentViewMode::Takeover, false)
        .unwrap();
    assert!(!server.agent_space_input_blocked(agent));
    server
        .set_agent_view(None, AgentViewMode::Detached, false)
        .unwrap();
    let (restored, _, _) = canvas.render_on(&server, Some(&desktop_output));
    assert!(restored.contains(&0xffff0000));
    assert!(!restored.contains(&0xff0000ff));
}

#[test]
fn agent_space_lifetime_owner_disconnect_and_idle_timeout_with_view_protection() {
    use crate::wayland::{AgentSpaceLifetime, AgentViewMode};

    let mut server = setup_server();
    let owner_space = server.create_agent_space("owned");
    server.set_agent_space_lifetime(owner_space, AgentSpaceLifetime::OwnerConnection(7), None);

    let idle_space = server.create_agent_space("idle");
    server.set_agent_space_lifetime(idle_space, AgentSpaceLifetime::Manual, Some(2));
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("idle.sock");
    server
        .bind_agent_space_socket(idle_space, sock.clone())
        .unwrap();

    let mut client = connect_agent_socket(&mut server, &sock);
    let win = Native::new(&client);
    let buf = solid(&client, (20, 20), 0xff112233);
    win.map(&mut client, &mut server, &buf);

    let now = std::time::Instant::now();
    // Connection 7 alive -> owner_space stays; idle_space has a mapped window -> stays even at +10s.
    let retired =
        server.retire_expired_agent_spaces(now + Duration::from_secs(10), |conn| conn == 7);
    assert!(retired.is_empty());

    // Connection 7 drops -> owner_space retires; idle_space unmapped while viewed stays protected.
    win.surface.attach(None, 0, 0);
    win.surface.commit();
    client.sync(&mut server);
    server
        .set_agent_view(Some(idle_space), AgentViewMode::Preview, false)
        .unwrap();
    let retired = server.retire_expired_agent_spaces(now + Duration::from_secs(10), |_| false);
    assert_eq!(retired, vec![owner_space]);
    assert!(server.space(owner_space).is_none());
    assert!(server.space(idle_space).is_some());

    // Detach view and elapse timeout -> idle_space retires and removes its socket.
    server
        .set_agent_view(None, AgentViewMode::Detached, false)
        .unwrap();
    let later = std::time::Instant::now() + Duration::from_secs(3);
    let retired = server.retire_expired_agent_spaces(later, |_| false);
    assert_eq!(retired, vec![idle_space]);
    assert!(server.space(idle_space).is_none());
    assert!(!sock.exists());
}

#[derive(Default)]
struct AgentTextInputMgrSlot {
    seat: Mutex<Option<wl_seat::WlSeat>>,
    mgr: Mutex<Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>>,
}
type AgentTextInputMgrBind = Arc<AgentTextInputMgrSlot>;

impl Dispatch<wl_registry::WlRegistry, AgentTextInputMgrBind> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        slot: &AgentTextInputMgrBind,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_seat" {
                *slot.seat.lock().unwrap() = Some(registry.bind(name, version.min(9), qh, ()));
            } else if interface == "zwp_text_input_manager_v3" {
                *slot.mgr.lock().unwrap() = Some(registry.bind(name, version.min(1), qh, ()));
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum AgentTextEvent {
    Enter(u32),
    Leave(u32),
    Commit(Option<String>),
    Done(u32),
}

#[derive(Default)]
struct AgentTextInputEvents(Mutex<Vec<AgentTextEvent>>);
type AgentTextInputLog = Arc<AgentTextInputEvents>;

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, AgentTextInputLog> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        log: &AgentTextInputLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => log
                .0
                .lock()
                .unwrap()
                .push(AgentTextEvent::Enter(surface.id().protocol_id())),
            zwp_text_input_v3::Event::Leave { surface } => log
                .0
                .lock()
                .unwrap()
                .push(AgentTextEvent::Leave(surface.id().protocol_id())),
            zwp_text_input_v3::Event::CommitString { text } => {
                log.0.lock().unwrap().push(AgentTextEvent::Commit(text))
            }
            zwp_text_input_v3::Event::Done { serial } => {
                log.0.lock().unwrap().push(AgentTextEvent::Done(serial))
            }
            _ => {}
        }
    }
}

fn bind_text_input_manager(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> (
    wl_seat::WlSeat,
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
) {
    let slot = AgentTextInputMgrBind::default();
    let _reg = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), slot.clone());
    client.sync(server);
    let seat = slot.seat.lock().unwrap().take().unwrap();
    let mgr = slot.mgr.lock().unwrap().take().unwrap();
    (seat, mgr)
}

#[test]
fn agent_space_text_input_key_combo_and_pointer_scroll_stay_isolated_from_desktop() {
    use crate::wayland::{OperationError, agent_space::ascii_to_evdev};

    // Printable ASCII 0x20..=0x7e plus \n and \t map cleanly; non-ASCII returns None.
    for code in 0x20u8..=0x7e {
        assert!(
            ascii_to_evdev(code as char).is_some(),
            "missing ASCII {code}"
        );
    }
    assert!(ascii_to_evdev('\n').is_some());
    assert!(ascii_to_evdev('\t').is_some());
    assert!(ascii_to_evdev('你').is_none());
    assert!(ascii_to_evdev('\0').is_none());

    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-input", (160, 120).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-input.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    // Desktop client window + seat listeners stay untouched.
    let mut desktop = TestClient::connect(&mut server);
    let (d_kbd, d_kbd_events) = keyboard::bind(&mut desktop, &mut server);
    let (d_ptr, d_ptr_events) = pointer::bind(&mut desktop, &mut server);
    let (d_seat, d_ti_mgr) = bind_text_input_manager(&mut desktop, &mut server);
    let d_ti_log = AgentTextInputLog::default();
    let _d_ti = d_ti_mgr.get_text_input(&d_seat, &desktop.queue.handle(), d_ti_log.clone());
    let d_win = Native::new(&desktop);
    let d_buf = solid(&desktop, (40, 40), 0xffff0000);
    d_win.map(&mut desktop, &mut server, &d_buf);
    let d_id = d_win.id(&server, &desktop);
    assert!(server.place_window(&d_id, (0, 0).into()));
    assert!(server.set_keyboard_focus(Some(&d_id)));
    desktop.sync(&mut server);
    let _ = keyboard::take(&d_kbd_events);
    let _ = pointer::take(&d_ptr_events);
    d_ti_log.0.lock().unwrap().clear();

    // Agent Space client window + pointer/keyboard/text-input.
    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let (a_kbd, a_kbd_events) = keyboard::bind(&mut agent_client, &mut server);
    let (a_ptr, a_ptr_events) = pointer::bind(&mut agent_client, &mut server);
    let (a_seat, a_ti_mgr) = bind_text_input_manager(&mut agent_client, &mut server);
    let a_ti_log = AgentTextInputLog::default();
    let a_ti = a_ti_mgr.get_text_input(&a_seat, &agent_client.queue.handle(), a_ti_log.clone());
    let a_win = Native::new(&agent_client);
    let a_buf = solid(&agent_client, (80, 80), 0xff00ff00);
    a_win.map(&mut agent_client, &mut server, &a_buf);
    let a_id = a_win.id(&server, &agent_client);
    assert!(server.place_window(&a_id, (0, 0).into()));
    agent_client.sync(&mut server);

    // 1. Text before focus fails with BlockedTarget.
    assert_eq!(
        server.agent_space_commit_text(agent, "hello", InputTime::from_millis(1)),
        Err(OperationError::BlockedTarget)
    );

    // Focus agent window and enable text-input-v3.
    assert!(server.agent_space_focus_window(agent, Some(&a_id)));
    agent_client.sync(&mut server);
    a_ti.enable();
    a_ti.commit();
    agent_client.sync(&mut server);
    a_ti_log.0.lock().unwrap().clear();
    let _ = keyboard::take(&a_kbd_events);

    // 2. Active text-input-v3 delivers full UTF-8 string directly via CommitString + Done.
    assert_eq!(
        server.agent_space_commit_text(agent, "你好 Afar\n", InputTime::from_millis(2)),
        Ok(true)
    );
    agent_client.sync(&mut server);
    desktop.sync(&mut server);
    let ti_events = std::mem::take(&mut *a_ti_log.0.lock().unwrap());
    assert!(ti_events.iter().any(|e| matches!(
        e,
        AgentTextEvent::Commit(Some(text)) if text == "你好 Afar\n"
    )));
    assert!(
        ti_events
            .iter()
            .any(|e| matches!(e, AgentTextEvent::Done(_)))
    );
    assert!(d_ti_log.0.lock().unwrap().is_empty());

    // 3. Disabling text-input falls back to US-QWERTY keystrokes; non-ASCII yields Unsupported without partial keys.
    a_ti.disable();
    a_ti.commit();
    agent_client.sync(&mut server);
    let _ = keyboard::take(&a_kbd_events);

    assert_eq!(
        server.agent_space_commit_text(agent, "你", InputTime::from_millis(3)),
        Err(OperationError::Unsupported)
    );
    agent_client.sync(&mut server);
    assert!(keyboard::take(&a_kbd_events).is_empty());

    assert_eq!(
        server.agent_space_commit_text(agent, "Hi!", InputTime::from_millis(4)),
        Ok(true)
    );
    agent_client.sync(&mut server);
    let typed_keys: Vec<(u32, wl_keyboard::KeyState)> = keyboard::take(&a_kbd_events)
        .into_iter()
        .filter_map(|e| match e {
            keyboard::Event::Key(code, state, _, _) => Some((code, state)),
            _ => None,
        })
        .collect();
    assert_eq!(
        typed_keys,
        vec![
            (42, wl_keyboard::KeyState::Pressed),
            (35, wl_keyboard::KeyState::Pressed),
            (35, wl_keyboard::KeyState::Released),
            (42, wl_keyboard::KeyState::Released),
            (23, wl_keyboard::KeyState::Pressed),
            (23, wl_keyboard::KeyState::Released),
            (42, wl_keyboard::KeyState::Pressed),
            (2, wl_keyboard::KeyState::Pressed),
            (2, wl_keyboard::KeyState::Released),
            (42, wl_keyboard::KeyState::Released),
        ]
    );

    // 4. key_combo presses sequentially and releases in reverse order.
    assert!(server.agent_space_key_combo(agent, &[29, 42, 20], InputTime::from_millis(5)));
    agent_client.sync(&mut server);
    let combo_keys: Vec<(u32, wl_keyboard::KeyState)> = keyboard::take(&a_kbd_events)
        .into_iter()
        .filter_map(|e| match e {
            keyboard::Event::Key(code, state, _, _) => Some((code, state)),
            _ => None,
        })
        .collect();
    assert_eq!(
        combo_keys,
        vec![
            (29, wl_keyboard::KeyState::Pressed),
            (42, wl_keyboard::KeyState::Pressed),
            (20, wl_keyboard::KeyState::Pressed),
            (20, wl_keyboard::KeyState::Released),
            (42, wl_keyboard::KeyState::Released),
            (29, wl_keyboard::KeyState::Released),
        ]
    );

    // 5. pointer_scroll moves and sends vertical axis + v120 frame on Wheel.
    assert!(server.agent_space_pointer_scroll(
        agent,
        Some((20.0, 20.0).into()),
        0.0,
        -15.0,
        AxisSource::Wheel,
        InputTime::from_millis(6),
    ));
    agent_client.sync(&mut server);
    desktop.sync(&mut server);
    let scroll_events = pointer::take(&a_ptr_events);
    assert!(scroll_events.iter().any(|e| matches!(
        e,
        pointer::Event::Axis(wl_pointer::Axis::VerticalScroll, v) if (*v - -15.0).abs() < 1e-6
    )));
    assert!(scroll_events.iter().any(|e| matches!(
        e,
        pointer::Event::V120(wl_pointer::Axis::VerticalScroll, -120)
    )));
    assert!(
        scroll_events
            .iter()
            .any(|e| matches!(e, pointer::Event::Source(wl_pointer::AxisSource::Wheel)))
    );

    // Desktop keyboard & pointer saw none of the Agent Space events.
    assert!(keyboard::take(&d_kbd_events).is_empty());
    assert!(pointer::take(&d_ptr_events).is_empty());
    drop((d_kbd, d_ptr, a_kbd, a_ptr));
}

#[test]
fn agent_space_frame_pacing_and_commit_settle_track_callbacks_and_input() {
    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-pace", (200, 120).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-pace.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut client = connect_agent_socket(&mut server, &sock);
    let win = Native::new(&client);
    let buf = solid(&client, (100, 60), 0xff112233);
    win.map(&mut client, &mut server, &buf);
    let id = win.id(&server, &client);
    assert!(server.place_window(&id, (10, 10).into()));
    assert!(server.agent_space_focus_window(agent, Some(&id)));
    client.sync(&mut server);

    let t0 = std::time::Instant::now();
    assert_eq!(server.pace_agent_space_frame_callbacks(t0), None);
    assert!(!server.agent_space_needs_frame_settle(agent, t0, false));
    assert!(server.agent_space_needs_frame_settle(agent, t0, true));

    // Pending frame callback is delivered on the first pace tick and throttled within 16ms.
    let done1 = Arc::new(AtomicBool::new(false));
    win.surface.frame(&client.queue.handle(), done1.clone());
    win.surface.commit();
    client.sync(&mut server);
    assert!(server.agent_space_needs_frame_settle(agent, t0, false));
    assert_eq!(server.pace_agent_space_frame_callbacks(t0), None);
    client.sync(&mut server);
    assert!(done1.load(Ordering::Relaxed));

    let done2 = Arc::new(AtomicBool::new(false));
    win.surface.frame(&client.queue.handle(), done2.clone());
    win.surface.commit();
    client.sync(&mut server);
    let remaining = server
        .pace_agent_space_frame_callbacks(t0 + Duration::from_millis(5))
        .expect("second callback within 16ms schedules a virtual refresh timer");
    assert!(remaining <= Duration::from_millis(12));
    client.sync(&mut server);
    assert!(!done2.load(Ordering::Relaxed));

    assert_eq!(
        server.pace_agent_space_frame_callbacks(t0 + Duration::from_millis(17)),
        None
    );
    client.sync(&mut server);
    assert!(done2.load(Ordering::Relaxed));

    // Input sets frame settle until the client commits a new surface buffer.
    let gen_before = server.agent_space_commit_generation(agent).unwrap();
    assert!(server.agent_space_keyboard_key(
        agent,
        Keycode::new(30 + 8),
        KeyState::Pressed,
        InputTime::from_millis(10),
    ));
    let after_input = std::time::Instant::now();
    assert!(server.agent_space_needs_frame_settle(agent, after_input, false));
    let next_buf = solid(&client, (100, 60), 0xff445566);
    win.surface.attach(Some(&next_buf.proxy), 0, 0);
    win.surface.commit();
    client.sync(&mut server);
    assert!(server.agent_space_commit_generation(agent).unwrap() > gen_before);
    assert!(!server.agent_space_needs_frame_settle(agent, std::time::Instant::now(), false));
}

#[test]
fn agent_space_configurable_refresh_and_fixed_phase_pacing_avoid_drift() {
    let mut server = setup_server();
    let agent =
        server.create_agent_space_with_refresh("agent-120hz", (200, 120).into(), 1.0, 120_000);
    assert_eq!(
        server.agent_space_meta(agent).unwrap().refresh_millihertz,
        120_000
    );
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-120hz.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut observer = connect_agent_socket(&mut server, &sock);
    let registry = AgentRegistry::default();
    observer
        .connection
        .display()
        .get_registry(&observer.queue.handle(), registry.clone());
    observer.sync(&mut server);
    observer.sync(&mut server);
    assert_eq!(registry.lock().unwrap().output_refreshes, [120_000]);

    let mut client = connect_agent_socket(&mut server, &sock);
    let win = Native::new(&client);
    let buf = solid(&client, (100, 60), 0xff112233);
    win.map(&mut client, &mut server, &buf);
    let id = win.id(&server, &client);
    assert!(server.place_window(&id, (10, 10).into()));
    client.sync(&mut server);

    // 120 Hz -> 8_333_333 ns per frame. Waking 1.5 ms late on every frame must
    // stay phase-locked to `t0 + k * interval` instead of accumulating drift.
    let interval = Duration::from_nanos(8_333_333);
    let t0 = std::time::Instant::now();
    for frame in 0..10u32 {
        let done = Arc::new(AtomicBool::new(false));
        win.surface.frame(&client.queue.handle(), done.clone());
        win.surface.commit();
        client.sync(&mut server);

        let jitter = if frame == 0 {
            Duration::ZERO
        } else {
            Duration::from_micros(1_500)
        };
        let wake = t0 + interval * frame + jitter;
        assert_eq!(
            server.pace_agent_space_frame_callbacks(wake),
            None,
            "frame {frame} should fire on fixed 120 Hz phase without drift"
        );
        client.sync(&mut server);
        assert!(done.load(Ordering::Relaxed));
    }

    // After a long idle gap, phase snaps to `now` so the next callback is still
    // throttled by one full period (no catch-up burst).
    let after_idle = t0 + Duration::from_secs(2);
    let done_idle = Arc::new(AtomicBool::new(false));
    win.surface.frame(&client.queue.handle(), done_idle.clone());
    win.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.pace_agent_space_frame_callbacks(after_idle), None);
    client.sync(&mut server);
    assert!(done_idle.load(Ordering::Relaxed));

    let done_after_idle = Arc::new(AtomicBool::new(false));
    win.surface
        .frame(&client.queue.handle(), done_after_idle.clone());
    win.surface.commit();
    client.sync(&mut server);
    let delay = server
        .pace_agent_space_frame_callbacks(after_idle + Duration::from_millis(2))
        .expect("no burst after idle gap");
    assert!(delay >= Duration::from_millis(6) && delay <= Duration::from_millis(7));

    // Dynamically switching refresh rate to 240 Hz via resize updates both
    // output metadata and pacing interval (~4.167 ms) and validates bounds.
    assert!(matches!(
        server.resize_agent_space(agent, (200, 120).into(), None, Some(999)),
        Err(OperationError::Unsupported)
    ));
    assert!(matches!(
        server.resize_agent_space(agent, (200, 120).into(), None, Some(1_000_001)),
        Err(OperationError::Unsupported)
    ));
    server
        .resize_agent_space(agent, (200, 120).into(), None, Some(240_000))
        .unwrap();
    observer.sync(&mut server);
    assert_eq!(
        registry.lock().unwrap().output_refreshes.last().copied(),
        Some(240_000),
        "virtual wl_output must broadcast updated refresh_millihertz on resize"
    );
    assert_eq!(
        server.agent_space_meta(agent).unwrap().refresh_millihertz,
        240_000
    );
    assert_eq!(
        server
            .agent_space_configuration(agent)
            .unwrap()
            .refresh_millihertz,
        240_000
    );
    let t_fast = after_idle + Duration::from_millis(20);
    assert_eq!(server.pace_agent_space_frame_callbacks(t_fast), None);
    client.sync(&mut server);
    assert!(done_after_idle.load(Ordering::Relaxed));

    let done_fast = Arc::new(AtomicBool::new(false));
    win.surface.frame(&client.queue.handle(), done_fast.clone());
    win.surface.commit();
    client.sync(&mut server);
    let fast_delay = server
        .pace_agent_space_frame_callbacks(t_fast + Duration::from_millis(2))
        .expect("240 Hz callback within 4.17ms schedules timer");
    assert!(fast_delay <= Duration::from_millis(3));
    assert_eq!(
        server.pace_agent_space_frame_callbacks(t_fast + Duration::from_micros(4_200)),
        None
    );
    client.sync(&mut server);
    assert!(done_fast.load(Ordering::Relaxed));
}

#[test]
fn headless_agent_space_input_works_while_host_vt_is_paused() {
    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-vt-paused", (200, 120).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-vt-paused.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut client = connect_agent_socket(&mut server, &sock);
    let (_a_ptr, a_ptr_events) = pointer::bind(&mut client, &mut server);
    let (_a_kbd, a_kbd_events) = keyboard::bind(&mut client, &mut server);
    let win = Native::new(&client);
    let buf = solid(&client, (100, 60), 0xff223344);
    win.map(&mut client, &mut server, &buf);
    let id = win.id(&server, &client);
    assert!(server.place_window(&id, (10, 10).into()));
    client.sync(&mut server);

    // Pause host desktop seat (e.g., user switched to another VT/session).
    server.set_input_active(false);
    assert!(server.agent_space_focus_window(agent, Some(&id)));
    assert!(server.agent_space_pointer_motion(
        agent,
        (20.0, 20.0).into(),
        InputTime::from_millis(1)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(2)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(3)
    ));
    assert!(server.agent_space_keyboard_key(
        agent,
        Keycode::new(30 + 8),
        KeyState::Pressed,
        InputTime::from_millis(4)
    ));
    assert!(
        server
            .agent_space_commit_text(agent, "ok", InputTime::from_millis(5))
            .unwrap()
    );
    assert!(server.agent_space_key_combo(agent, &[28], InputTime::from_millis(6)));
    assert!(server.agent_space_pointer_scroll(
        agent,
        None,
        0.0,
        15.0,
        AxisSource::Wheel,
        InputTime::from_millis(7),
    ));
    client.sync(&mut server);
    assert!(!pointer::take(&a_ptr_events).is_empty());
    assert!(!keyboard::take(&a_kbd_events).is_empty());
}

#[test]
fn agent_view_custom_viewport_layer_passthrough_and_host_window_lifecycle() {
    use super::layer::Shell;
    use crate::wayland::{AgentViewMode, AgentViewOptions, AgentViewViewport};
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
    };

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (640, 480).into(),
            scale: 1.0,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    let output_id = server.output_identity().unwrap();
    let mut canvas = Canvas::new((640, 480), (0, 0), 1.0);

    server.set_appearance(crate::wayland::Appearance {
        corner_radius: 0,
        focus_width: 3,
        focus_color: [1.0, 0.0, 1.0, 1.0],
        ..Default::default()
    });

    let agent = server.create_agent_space_with_output("hosted", (320, 240).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("hosted.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut shell = Shell::new(&mut server);
    let (_, shell_ptr_events) = pointer::bind(&mut shell.client, &mut server);
    let overlay = shell.layer(
        shell::Layer::Overlay,
        (640, 40),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::None,
    );
    let _overlay_buf = overlay.map(&mut shell, &mut server, (640, 40), 0xff22aa44);

    let mut desktop = TestClient::connect(&mut server);
    let (_, desktop_ptr_events) = pointer::bind(&mut desktop, &mut server);
    let (_, desktop_kbd_events) = keyboard::bind(&mut desktop, &mut server);
    let host = Native::new(&desktop);
    let host_buf = solid(&desktop, (360, 280), 0xffff0000);
    host.map(&mut desktop, &mut server, &host_buf);
    let host_id = host.id(&server, &desktop);
    assert!(server.place_window(&host_id, (40, 60).into()));

    let other = Native::new(&desktop);
    let other_buf = solid(&desktop, (100, 100), 0xffffff00);
    other.map(&mut desktop, &mut server, &other_buf);
    let other_id = other.id(&server, &desktop);
    assert!(server.place_window(&other_id, (440, 80).into()));
    assert!(server.set_keyboard_focus(Some(&host_id)));
    desktop.sync(&mut server);

    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let (_, agent_ptr_events) = pointer::bind(&mut agent_client, &mut server);
    let (_, agent_kbd_events) = keyboard::bind(&mut agent_client, &mut server);
    let agent_win = Native::new(&agent_client);
    let blue_buf = solid(&agent_client, (300, 220), 0xff0000ff);
    agent_win.map(&mut agent_client, &mut server, &blue_buf);
    let agent_id = agent_win.id(&server, &agent_client);
    assert!(server.place_window(&agent_id, (0, 0).into()));
    agent_client.sync(&mut server);
    let _ = pointer::take(&agent_ptr_events);
    let _ = keyboard::take(&agent_kbd_events);

    // 1. Layer-shell custom viewport overlaps Overlay: Overlay stays visible and receives clicks.
    server
        .set_agent_view_options(AgentViewOptions {
            space: Some(agent),
            mode: AgentViewMode::Takeover,
            exclusive: true,
            chrome: Some(false),
            viewport: Some(AgentViewViewport {
                x: 80.0,
                y: 20.0,
                width: 320.0,
                height: 240.0,
                output: None,
                radius: 8,
            }),
            host_window: None,
            host_connection: Some(77),
        })
        .unwrap();
    let (pixels, _, _) = canvas.render_on(&server, Some(&output_id));
    // Pixel (100, 30) is inside both Overlay (y < 40) and viewport (y >= 20): Overlay wins.
    assert_eq!(pixels[30 * 640 + 100], 0xff22aa44);
    // Pixel (100, 120) is inside viewport below Overlay: Agent Space BLUE renders.
    assert_eq!(pixels[120 * 640 + 100], 0xff0000ff);

    server.pointer_motion((100.0, 30.0).into(), InputTime::from_millis(10));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(11));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(12));
    shell.client.sync(&mut server);
    agent_client.sync(&mut server);
    assert!(
        pointer::take(&shell_ptr_events)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(0x110, _, _)))
    );
    assert!(pointer::take(&agent_ptr_events).is_empty());

    // Clicking unoccluded region inside content_rect delivers to Agent Space.
    server.pointer_motion((150.0, 120.0).into(), InputTime::from_millis(20));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(21));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(22));
    agent_client.sync(&mut server);
    assert!(
        pointer::take(&agent_ptr_events)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(0x110, _, _)))
    );

    // Control connection disconnect falls back to built-in chrome: true, where header
    // buttons let users toggle Observe/Takeover or close without memorizing shortcuts.
    server.retire_expired_agent_spaces(std::time::Instant::now(), |conn| conn != 77);
    let fallback = server.agent_view().unwrap();
    assert!(fallback.chrome);
    assert!(fallback.viewport.is_none());
    assert!(fallback.host_connection.is_none());

    let layout = server.state.resolve_agent_view_layout(None, true).unwrap();
    let mode_center = {
        let btn = layout.mode_button.unwrap();
        smithay::utils::Point::from((btn.loc.x + btn.size.w * 0.5, btn.loc.y + btn.size.h * 0.5))
    };
    server.pointer_motion(mode_center, InputTime::from_millis(24));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(25));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(26));
    assert_eq!(server.agent_view().unwrap().mode, AgentViewMode::Observe);

    let close_center = {
        let btn = layout.close_button.unwrap();
        smithay::utils::Point::from((btn.loc.x + btn.size.w * 0.5, btn.loc.y + btn.size.h * 0.5))
    };
    server.pointer_motion(close_center, InputTime::from_millis(27));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(28));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(29));
    assert!(server.agent_view().is_none());

    server.set_keyboard_focus(Some(&host_id));
    desktop.sync(&mut server);
    let (focused, _, _) = canvas.render_on(&server, Some(&output_id));
    assert_eq!(focused[200 * 640 + 39], 0xffff00ff);

    // 2. Host-window mode embeds inside regular xdg-shell window (at 40,60), routes keys only when focused.
    server
        .set_agent_view_options(AgentViewOptions {
            space: Some(agent),
            mode: AgentViewMode::Takeover,
            exclusive: true,
            chrome: Some(false),
            viewport: Some(AgentViewViewport {
                x: 20.0,
                y: 40.0,
                width: 320.0,
                height: 240.0,
                output: None,
                radius: 0,
            }),
            host_window: Some(host_id.clone()),
            host_connection: Some(88),
        })
        .unwrap();
    let content_rect = server.agent_view_content_rect().unwrap();
    assert_eq!((content_rect.x, content_rect.y), (60.0, 100.0));
    let (host_pixels, _, _) = canvas.render_on(&server, Some(&output_id));
    assert_eq!(host_pixels[120 * 640 + 100], 0xff0000ff);
    assert_ne!(host_pixels[200 * 640 + 39], 0xffff00ff);
    assert_eq!(host_pixels[327 * 640 + 365], 0xffff0000);

    // Border area of host_window outside content_rect stays host window RED (at 50, 70).
    assert_eq!(host_pixels[70 * 640 + 50], 0xffff0000);

    // Focusing another desktop window routes keyboard keys to desktop instead of Agent Space.
    let _ = keyboard::take(&agent_kbd_events);
    let _ = keyboard::take(&desktop_kbd_events);
    assert!(server.set_keyboard_focus(Some(&other_id)));
    server.keyboard_key(
        Keycode::new(38),
        KeyState::Pressed,
        InputTime::from_millis(30),
    );
    server.keyboard_key(
        Keycode::new(38),
        KeyState::Released,
        InputTime::from_millis(31),
    );
    desktop.sync(&mut server);
    agent_client.sync(&mut server);
    assert!(keyboard::take(&agent_kbd_events).is_empty());
    assert!(!keyboard::take(&desktop_kbd_events).is_empty());

    // Clicking host_window's border area outside content_rect stays on desktop instead of Agent Space.
    let _ = pointer::take(&desktop_ptr_events);
    server.pointer_motion((50.0, 70.0).into(), InputTime::from_millis(35));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(36));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(37));
    desktop.sync(&mut server);
    agent_client.sync(&mut server);
    assert!(
        pointer::take(&desktop_ptr_events)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(0x110, _, _)))
    );
    assert!(pointer::take(&agent_ptr_events).is_empty());

    // Destroying host_window automatically detaches agent_view.
    host.top.destroy();
    host.xdg.destroy();
    host.surface.destroy();
    desktop.sync(&mut server);
    assert!(server.agent_view().is_none());
}

#[test]
fn hosted_agent_view_clips_oversized_guest_window_at_fractional_space_scale() {
    use crate::wayland::{AgentViewMode, AgentViewOptions, AgentViewViewport};

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (640, 480).into(),
            scale: 1.0,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    let output_id = server.output_identity().unwrap();
    let mut canvas = Canvas::new((640, 480), (0, 0), 1.0);

    // 1.5x fractional-scale Agent Space: physical 300×180 -> logical 200×120.
    let agent = server.create_agent_space_with_output("hidpi-overflow", (300, 180).into(), 1.5);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("hidpi-overflow.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let host = Native::new(&desktop);
    let host_buf = solid(&desktop, (260, 200), 0xffff0000);
    host.map(&mut desktop, &mut server, &host_buf);
    let host_id = host.id(&server, &desktop);
    assert!(server.place_window(&host_id, (40, 50).into()));
    desktop.sync(&mut server);

    // Guest client maps a 360×240 logical BLUE surface (overflowing the 200×120 logical space).
    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let agent_win = Native::new(&agent_client);
    let blue_buf = solid(&agent_client, (360, 240), 0xff0000ff);
    agent_win.map(&mut agent_client, &mut server, &blue_buf);
    let agent_id = agent_win.id(&server, &agent_client);
    assert!(server.place_window(&agent_id, (0, 0).into()));
    agent_client.sync(&mut server);

    // Host viewport inside host_window: x=30, y=40, w=200, h=120 -> global content_rect=(70, 90, 200, 120).
    server
        .set_agent_view_options(AgentViewOptions {
            space: Some(agent),
            mode: AgentViewMode::Observe,
            exclusive: false,
            chrome: Some(false),
            viewport: Some(AgentViewViewport {
                x: 30.0,
                y: 40.0,
                width: 200.0,
                height: 120.0,
                output: None,
                radius: 0,
            }),
            host_window: Some(host_id),
            host_connection: Some(91),
        })
        .unwrap();

    let (pixels, _, _) = canvas.render_on(&server, Some(&output_id));
    // Inside content_rect (70..270, 90..210): guest BLUE renders.
    assert_eq!(pixels[150 * 640 + 160], 0xff0000ff);
    assert_eq!(pixels[205 * 640 + 265], 0xff0000ff);
    // Right and bottom margins of host_window (270..300, 210..250) stay host RED, not guest BLUE.
    assert_eq!(pixels[150 * 640 + 285], 0xffff0000);
    assert_eq!(pixels[230 * 640 + 160], 0xffff0000);
    // Desktop pixels outside host_window (> 300, > 250) where 360×240 would spill contain no guest BLUE.
    assert_ne!(pixels[150 * 640 + 340], 0xff0000ff);
    assert_ne!(pixels[280 * 640 + 160], 0xff0000ff);
}

#[test]
fn agent_view_native_chrome_render_and_click_share_work_area_at_fractional_scale() {
    use super::layer::Shell;
    use crate::wayland::AgentViewMode;
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
    };

    let mut server = WaylandServer::new().unwrap();
    let config = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (800, 600).into(),
        scale: 1.5,
        refresh_millihertz: 0,
        location: (0, 0).into(),
    };
    server.publish_output(OutputDescription::nested(), config);
    let output_id = server.output_identity().unwrap();

    // Reserve unequal top (40px) and bottom (60px) zones so output bounds and work_area centers differ.
    let mut shell = Shell::new(&mut server);
    let top_bar = shell.layer(
        shell::Layer::Top,
        (800, 40),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        40,
        layer::KeyboardInteractivity::None,
    );
    let _top_buf = top_bar.map(&mut shell, &mut server, (800, 40), 0xff111111);
    let dock = shell.layer(
        shell::Layer::Top,
        (400, 60),
        layer::Anchor::Bottom,
        60,
        layer::KeyboardInteractivity::None,
    );
    let _dock_buf = dock.map(&mut shell, &mut server, (400, 60), 0xff111111);

    let agent = server.create_agent_space_with_output("scaled", (640, 360).into(), 1.0);
    server
        .set_agent_view(Some(agent), AgentViewMode::Takeover, true)
        .unwrap();

    let render_layout = server
        .state
        .resolve_agent_view_layout(Some(config), true)
        .unwrap();
    let input_layout = server.state.resolve_agent_view_layout(None, true).unwrap();
    assert_eq!(render_layout.frame_rect, input_layout.frame_rect);
    assert_eq!(render_layout.content_rect, input_layout.content_rect);
    assert_eq!(render_layout.close_button, input_layout.close_button);
    assert_eq!(render_layout.mode_button, input_layout.mode_button);

    let mut canvas = Canvas::new((800, 600), (0, 0), 1.5);
    let (pixels, _, _) = canvas.render_on(&server, Some(&output_id));
    let close_btn = input_layout.close_button.unwrap();
    let cx = ((close_btn.loc.x + close_btn.size.w * 0.5) * 1.5).round() as usize;
    let cy = ((close_btn.loc.y + close_btn.size.h * 0.5) * 1.5).round() as usize;
    // Rendered frame has non-background pixels inside close_button at the exact 1.5x scaled coordinate.
    assert_ne!(pixels[cy * 1200 + cx], 0xff000000);

    // Clicking the exact rendered close button center detaches immediately.
    let click = smithay::utils::Point::from((
        close_btn.loc.x + close_btn.size.w * 0.5,
        close_btn.loc.y + close_btn.size.h * 0.5,
    ));
    server.pointer_motion(click, InputTime::from_millis(10));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(11));
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(12));
    assert!(server.agent_view().is_none());
}

#[test]
fn agent_view_minimized_host_window_releases_exclusive_takeover_and_allows_agent_input() {
    use crate::wayland::{AgentViewMode, AgentViewOptions};

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (800, 600).into(),
            scale: 1.0,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    let agent = server.create_agent_space_with_output("min-host", (400, 300).into(), 1.0);

    let mut desktop = TestClient::connect(&mut server);
    let host = Native::new(&desktop);
    let host_buf = solid(&desktop, (420, 340), 0xff222222);
    host.map(&mut desktop, &mut server, &host_buf);
    let host_id = host.id(&server, &desktop);
    assert!(server.place_window(&host_id, (50, 50).into()));
    assert!(server.set_keyboard_focus(Some(&host_id)));
    desktop.sync(&mut server);

    server
        .set_agent_view_options(AgentViewOptions {
            space: Some(agent),
            mode: AgentViewMode::Takeover,
            exclusive: true,
            chrome: Some(false),
            viewport: None,
            host_window: Some(host_id.clone()),
            host_connection: None,
        })
        .unwrap();
    assert!(server.agent_space_input_blocked(agent));
    assert!(server.agent_view_content_rect().is_some());

    // Minimizing the host window clears content_rect, releases exclusive lock, and demotes to Observe.
    assert!(server.set_window_minimized(&host_id, true));
    assert!(server.agent_view_content_rect().is_none());
    assert!(!server.agent_space_input_blocked(agent));
    let view = server.agent_view().unwrap();
    assert_eq!(view.mode, AgentViewMode::Observe);
    assert!(!view.exclusive);
    assert!(!server.agent_space_meta(agent).unwrap().exclusive);

    // Restoring the host window makes Observe visible again without re-locking exclusive takeover.
    assert!(server.set_window_minimized(&host_id, false));
    assert!(server.agent_view_content_rect().is_some());
    assert!(!server.agent_space_input_blocked(agent));
    assert_eq!(server.agent_view().unwrap().mode, AgentViewMode::Observe);
}

#[test]
fn agent_view_takeover_releases_held_buttons_on_switch_or_detach() {
    use crate::wayland::AgentViewMode;

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (640, 480).into(),
            scale: 1.0,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    let space1 = server.create_agent_space_with_output("one", (320, 240).into(), 1.0);
    let space2 = server.create_agent_space_with_output("two", (320, 240).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock1 = dir.path().join("one.sock");
    let sock2 = dir.path().join("two.sock");
    server
        .bind_agent_space_socket(space1, sock1.clone())
        .unwrap();
    server
        .bind_agent_space_socket(space2, sock2.clone())
        .unwrap();

    let mut client1 = connect_agent_socket(&mut server, &sock1);
    let (_, ptr1) = pointer::bind(&mut client1, &mut server);
    let win1 = Native::new(&client1);
    let buf1 = solid(&client1, (320, 240), 0xff0000ff);
    win1.map(&mut client1, &mut server, &buf1);
    let id1 = win1.id(&server, &client1);
    assert!(server.place_window(&id1, (0, 0).into()));
    client1.sync(&mut server);
    let _ = pointer::take(&ptr1);

    let mut client2 = connect_agent_socket(&mut server, &sock2);
    let (_, ptr2) = pointer::bind(&mut client2, &mut server);
    let win2 = Native::new(&client2);
    let buf2 = solid(&client2, (320, 240), 0xff00ff00);
    win2.map(&mut client2, &mut server, &buf2);
    let id2 = win2.id(&server, &client2);
    assert!(server.place_window(&id2, (0, 0).into()));
    client2.sync(&mut server);
    let _ = pointer::take(&ptr2);

    server
        .set_agent_view(Some(space1), AgentViewMode::Takeover, true)
        .unwrap();
    let content = server.agent_view_content_rect().unwrap();
    let inside = smithay::utils::Point::from((
        content.x + content.width * 0.5,
        content.y + content.height * 0.5,
    ));
    server.pointer_motion(inside, InputTime::from_millis(10));
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::from_millis(11));
    client1.sync(&mut server);
    assert!(pointer::take(&ptr1).iter().any(|e| matches!(
        e,
        pointer::Event::Button(
            0x110,
            wayland_client::protocol::wl_pointer::ButtonState::Pressed,
            _
        )
    )));

    // Switching view to space2 while BTN_LEFT is held must synthesize Released for space1.
    server
        .set_agent_view(Some(space2), AgentViewMode::Takeover, true)
        .unwrap();
    client1.sync(&mut server);
    client2.sync(&mut server);
    assert!(pointer::take(&ptr1).iter().any(|e| matches!(
        e,
        pointer::Event::Button(
            0x110,
            wayland_client::protocol::wl_pointer::ButtonState::Released,
            _
        )
    )));
    assert!(
        !pointer::take(&ptr2)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(..)))
    );

    // Physical release now does not leak into space2.
    server.pointer_button(0x110, ButtonState::Released, InputTime::from_millis(12));
    client2.sync(&mut server);
    assert!(
        !pointer::take(&ptr2)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(..)))
    );
}

#[test]
fn detached_agent_space_releases_old_shm_buffer_on_new_commit_after_screenshot() {
    let mut server = setup_server();
    server.enable_motion();
    let agent = server.create_agent_space_with_output("agent-shm-release", (120, 80).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-shm-release.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let win = Native::new(&agent_client);
    let buf1 = solid(&agent_client, (40, 40), 0xff112233);
    let buf2 = solid(&agent_client, (40, 40), 0xff445566);
    win.map(&mut agent_client, &mut server, &buf1);
    let id = win.id(&server, &agent_client);
    assert!(server.place_window(&id, (10, 10).into()));
    agent_client.sync(&mut server);

    let shot = dir.path().join("shot1.png");
    server
        .capture_agent_space_png(
            agent,
            &shot,
            false,
            &crate::wayland::AgentScreenshotClip::Full,
        )
        .unwrap();
    assert_eq!(buf1.releases(), 0);

    // Committing a replacement wl_shm buffer in a detached Agent Space must release
    // the previous buffer immediately without waiting for another screenshot.
    let frame_done = Arc::new(AtomicBool::new(false));
    buf2.attach(&win.surface);
    win.surface
        .frame(&agent_client.queue.handle(), frame_done.clone());
    win.surface.commit();
    agent_client.sync(&mut server);
    assert_eq!(
        buf1.releases(),
        1,
        "previous shm buffer stayed retained after replacement commit in detached agent space"
    );
    assert!(!frame_done.load(Ordering::Relaxed));

    server.pace_agent_space_frame_callbacks(Instant::now());
    agent_client.sync(&mut server);
    assert!(frame_done.load(Ordering::Relaxed));

    // Reuse the now-released first buffer immediately without any screenshot.
    buf1.attach(&win.surface);
    win.surface.commit();
    agent_client.sync(&mut server);
    assert_eq!(
        buf2.releases(),
        1,
        "second shm buffer stayed retained after reusing first buffer"
    );
}

#[test]
fn agent_space_server_clipboard_set_and_read_are_isolated_per_space_and_respect_lock() {
    let mut server = setup_server();
    let agent_a = server.create_agent_space_with_output("clip-a", (160, 120).into(), 1.0);
    let agent_b = server.create_agent_space_with_output("clip-b", (160, 120).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock_a = dir.path().join("clip-a.sock");
    let sock_b = dir.path().join("clip-b.sock");
    server
        .bind_agent_space_socket(agent_a, sock_a.clone())
        .unwrap();
    server
        .bind_agent_space_socket(agent_b, sock_b.clone())
        .unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let (_d_mgr, _d_dev, d_log, _d_kbd, _d_keys) = clipboard_pair(&mut desktop, &mut server);
    let d_win = Native::new(&desktop);
    let d_buf = solid(&desktop, (20, 20), 0xff111111);
    d_win.map(&mut desktop, &mut server, &d_buf);
    let d_id = d_win.id(&server, &desktop);
    assert!(server.place_window(&d_id, (0, 0).into()));
    assert!(server.set_keyboard_focus(Some(&d_id)));
    desktop.sync(&mut server);

    let mut ca = connect_agent_socket(&mut server, &sock_a);
    let (ca_mgr, ca_dev, ca_log, _ca_kbd, ca_keys) = clipboard_pair(&mut ca, &mut server);
    let ca_win = Native::new(&ca);
    let ca_buf = solid(&ca, (20, 20), 0xff222222);
    ca_win.map(&mut ca, &mut server, &ca_buf);
    let ca_id = ca_win.id(&server, &ca);
    assert!(server.place_window(&ca_id, (0, 0).into()));
    assert!(server.agent_space_focus_window(agent_a, Some(&ca_id)));
    ca.sync(&mut server);

    let mut cb = connect_agent_socket(&mut server, &sock_b);
    let (_cb_mgr, _cb_dev, cb_log, _cb_kbd, _cb_keys) = clipboard_pair(&mut cb, &mut server);
    let cb_win = Native::new(&cb);
    let cb_buf = solid(&cb, (20, 20), 0xff333333);
    cb_win.map(&mut cb, &mut server, &cb_buf);
    let cb_id = cb_win.id(&server, &cb);
    assert!(server.place_window(&cb_id, (0, 0).into()));
    assert!(server.agent_space_focus_window(agent_b, Some(&cb_id)));
    cb.sync(&mut server);

    // Initially empty.
    assert!(matches!(
        server.agent_space_read_clipboard(agent_a, None).unwrap(),
        AgentClipboardRead::Empty { available_mimes } if available_mimes.is_empty()
    ));

    // Server sets UTF-8 clipboard on agent_a: readable immediately and delivered to agent_a client.
    let payload = "你好 Agent\n".as_bytes().to_vec();
    let written = server
        .agent_space_set_clipboard(agent_a, "text/plain;charset=utf-8", payload.clone())
        .unwrap();
    assert_eq!(written, payload.len());
    match server.agent_space_read_clipboard(agent_a, None).unwrap() {
        AgentClipboardRead::Immediate {
            mime,
            bytes,
            available_mimes,
        } => {
            assert_eq!(mime, "text/plain;charset=utf-8");
            assert_eq!(bytes, payload);
            assert_eq!(available_mimes, ["text/plain;charset=utf-8", "text/plain"]);
        }
        other => panic!("expected immediate clipboard payload, got {other:?}"),
    }

    ca.sync(&mut server);
    desktop.sync(&mut server);
    cb.sync(&mut server);
    assert!(
        d_log.lock().unwrap().selection.is_none(),
        "desktop clipboard must remain isolated"
    );
    assert!(
        cb_log.lock().unwrap().selection.is_none(),
        "other agent space clipboard must remain isolated"
    );
    let offer = ca_log.lock().unwrap().selection.clone().unwrap();
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive("text/plain;charset=utf-8".into(), writer.as_fd());
    drop(writer);
    ca.sync(&mut server);
    let mut received = Vec::new();
    reader.read_to_end(&mut received).unwrap();
    assert_eq!(received, payload);

    // Agent_a client owns selection; server reads via pipe fd.
    let serial = ca_keys
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|e| match e {
            keyboard::Event::Enter(_, _, serial) => Some(*serial),
            _ => None,
        })
        .unwrap();
    let src_log = AgentSourceLog::default();
    let src = ca_mgr.create_data_source(&ca.queue.handle(), src_log.clone());
    src.offer("text/plain;charset=utf-8".into());
    ca_dev.set_selection(Some(&src), serial);
    ca.sync(&mut server);

    let (mime, read_fd, available_mimes) =
        match server.agent_space_read_clipboard(agent_a, None).unwrap() {
            AgentClipboardRead::Pending {
                mime,
                read_fd,
                available_mimes,
            } => (mime, read_fd, available_mimes),
            other => panic!("expected pending pipe read, got {other:?}"),
        };
    assert_eq!(mime, "text/plain;charset=utf-8");
    assert_eq!(available_mimes, ["text/plain;charset=utf-8"]);
    ca.sync(&mut server);
    let (sent_mime, write_fd) = src_log.lock().unwrap().sends.pop().unwrap();
    assert_eq!(sent_mime, "text/plain;charset=utf-8");
    let mut pipe_writer = File::from(write_fd);
    pipe_writer.write_all(b"from-agent-client").unwrap();
    drop(pipe_writer);
    let mut pipe_reader = File::from(read_fd);
    let mut actual = Vec::new();
    pipe_reader.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, b"from-agent-client");

    // Clearing client selection updates tracked mimes to Empty.
    ca_dev.set_selection(None, serial);
    ca.sync(&mut server);
    assert!(matches!(
        server.agent_space_read_clipboard(agent_a, None).unwrap(),
        AgentClipboardRead::Empty { available_mimes } if available_mimes.is_empty()
    ));

    // Session lock blocks clipboard RPCs.
    server.enable_session_lock();
    let _lock = super::session_lock::Locker::new(&mut server);
    assert!(matches!(
        server.agent_space_set_clipboard(agent_a, "text/plain;charset=utf-8", b"x".to_vec()),
        Err(OperationError::Locked)
    ));
    assert!(matches!(
        server.agent_space_read_clipboard(agent_a, None),
        Err(OperationError::Locked)
    ));
}

#[test]
fn agent_space_window_actions_and_dynamic_resize_work_without_desktop_outputs() {
    use crate::wayland::{AgentWindowAction, WindowMode};

    let mut server = WaylandServer::new().unwrap();
    let agent = server.create_agent_space_with_output("agent-ops", (320, 240).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-ops.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut client = connect_agent_socket(&mut server, &sock);
    let win = Native::new(&client);
    let scales = super::scaling::Scales::default();
    let _frac = super::scaling::fractional(&client, &win.surface, &scales);
    let buf = solid(&client, (80, 60), 0xff224466);
    win.map(&mut client, &mut server, &buf);
    let id = win.id(&server, &client);
    assert!(server.place_window(&id, (5, 5).into()));
    client.sync(&mut server);
    assert!(
        scales.lock().unwrap().iter().any(|(_, s)| *s == 120),
        "expected initial 1.0x (120) preferred scale, got {:?}",
        *scales.lock().unwrap()
    );

    // Move and resize while normal.
    assert!(
        server
            .agent_space_window_action(agent, &id, AgentWindowAction::Move((20, 30).into()))
            .unwrap()
    );
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );

    assert!(
        server
            .agent_space_window_action(agent, &id, AgentWindowAction::Resize((140, 90).into()))
            .unwrap()
    );
    client.sync(&mut server);
    let serial = *win.events.lock().unwrap().serials.last().unwrap();
    assert_eq!(*win.events.lock().unwrap().sizes.last().unwrap(), (140, 90));
    let resized_buf = solid(&client, (140, 90), 0xff226644);
    win.xdg.ack_configure(serial);
    resized_buf.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (140, 90).into()
    );

    // Maximize sizes against virtual output even with zero desktop outputs.
    assert!(
        server
            .agent_space_window_action(
                agent,
                &id,
                AgentWindowAction::SetMode(WindowMode::Maximized)
            )
            .unwrap()
    );
    client.sync(&mut server);
    let (serial, max_size) = {
        let events = win.events.lock().unwrap();
        (
            *events.serials.last().unwrap(),
            *events.sizes.last().unwrap(),
        )
    };
    assert_eq!(max_size, (320, 240));
    let max_buf = solid(&client, (320, 240), 0xff335577);
    win.xdg.ack_configure(serial);
    max_buf.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(server.window(&id).unwrap().location(), Some((0, 0).into()));

    // Moving while maximized is rejected cleanly.
    assert!(matches!(
        server.agent_space_window_action(agent, &id, AgentWindowAction::Move((1, 1).into())),
        Err(OperationError::Unsupported)
    ));

    // Dynamically resize Agent Space virtual output & scale: updates fractional scale,
    // reconfigures the maximized window, and exports a screenshot at the new physical size.
    scales.lock().unwrap().clear();
    server
        .resize_agent_space(agent, (640, 480).into(), Some(1.5), None)
        .unwrap();
    client.sync(&mut server);
    assert!(
        scales.lock().unwrap().iter().any(|(_, s)| *s == 180),
        "expected 1.5x (180) preferred scale after resize, got {:?}",
        *scales.lock().unwrap()
    );
    let (serial, new_max_size) = {
        let events = win.events.lock().unwrap();
        (
            *events.serials.last().unwrap(),
            *events.sizes.last().unwrap(),
        )
    };
    assert_eq!(new_max_size, (427, 320));
    let new_max_buf = solid(&client, (427, 320), 0xff557799);
    win.xdg.ack_configure(serial);
    new_max_buf.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (427, 320).into()
    );

    let shot_path = dir.path().join("resized.png");
    let shot = server
        .capture_agent_space_png(
            agent,
            &shot_path,
            false,
            &crate::wayland::AgentScreenshotClip::Full,
        )
        .unwrap();
    assert_eq!((shot.width, shot.height), (640, 480));

    // Fullscreen also works without desktop outputs, and Close delivers xdg_toplevel.close.
    assert!(
        server
            .agent_space_window_action(
                agent,
                &id,
                AgentWindowAction::SetMode(WindowMode::Fullscreen)
            )
            .unwrap()
    );
    client.sync(&mut server);
    let (serial, fs_size) = {
        let events = win.events.lock().unwrap();
        (
            *events.serials.last().unwrap(),
            *events.sizes.last().unwrap(),
        )
    };
    assert_eq!(fs_size, (427, 320));
    let fs_buf = solid(&client, (427, 320), 0xff112233);
    win.xdg.ack_configure(serial);
    fs_buf.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);

    assert!(
        server
            .agent_space_window_action(agent, &id, AgentWindowAction::Close)
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(win.events.lock().unwrap().closes, 1);
}

#[test]
fn agent_space_pointer_drag_and_cropped_screenshots_work_accurately() {
    use crate::wayland::AgentScreenshotClip;

    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-drag-shot", (160, 120).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-drag-shot.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let (_d_ptr, d_ptr_events) = pointer::bind(&mut desktop, &mut server);
    let mut client = connect_agent_socket(&mut server, &sock);
    let (_ptr, ptr_events) = pointer::bind(&mut client, &mut server);

    let win = Native::new(&client);
    let red_buf = solid(&client, (50, 40), 0xffff0000);
    win.map(&mut client, &mut server, &red_buf);
    let id = win.id(&server, &client);
    assert!(server.place_window(&id, (40, 30).into()));
    client.sync(&mut server);
    let _ = pointer::take(&ptr_events);
    let _ = pointer::take(&d_ptr_events);

    // 1. Pointer drag emits press at origin -> interpolated motion steps -> release at destination.
    assert!(server.agent_space_pointer_drag(
        agent,
        (50.0, 40.0).into(),
        (70.0, 60.0).into(),
        0x110,
        4,
        InputTime::from_millis(100),
    ));
    client.sync(&mut server);
    desktop.sync(&mut server);
    assert!(
        pointer::take(&d_ptr_events).is_empty(),
        "agent_space_pointer_drag must not leak pointer events to desktop"
    );
    let events = pointer::take(&ptr_events);
    let motions: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            pointer::Event::Motion(x, y) => Some((*x, *y)),
            _ => None,
        })
        .collect();
    let buttons: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            pointer::Event::Button(btn, state, _) => Some((*btn, *state)),
            _ => None,
        })
        .collect();
    assert_eq!(buttons.len(), 2);
    assert_eq!(buttons[0], (0x110, wl_pointer::ButtonState::Pressed));
    assert_eq!(buttons[1], (0x110, wl_pointer::ButtonState::Released));
    assert!(
        motions.len() >= 4,
        "expected interpolated motion steps, got {motions:?}"
    );
    assert_eq!(*motions.last().unwrap(), (30.0, 30.0));

    // 2. Window-clipped screenshot exports exact 50x40 window pixels without surrounding black space.
    let win_shot_path = dir.path().join("window.png");
    let win_shot = server
        .capture_agent_space_png(
            agent,
            &win_shot_path,
            false,
            &AgentScreenshotClip::Window(id.clone()),
        )
        .unwrap();
    assert_eq!((win_shot.width, win_shot.height), (50, 40));
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&win_shot_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255, 0, 0, 255])
    );

    // 3. Region-clipped screenshot crops to window interior and clamps out-of-bounds cleanly.
    let region_path = dir.path().join("region.png");
    let region_shot = server
        .capture_agent_space_png(
            agent,
            &region_path,
            false,
            &AgentScreenshotClip::Region(smithay::utils::Rectangle::new(
                (45, 35).into(),
                (30, 20).into(),
            )),
        )
        .unwrap();
    assert_eq!((region_shot.width, region_shot.height), (30, 20));
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&region_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut region_pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut region_pixels).unwrap();
    assert!(
        region_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [255, 0, 0, 255])
    );

    let oob_path = dir.path().join("oob.png");
    let oob = server
        .capture_agent_space_png(
            agent,
            &oob_path,
            false,
            &AgentScreenshotClip::Region(smithay::utils::Rectangle::new(
                (500, 500).into(),
                (20, 20).into(),
            )),
        )
        .unwrap_err();
    assert_eq!(oob.kind(), std::io::ErrorKind::InvalidInput);
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AgentPopupEvent {
    SurfaceConfigure(u32),
    PopupConfigure(i32, i32, i32, i32),
    PopupDone,
}

#[derive(Clone, Default)]
struct AgentPopupEvents(Arc<Mutex<Vec<AgentPopupEvent>>>);

impl Dispatch<xdg_surface::XdgSurface, AgentPopupEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        events: &AgentPopupEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            events
                .0
                .lock()
                .unwrap()
                .push(AgentPopupEvent::SurfaceConfigure(serial));
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, AgentPopupEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        events: &AgentPopupEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                events
                    .0
                    .lock()
                    .unwrap()
                    .push(AgentPopupEvent::PopupConfigure(x, y, width, height));
            }
            xdg_popup::Event::PopupDone => {
                events.0.lock().unwrap().push(AgentPopupEvent::PopupDone);
            }
            _ => {}
        }
    }
}

#[test]
fn agent_space_popups_grab_render_in_screenshot_and_live_view_and_dismiss_on_outside_click() {
    use crate::wayland::{AgentScreenshotClip, AgentViewMode};

    let mut canvas = Canvas::new((160, 120), (0, 0), 1.0);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (160, 120).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    let desktop_output = server.output_identity().unwrap();
    let agent = server.create_agent_space_with_output("agent-popups", (160, 120).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-popups.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let (_, d_kbd_events) = keyboard::bind(&mut desktop, &mut server);
    let desktop_win = Native::new(&desktop);
    let d_buf = solid(&desktop, (40, 40), 0xff222222);
    desktop_win.map(&mut desktop, &mut server, &d_buf);
    let desktop_id = desktop_win.id(&server, &desktop);
    assert!(server.place_window(&desktop_id, (10, 10).into()));
    assert!(server.set_keyboard_focus(Some(&desktop_id)));
    desktop.sync(&mut server);
    let _ = keyboard::take(&d_kbd_events);

    let mut agent_client = connect_agent_socket(&mut server, &sock);
    let (_, agent_ptr_events) = pointer::bind(&mut agent_client, &mut server);
    let (_, agent_kbd_events) = keyboard::bind(&mut agent_client, &mut server);

    let parent = Native::new(&agent_client);
    let blue_buf = solid(&agent_client, (80, 60), 0xff0000ff);
    parent.map(&mut agent_client, &mut server, &blue_buf);
    let parent_id = parent.id(&server, &agent_client);
    assert!(server.place_window(&parent_id, (20, 20).into()));
    assert!(server.agent_space_focus_window(agent, Some(&parent_id)));
    agent_client.sync(&mut server);
    let _ = pointer::take(&agent_ptr_events);
    let _ = keyboard::take(&agent_kbd_events);

    // Obtain a real input serial on the isolated agent seat before creating a grabbing popup.
    assert!(server.agent_space_pointer_motion(
        agent,
        (40.0, 40.0).into(),
        InputTime::from_millis(10)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(11)
    ));
    agent_client.sync(&mut server);
    let press_serial = pointer::take(&agent_ptr_events)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Button(0x110, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .expect("agent click produced a press serial");
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(12)
    ));
    agent_client.sync(&mut server);
    let _ = pointer::take(&agent_ptr_events);

    let positioner = agent_client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&agent_client.queue.handle(), ());
    positioner.set_size(40, 30);
    positioner.set_anchor_rect(10, 10, 10, 10);
    positioner.set_anchor(xdg_positioner::Anchor::BottomRight);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);

    let popup_events = AgentPopupEvents::default();
    let popup_surface = agent_client.create_surface();
    let popup_xdg = agent_client.probe.xdg.as_ref().unwrap().get_xdg_surface(
        &popup_surface,
        &agent_client.queue.handle(),
        popup_events.clone(),
    );
    let popup_role = popup_xdg.get_popup(
        Some(&parent.xdg),
        &positioner,
        &agent_client.queue.handle(),
        popup_events.clone(),
    );
    popup_role.grab(agent_client.probe.seat.as_ref().unwrap(), press_serial);
    popup_surface.commit();
    agent_client.sync(&mut server);

    let recorded = popup_events.0.lock().unwrap().clone();
    assert!(!recorded.contains(&AgentPopupEvent::PopupDone));
    let serial = recorded
        .iter()
        .rev()
        .find_map(|e| match e {
            AgentPopupEvent::SurfaceConfigure(s) => Some(*s),
            _ => None,
        })
        .expect("popup received initial configure");

    let yellow_buf = solid(&agent_client, (40, 30), 0xffffff00);
    popup_xdg.ack_configure(serial);
    yellow_buf.attach(&popup_surface);
    popup_surface.commit();
    agent_client.sync(&mut server);
    desktop.sync(&mut server);

    let popup_server_id = agent_client.server_surface(&server, &popup_surface).id();
    let popup_id = server
        .popups()
        .find(|popup| popup.surface_id() == &popup_server_id && popup.is_mapped())
        .expect("agent space popup must map without being dismissed")
        .id()
        .clone();
    let popup_loc = server
        .popup_location(&popup_id)
        .expect("mapped agent popup has output location");

    let agent_enters: Vec<_> = keyboard::take(&agent_kbd_events)
        .into_iter()
        .filter_map(|e| match e {
            keyboard::Event::Enter(surface, _, _) => Some(surface),
            _ => None,
        })
        .collect();
    assert_eq!(
        agent_enters.last().copied(),
        Some(popup_surface.id().protocol_id())
    );
    assert!(
        keyboard::take(&d_kbd_events).is_empty(),
        "agent popup grab must never disturb desktop keyboard focus"
    );

    // Offscreen screenshot includes yellow popup pixels over the blue parent.
    let shot_path = dir.path().join("popup.png");
    server
        .capture_agent_space_png(agent, &shot_path, false, &AgentScreenshotClip::Full)
        .unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&shot_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut shot_pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut shot_pixels).unwrap();
    let px_chunks = shot_pixels.as_chunks::<4>().0;
    assert!(px_chunks.contains(&[255, 255, 0, 255]));
    assert!(px_chunks.contains(&[0, 0, 255, 255]));

    // Live Observe view renders both the popup and the agent cursor reticle.
    server
        .set_agent_view(Some(agent), AgentViewMode::Observe, false)
        .unwrap();
    let (obs_pixels, _, _) = canvas.render_on(&server, Some(&desktop_output));
    assert!(
        obs_pixels.contains(&0xffffff00),
        "live view must composite agent space popups"
    );
    let layout = server.state.resolve_agent_view_layout(None, true).unwrap();
    let reticle_center =
        layout.content_rect.loc + smithay::utils::Point::from((40.0, 40.0)).upscale(layout.fit);
    let reticle_px =
        obs_pixels[reticle_center.y.round() as usize * 160 + reticle_center.x.round() as usize];
    assert_ne!(
        reticle_px, 0xff0000ff,
        "Preview/Observe must show the agent pointer indicator at the agent cursor position"
    );

    // Clicking inside the popup reaches the popup without dismissing it.
    let _ = pointer::take(&agent_ptr_events);
    assert!(server.agent_space_pointer_motion(
        agent,
        (popup_loc.x + 10.0, popup_loc.y + 10.0).into(),
        InputTime::from_millis(20),
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(21)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(22)
    ));
    agent_client.sync(&mut server);
    assert!(
        !popup_events
            .0
            .lock()
            .unwrap()
            .contains(&AgentPopupEvent::PopupDone)
    );
    assert!(
        pointer::take(&agent_ptr_events)
            .iter()
            .any(|e| matches!(e, pointer::Event::Button(0x110, _, _)))
    );

    // Clicking outside the popup dismisses it and restores focus to the parent window.
    let _ = keyboard::take(&agent_kbd_events);
    assert!(server.agent_space_pointer_motion(
        agent,
        (5.0, 5.0).into(),
        InputTime::from_millis(30)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(31)
    ));
    agent_client.sync(&mut server);
    assert!(
        popup_events
            .0
            .lock()
            .unwrap()
            .contains(&AgentPopupEvent::PopupDone)
    );
    assert!(
        !server
            .popups()
            .any(|popup| popup.surface_id() == &popup_server_id && popup.is_mapped())
    );
    let restored_enters: Vec<_> = keyboard::take(&agent_kbd_events)
        .into_iter()
        .filter_map(|e| match e {
            keyboard::Event::Enter(surface, _, _) => Some(surface),
            _ => None,
        })
        .collect();
    assert_eq!(
        restored_enters.last().copied(),
        Some(parent.surface.id().protocol_id())
    );
    popup_role.destroy();
    agent_client.sync(&mut server);
    assert!(
        !server
            .popups()
            .any(|popup| popup.surface_id() == &popup_server_id)
    );
}

#[test]
fn agent_space_focus_raises_overlapped_window_and_closing_focused_window_restores_focus() {
    use crate::wayland::AgentScreenshotClip;

    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-stack", (120, 100).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-stack.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut client = connect_agent_socket(&mut server, &sock);
    let w1 = Native::new(&client);
    let red_buf = solid(&client, (60, 60), 0xffff0000);
    w1.map(&mut client, &mut server, &red_buf);
    let w1_id = w1.id(&server, &client);
    assert!(server.place_window(&w1_id, (10, 10).into()));

    let w2 = Native::new(&client);
    let green_buf = solid(&client, (60, 60), 0xff00ff00);
    w2.map(&mut client, &mut server, &green_buf);
    let w2_id = w2.id(&server, &client);
    assert!(server.place_window(&w2_id, (20, 20).into()));

    assert!(server.agent_space_focus_window(agent, Some(&w2_id)));
    assert_eq!(
        server
            .agent_space_window_under(agent, (30.0, 30.0).into())
            .unwrap()
            .window,
        w2_id
    );

    // Clicking the exposed region of w1 focuses and raises w1 above w2.
    assert!(server.agent_space_pointer_motion(
        agent,
        (15.0, 15.0).into(),
        InputTime::from_millis(10)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(11)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(12)
    ));
    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&w1_id));
    assert_eq!(
        server
            .agent_space_window_under(agent, (30.0, 30.0).into())
            .unwrap()
            .window,
        w1_id
    );

    let shot_path = dir.path().join("raised.png");
    server
        .capture_agent_space_png(agent, &shot_path, false, &AgentScreenshotClip::Full)
        .unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&shot_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    let overlap_px = pixels.as_chunks::<4>().0[30 * 120 + 30];
    assert_eq!(overlap_px, [255, 0, 0, 255]);

    // Closing the focused window automatically transfers focus back to w1.
    assert!(server.agent_space_focus_window(agent, Some(&w2_id)));
    w2.surface.attach(None, 0, 0);
    w2.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&w1_id));
    assert_eq!(
        server.agent_space_commit_text(agent, "ok", InputTime::from_millis(20)),
        Ok(true)
    );
}

#[test]
fn agent_view_takeover_scroll_routes_without_prior_motion_and_empty_space_renders_hint() {
    use crate::wayland::AgentViewMode;
    use smithay::input::pointer::AxisFrame;
    use wayland_client::protocol::wl_pointer;

    let mut canvas = Canvas::new((320, 240), (0, 0), 1.0);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (320, 240).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    let desktop_output = server.output_identity().unwrap();
    let agent = server.create_agent_space_with_output("agent-empty", (320, 240).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-empty.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    // 1. Empty Agent Space renders centered "No windows" hint inside content_rect.
    server
        .set_agent_view(Some(agent), AgentViewMode::Observe, false)
        .unwrap();
    let (empty_pixels, _, _) = canvas.render_on(&server, Some(&desktop_output));
    let layout = server.state.resolve_agent_view_layout(None, true).unwrap();
    let cx0 = layout.content_rect.loc.x.ceil() as usize + 4;
    let cy0 = layout.content_rect.loc.y.ceil() as usize + 4;
    let cx1 = (layout.content_rect.loc.x + layout.content_rect.size.w).floor() as usize - 4;
    let cy1 = (layout.content_rect.loc.y + layout.content_rect.size.h).floor() as usize - 4;
    let corner_px = empty_pixels[cy0 * 320 + cx0];
    let has_hint_text =
        (cy0..cy1).any(|y| (cx0..cx1).any(|x| empty_pixels[y * 320 + x] != corner_px));
    assert!(
        has_hint_text,
        "empty agent space view must render empty-state hint"
    );

    // 2. Switching from Observe to Takeover without extra pointer_motion still routes wheel scroll.
    let mut client = connect_agent_socket(&mut server, &sock);
    let (_, ptr_events) = pointer::bind(&mut client, &mut server);
    let win = Native::new(&client);
    let buf = solid(&client, (320, 240), 0xff336699);
    win.map(&mut client, &mut server, &buf);
    let win_id = win.id(&server, &client);
    assert!(server.place_window(&win_id, (0, 0).into()));
    client.sync(&mut server);
    let _ = pointer::take(&ptr_events);

    server.pointer_motion((160.0, 120.0).into(), InputTime::from_millis(10));
    server
        .set_agent_view(Some(agent), AgentViewMode::Takeover, true)
        .unwrap();
    server.pointer_axis(
        AxisFrame::new(InputTime::from_millis(20))
            .source(AxisSource::Wheel)
            .value(smithay::backend::input::Axis::Vertical, 15.0)
            .v120(smithay::backend::input::Axis::Vertical, 120),
    );
    client.sync(&mut server);
    let events = pointer::take(&ptr_events);
    assert!(
        events.iter().any(
            |e| matches!(e, pointer::Event::Enter(s, ..) if *s == win.surface.id().protocol_id())
        ),
        "takeover scroll without prior motion must sync pointer enter first: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, pointer::Event::Axis(wl_pointer::Axis::VerticalScroll, v) if (*v - 15.0).abs() < 0.01)),
        "takeover scroll must reach agent surface: {events:?}"
    );
}

#[test]
fn agent_space_ssd_titlebar_renders_focus_and_handles_buttons_double_click_and_drag() {
    use crate::wayland::{AgentScreenshotClip, TitlebarRule, WindowMode};

    let mut server = setup_server();
    server.set_client_window_decorations(true);
    server.set_titlebar_overrides(vec![TitlebarRule {
        app_id: None,
        title: None,
        enabled: true,
    }]);
    let agent = server.create_agent_space_with_output("agent-ssd", (320, 240).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-ssd.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut desktop = TestClient::connect(&mut server);
    let desktop_win = Native::new(&desktop);
    let desktop_buf = solid(&desktop, (60, 40), 0xff224466);
    desktop_win.map(&mut desktop, &mut server, &desktop_buf);
    let desktop_id = desktop_win.id(&server, &desktop);
    assert!(server.place_window(&desktop_id, (0, 0).into()));
    assert!(server.set_keyboard_focus(Some(&desktop_id)));

    let mut client = connect_agent_socket(&mut server, &sock);
    let w1 = Native::new(&client);
    let buf1 = solid(&client, (180, 66), 0xff225588);
    w1.map(&mut client, &mut server, &buf1);
    let w1_id = w1.id(&server, &client);
    assert!(server.place_window(&w1_id, (10, 10).into()));

    let w2 = Native::new(&client);
    let buf2 = solid(&client, (180, 66), 0xff448822);
    w2.map(&mut client, &mut server, &buf2);
    let w2_id = w2.id(&server, &client);
    assert!(server.place_window(&w2_id, (10, 120).into()));

    assert!(server.agent_space_focus_window(agent, Some(&w1_id)));
    assert_eq!(server.window(&w1_id).unwrap().titlebar_height(), 34);
    assert_eq!(server.window(&w2_id).unwrap().titlebar_height(), 34);

    // 1. Focused window renders brighter SSD titlebar than unfocused window in offscreen capture.
    let shot = dir.path().join("ssd-focus.png");
    server
        .capture_agent_space_png(agent, &shot, false, &AgentScreenshotClip::Full)
        .unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(&shot).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    let rgba = pixels.as_chunks::<4>().0;
    let focused_px = rgba[27 * 320 + 60];
    let unfocused_px = rgba[137 * 320 + 60];
    assert!(
        focused_px[0] > unfocused_px[0] && focused_px[2] > unfocused_px[2],
        "focused titlebar ({focused_px:?}) must render brighter than unfocused ({unfocused_px:?})"
    );

    // 2. Drag blank titlebar of w1 (at x=60, y=27 -> +30, +20).
    let before_loc = server.window(&w1_id).unwrap().location().unwrap();
    assert!(server.agent_space_pointer_drag(
        agent,
        (60.0, 27.0).into(),
        (90.0, 47.0).into(),
        0x110,
        4,
        InputTime::from_millis(10),
    ));
    let moved_loc = server.window(&w1_id).unwrap().location().unwrap();
    assert_eq!(
        moved_loc,
        before_loc + smithay::utils::Point::from((30, 20))
    );

    // 3. Click Maximize button on moved w1 (left=40, width=180, right=220; close [184..212], max [152..180], y=27+20=47).
    w1.events.lock().unwrap().states.clear();
    assert!(server.agent_space_pointer_motion(
        agent,
        (166.0, 47.0).into(),
        InputTime::from_millis(20)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(21)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(22)
    ));
    client.sync(&mut server);
    let max_states = w1.events.lock().unwrap().states.last().unwrap().clone();
    assert!(
        max_states
            .as_chunks::<4>()
            .0
            .iter()
            .any(|bytes| u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Maximized as u32),
        "maximize button click must configure Maximized state"
    );
    let max_serial = *w1.events.lock().unwrap().serials.last().unwrap();
    let max_buf = solid(&client, (320, 206), 0xff225588);
    w1.xdg.ack_configure(max_serial);
    max_buf.attach(&w1.surface);
    w1.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&w1_id).unwrap().mode(), WindowMode::Maximized);

    // 4. Double-click blank titlebar toggles back to Normal.
    w1.events.lock().unwrap().states.clear();
    for (i, t) in [(0, 30), (1, 40)] {
        let _ = i;
        assert!(server.agent_space_pointer_motion(
            agent,
            (80.0, 17.0).into(),
            InputTime::from_millis(t)
        ));
        assert!(server.agent_space_pointer_button(
            agent,
            0x110,
            ButtonState::Pressed,
            InputTime::from_millis(t + 1)
        ));
        assert!(server.agent_space_pointer_button(
            agent,
            0x110,
            ButtonState::Released,
            InputTime::from_millis(t + 2)
        ));
    }
    client.sync(&mut server);
    let norm_states = w1.events.lock().unwrap().states.last().unwrap().clone();
    assert!(
        !norm_states
            .as_chunks::<4>()
            .0
            .iter()
            .any(|bytes| u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Maximized as u32),
        "double-clicking blank titlebar must restore Normal mode"
    );
    let norm_serial = *w1.events.lock().unwrap().serials.last().unwrap();
    w1.xdg.ack_configure(norm_serial);
    buf1.attach(&w1.surface);
    w1.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&w1_id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(server.window(&w1_id).unwrap().location(), Some(moved_loc));

    // 5. Click Close button on w1 sends xdg_toplevel.close and keeps desktop focus untouched.
    let close_x = f64::from(moved_loc.x) + 180.0 - 22.0;
    let close_y = f64::from(moved_loc.y) + 17.0;
    assert!(server.agent_space_pointer_motion(
        agent,
        (close_x, close_y).into(),
        InputTime::from_millis(60)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(61)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(62)
    ));
    client.sync(&mut server);
    assert_eq!(w1.events.lock().unwrap().closes, 1);
    assert_eq!(server.keyboard_focus(), Some(&desktop_id));
}

#[test]
fn agent_space_client_initiated_move_and_resize_work_on_agent_seat() {
    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-interact", (240, 200).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-interact.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    let mut client = connect_agent_socket(&mut server, &sock);
    let (_, ptr_events) = pointer::bind(&mut client, &mut server);
    let win = Native::new(&client);
    let buf = solid(&client, (80, 60), 0xff3366aa);
    win.map(&mut client, &mut server, &buf);
    let id = win.id(&server, &client);
    assert!(server.place_window(&id, (20, 20).into()));
    client.sync(&mut server);

    // 1. Client-initiated xdg_toplevel.move on agent seat.
    assert!(server.agent_space_pointer_motion(
        agent,
        (40.0, 40.0).into(),
        InputTime::from_millis(10)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(11)
    ));
    client.sync(&mut server);
    let press_serial = pointer::take(&ptr_events)
        .into_iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Button(0x110, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    win.top
        ._move(client.probe.seat.as_ref().unwrap(), press_serial);
    client.sync(&mut server);
    assert!(server.agent_space_pointer_motion(
        agent,
        (70.0, 65.0).into(),
        InputTime::from_millis(15)
    ));
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((50, 45).into())
    );
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(16)
    ));
    client.sync(&mut server);

    // 2. Client-initiated xdg_toplevel.resize on agent seat.
    win.events.lock().unwrap().sizes.clear();
    win.events.lock().unwrap().states.clear();
    assert!(server.agent_space_pointer_motion(
        agent,
        (125.0, 100.0).into(),
        InputTime::from_millis(20)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(21)
    ));
    client.sync(&mut server);
    let resize_serial = pointer::take(&ptr_events)
        .into_iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Button(0x110, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    win.top.resize(
        client.probe.seat.as_ref().unwrap(),
        resize_serial,
        wayland_protocols::xdg::shell::client::xdg_toplevel::ResizeEdge::BottomRight,
    );
    client.sync(&mut server);
    let initial_resize_serial = *win.events.lock().unwrap().serials.last().unwrap();
    win.xdg.ack_configure(initial_resize_serial);
    client.sync(&mut server);
    assert!(server.agent_space_pointer_motion(
        agent,
        (155.0, 120.0).into(),
        InputTime::from_millis(25)
    ));
    client.sync(&mut server);
    {
        let events = win.events.lock().unwrap();
        let last_size = *events.sizes.last().unwrap();
        assert_eq!(last_size, (110, 80));
        let last_states = events.states.last().unwrap();
        assert!(
            last_states
                .as_chunks::<4>()
                .0
                .iter()
                .any(|bytes| u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Resizing as u32)
        );
    }
    let resized_serial = *win.events.lock().unwrap().serials.last().unwrap();
    let larger_buf = solid(&client, (110, 80), 0xff3366aa);
    win.xdg.ack_configure(resized_serial);
    larger_buf.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);

    win.events.lock().unwrap().states.clear();
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(30)
    ));
    client.sync(&mut server);
    let final_states = win.events.lock().unwrap().states.last().unwrap().clone();
    assert!(
        !final_states
            .as_chunks::<4>()
            .0
            .iter()
            .any(|bytes| u32::from_ne_bytes(*bytes) == xdg_toplevel::State::Resizing as u32)
    );
    let final_serial = *win.events.lock().unwrap().serials.last().unwrap();
    win.xdg.ack_configure(final_serial);
    larger_buf.attach(&win.surface);
    win.surface.commit();
    client.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_resizing());
}

#[test]
fn agent_space_modal_focus_minimize_fallback_and_xdg_activation_stay_isolated() {
    use wayland_protocols::xdg::activation::v1::client::{
        xdg_activation_token_v1, xdg_activation_v1,
    };

    let mut server = setup_server();
    let agent = server.create_agent_space_with_output("agent-modal", (240, 180).into(), 1.0);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent-modal.sock");
    server.bind_agent_space_socket(agent, sock.clone()).unwrap();

    // Desktop window and desktop xdg_activation manager for cross-space isolation checks.
    let mut desktop = TestClient::connect(&mut server);
    let desktop_act = Arc::new(Mutex::new(None::<xdg_activation_v1::XdgActivationV1>));
    desktop
        .connection
        .display()
        .get_registry(&desktop.queue.handle(), desktop_act.clone());
    desktop.sync(&mut server);
    let desktop_act = desktop_act.lock().unwrap().take().unwrap();
    let desktop_win = Native::new(&desktop);
    let d_buf = solid(&desktop, (50, 50), 0xff444444);
    desktop_win.map(&mut desktop, &mut server, &d_buf);
    let desktop_id = desktop_win.id(&server, &desktop);
    assert!(server.place_window(&desktop_id, (0, 0).into()));
    assert!(server.set_keyboard_focus(Some(&desktop_id)));

    // Agent client with activation manager, parent A, modal child B, and second top-level C.
    let mut client = connect_agent_socket(&mut server, &sock);
    let (_, agent_keys) = keyboard::bind(&mut client, &mut server);
    let agent_act = Arc::new(Mutex::new(None::<xdg_activation_v1::XdgActivationV1>));
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), agent_act.clone());
    client.sync(&mut server);
    let agent_act = agent_act.lock().unwrap().take().unwrap();

    let win_a = Native::new(&client);
    let buf_a = solid(&client, (80, 60), 0xffaa0000);
    win_a.map(&mut client, &mut server, &buf_a);
    let id_a = win_a.id(&server, &client);
    assert!(server.place_window(&id_a, (10, 10).into()));

    let win_b = Native::new(&client);
    let buf_b = solid(&client, (40, 30), 0xff00aa00);
    win_b.map(&mut client, &mut server, &buf_b);
    let id_b = win_b.id(&server, &client);
    assert!(server.place_window(&id_b, (30, 25).into()));
    win_b.top.set_parent(Some(&win_a.top));
    let dialog_b = client.probe.dialogs.as_ref().unwrap().get_xdg_dialog(
        &win_b.top,
        &client.queue.handle(),
        (),
    );
    dialog_b.set_modal();
    client.sync(&mut server);

    // 1. Focusing parent A redirects to modal child B; clicking exposed region of A keeps focus on B.
    assert!(server.agent_space_focus_window(agent, Some(&id_a)));
    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&id_b));
    assert!(server.agent_space_pointer_motion(
        agent,
        (12.0, 12.0).into(),
        InputTime::from_millis(10)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Pressed,
        InputTime::from_millis(11)
    ));
    assert!(server.agent_space_pointer_button(
        agent,
        0x110,
        ButtonState::Released,
        InputTime::from_millis(12)
    ));
    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&id_b));

    // 2. Minimizing modal child B falls back focus to parent A cleanly.
    assert!(server.set_window_minimized(&id_b, true));
    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&id_a));

    // 3. xdg_activation_v1 with a valid input serial on agent seat activates C within Agent Space,
    //    and never leaks onto desktop windows.
    let win_c = Native::new(&client);
    let buf_c = solid(&client, (60, 50), 0xff0000aa);
    win_c.map(&mut client, &mut server, &buf_c);
    let id_c = win_c.id(&server, &client);
    assert!(server.place_window(&id_c, (120, 60).into()));

    assert!(server.agent_space_focus_window(agent, Some(&id_a)));
    assert!(server.agent_space_keyboard_key(
        agent,
        Keycode::new(30 + 8),
        KeyState::Pressed,
        InputTime::from_millis(20),
    ));
    assert!(server.agent_space_keyboard_key(
        agent,
        Keycode::new(30 + 8),
        KeyState::Released,
        InputTime::from_millis(21),
    ));
    client.sync(&mut server);
    let input_serial = keyboard::take(&agent_keys)
        .into_iter()
        .rev()
        .find_map(|event| match event {
            keyboard::Event::Key(_, _, serial, _) => Some(serial),
            _ => None,
        })
        .unwrap();

    let token_slot = Arc::new(Mutex::new(None::<String>));
    let token_obj: xdg_activation_token_v1::XdgActivationTokenV1 =
        agent_act.get_activation_token(&client.queue.handle(), token_slot.clone());
    token_obj.set_serial(input_serial, client.probe.seat.as_ref().unwrap());
    token_obj.set_surface(&win_a.surface);
    token_obj.commit();
    client.sync(&mut server);
    let token_str = token_slot.lock().unwrap().take().unwrap();
    agent_act.activate(token_str, &win_c.surface);
    client.sync(&mut server);
    assert_eq!(server.agent_space_keyboard_focus(agent), Some(&id_c));

    // Trying to use an agent token string (or desktop manager with desktop window) stays isolated.
    let bad_token_slot = Arc::new(Mutex::new(None::<String>));
    let bad_obj: xdg_activation_token_v1::XdgActivationTokenV1 =
        agent_act.get_activation_token(&client.queue.handle(), bad_token_slot.clone());
    bad_obj.set_serial(input_serial, client.probe.seat.as_ref().unwrap());
    bad_obj.set_surface(&win_a.surface);
    bad_obj.commit();
    client.sync(&mut server);
    let bad_token_str = bad_token_slot.lock().unwrap().take().unwrap();
    desktop_act.activate(bad_token_str, &desktop_win.surface);
    desktop.sync(&mut server);
    assert!(server.take_activation_request().is_none());
    assert_eq!(server.keyboard_focus(), Some(&desktop_id));
}
