use super::*;
use smithay::{
    backend::input::{
        ButtonState, InputTime, TabletToolCapabilities, TabletToolDescriptor, TabletToolType,
    },
    input::tablet::{TabletDescriptor, tool::AxisFrame},
};
use wayland_client::event_created_child;
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2 as Manager,
    zwp_tablet_seat_v2::{self as seat, ZwpTabletSeatV2 as Seat},
    zwp_tablet_tool_v2::{self as tool, ZwpTabletToolV2 as Tool},
    zwp_tablet_v2::{self as tablet, ZwpTabletV2 as Tablet},
};

mod pad;

#[derive(Default)]
pub(super) struct Globals {
    manager: Option<Manager>,
    version: u32,
    tablets: Vec<Tablet>,
    pub tools: Vec<Tool>,
    pads: Vec<pad::Pad>,
    seat: Option<Seat>,
}
pub(super) type Global = Arc<Mutex<Globals>>;
type TabletLog = Arc<Mutex<Vec<tablet::Event>>>;
type ToolLog = Arc<Mutex<Vec<tool::Event>>>;

impl Dispatch<wl_registry::WlRegistry, Global> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &Global,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_tablet_manager_v2"
        {
            assert_eq!(version, 2);
            let requested = global.lock().unwrap().version;
            let manager: Manager = registry.bind(name, requested, qh, ());
            global.lock().unwrap().manager = Some(manager);
        }
    }
}
delegate_noop!(Probe: Manager);

impl Dispatch<Seat, Global> for Probe {
    fn event(
        _: &mut Self,
        _: &Seat,
        event: seat::Event,
        global: &Global,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            seat::Event::TabletAdded { id } => global.lock().unwrap().tablets.push(id),
            seat::Event::ToolAdded { id } => global.lock().unwrap().tools.push(id),
            seat::Event::PadAdded { id } => global.lock().unwrap().pads.push(id),
            _ => panic!("unexpected tablet seat event"),
        }
    }
    event_created_child!(Probe, Seat, [0 => (Tablet, TabletLog::default()), 1 => (Tool, ToolLog::default()), 2 => (pad::Pad, pad::Log::default())]);
}
impl Dispatch<Tablet, TabletLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Tablet,
        event: tablet::Event,
        log: &TabletLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(event);
    }
}
impl Dispatch<Tool, ToolLog> for Probe {
    fn event(
        _: &mut Self,
        _: &Tool,
        event: tool::Event,
        log: &ToolLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(event);
    }
}

pub(super) fn bind(client: &mut TestClient, server: &mut WaylandServer) -> Global {
    bind_version(client, server, 1)
}

fn bind_version(client: &mut TestClient, server: &mut WaylandServer, version: u32) -> Global {
    let global = Global::default();
    global.lock().unwrap().version = version;
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    let seat = global
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .get_tablet_seat(
            client.probe.seat.as_ref().unwrap(),
            &client.queue.handle(),
            global.clone(),
        );
    global.lock().unwrap().seat = Some(seat);
    client.sync(server);
    global
}
pub(super) fn tablet() -> TabletDescriptor {
    TabletDescriptor {
        name: "Test drawing tablet".into(),
        usb_id: Some((0x1234, 0x5678)),
        bus_type: Some(5),
        syspath: None,
    }
}
pub(super) fn pen(eraser: bool) -> TabletToolDescriptor {
    TabletToolDescriptor {
        tool_type: if eraser {
            TabletToolType::Eraser
        } else {
            TabletToolType::Pen
        },
        hardware_serial: if eraser { 2 } else { 1 },
        hardware_id_wacom: 0,
        capabilities: TabletToolCapabilities::PRESSURE
            | TabletToolCapabilities::TILT
            | TabletToolCapabilities::DISTANCE,
    }
}
fn setup() -> WaylandServer {
    let mut server = data_device::server();
    server.state.add_tablet(tablet());
    server
}
fn window(server: &mut WaylandServer, x: i32) -> (TestClient, Native, TestBuffer) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = client.buffer(20, 20, wl_shm::Format::Argb8888);
    native.map(&mut client, server, &buffer);
    server.place_window(&native.id(server, &client), (x, 0).into());
    (client, native, buffer)
}
pub(super) fn events(tool: &Tool) -> Vec<tool::Event> {
    std::mem::take(&mut *tool.data::<ToolLog>().unwrap().lock().unwrap())
}
fn proximity_serial(tool: &Tool) -> u32 {
    tool.data::<ToolLog>()
        .unwrap()
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| {
            if let tool::Event::ProximityIn { serial, .. } = event {
                Some(*serial)
            } else {
                None
            }
        })
        .unwrap()
}
fn enter(server: &mut WaylandServer, eraser: bool, x: f64) {
    server.state.tablet_proximity_in(
        &tablet(),
        &pen(eraser),
        (x, 3.).into(),
        AxisFrame::new().pressure(0.5).tilt(12., -8.),
        InputTime::now(),
    );
}

#[test]
fn tablet_tools_keep_independent_mouse_focus_and_hold_a_stroke_until_tip_release() {
    let mut server = setup();
    let (mut a, native_a, _image_a) = window(&mut server, 0);
    let (mut b, native_b, _image_b) = window(&mut server, 40);
    let ga = bind(&mut a, &mut server);
    let gb = bind(&mut b, &mut server);
    server.pointer_motion((42., 3.).into(), InputTime::now());
    let mouse_focus = server.state.pointer.current_focus();
    enter(&mut server, false, 2.);
    a.sync(&mut server);
    b.sync(&mut server);
    let ta = ga.lock().unwrap().tools[0].clone();
    let tb = gb.lock().unwrap().tools[0].clone();
    let initial = events(&ta);
    assert!(initial.iter().any(|event| matches!(event, tool::Event::ProximityIn { surface, .. } if surface == &native_a.surface)));
    assert!(
        initial
            .iter()
            .any(|event| matches!(event, tool::Event::Pressure { pressure: 32767 })),
        "{initial:?}"
    );
    assert!(initial.iter().any(|event| matches!(event, tool::Event::Tilt { tilt_x, tilt_y } if (*tilt_x, *tilt_y) == (12., -8.))));
    assert!(matches!(initial.last(), Some(tool::Event::Frame { .. })));
    assert!(
        !events(&tb)
            .iter()
            .any(|event| matches!(event, tool::Event::ProximityIn { .. }))
    );
    server.state.tablet_tip(&pen(false), true, InputTime::now());
    server.state.tablet_motion(
        &pen(false),
        (42., 3.).into(),
        AxisFrame::new().pressure(0.9),
        InputTime::now(),
    );
    a.sync(&mut server);
    b.sync(&mut server);
    let stroke = events(&ta);
    assert!(
        stroke
            .iter()
            .any(|event| matches!(event, tool::Event::Down { .. }))
    );
    assert!(
        stroke
            .iter()
            .any(|event| matches!(event, tool::Event::Motion { x, .. } if *x == 42.))
    );
    assert!(
        !events(&tb)
            .iter()
            .any(|event| matches!(event, tool::Event::ProximityIn { .. }))
    );
    server
        .state
        .tablet_tip(&pen(false), false, InputTime::now());
    a.sync(&mut server);
    b.sync(&mut server);
    let end = events(&ta);
    assert!(end.iter().any(|event| matches!(event, tool::Event::Up)));
    assert!(
        end.iter()
            .any(|event| matches!(event, tool::Event::ProximityOut))
    );
    assert!(events(&tb).iter().any(|event| matches!(event, tool::Event::ProximityIn { surface, .. } if surface == &native_b.surface)));
    enter(&mut server, true, 2.);
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(ga.lock().unwrap().tools.len(), 2);
    assert_eq!(server.state.pointer.current_focus(), mouse_focus);
    assert_eq!(server.cursor_position(), Some((42., 3.).into()));
    let mut observer = TestClient::connect(&mut server);
    let late = bind(&mut observer, &mut server);
    let late = late.lock().unwrap();
    assert_eq!(late.tablets.len(), 1);
    assert_eq!(late.tools.len(), 2);
    assert!(late.tablets[0].data::<TabletLog>().unwrap().lock().unwrap().iter().any(|event| matches!(event, tablet::Event::Name { name } if name == "Test drawing tablet")));
}

#[test]
fn tablet_cursor_uses_proximity_authority_renders_independently_and_retires_with_its_tool() {
    let mut server = setup();
    let (mut client, _native, _image) = window(&mut server, 0);
    let global = bind(&mut client, &mut server);
    enter(&mut server, false, 5.);
    client.sync(&mut server);
    let tool = global.lock().unwrap().tools[0].clone();
    let serial = proximity_serial(&tool);
    let cursor = client.create_surface();
    let image = client.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&image.file, 0, &[0xffff0000; 4]);
    image.attach(&cursor);
    cursor.commit();
    tool.set_cursor(serial.wrapping_add(1), Some(&cursor), 1, 1);
    client.sync(&mut server);
    assert_eq!(server.tablet_cursors().count(), 1);
    tool.set_cursor(serial, Some(&cursor), 1, 1);
    client.sync(&mut server);
    assert_eq!(server.tablet_cursors().count(), 0);
    assert_eq!(
        server.cursor_image(),
        &CursorImage::Named(smithay::input::pointer::CursorIcon::Default)
    );
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.);
    let pixels = canvas.draw_frame(&mut server);
    assert_eq!(pixels[2 * 80 + 4], 0xffff0000);
    assert_eq!(pixels[3 * 80 + 5], 0xffff0000);
    events(&tool);
    cursor.commit();
    client.sync(&mut server);
    assert!(
        !events(&tool)
            .iter()
            .any(|event| matches!(event, tool::Event::Motion { .. })),
        "cursor commits must not create an input/redraw feedback loop"
    );
    server.state.tablet_motion(
        &pen(false),
        (30., 3.).into(),
        AxisFrame::new(),
        InputTime::now(),
    );
    client.sync(&mut server);
    assert_eq!(
        server.tablet_cursors().count(),
        1,
        "leaving a client restores the default pen cursor"
    );
    assert_ne!(canvas.draw(&server).0[2 * 80 + 4], 0xffff0000);
    server.state.tablet_motion(
        &pen(false),
        (5., 3.).into(),
        AxisFrame::new(),
        InputTime::now(),
    );
    client.sync(&mut server);
    let serial = proximity_serial(&tool);
    tool.set_cursor(serial, None, 0, 0);
    client.sync(&mut server);
    assert_ne!(canvas.draw(&server).0[2 * 80 + 4], 0xffff0000);
    tool.set_cursor(serial, Some(&cursor), 0, 0);
    client.sync(&mut server);
    server.state.tablet_tip(&pen(false), true, InputTime::now());
    server
        .state
        .tablet_button(&pen(false), 331, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    events(&tool);
    server.state.remove_tablet(&tablet());
    client.sync(&mut server);
    let end = events(&tool);
    let release = end.iter().position(|event| matches!(event, tool::Event::Button { state, .. } if *state == wayland_client::WEnum::Value(tool::ButtonState::Released))).unwrap();
    let out = end
        .iter()
        .position(|event| matches!(event, tool::Event::ProximityOut))
        .unwrap();
    assert!(release < out);
    assert!(end.iter().any(|event| matches!(event, tool::Event::Up)));
    assert!(
        end.iter()
            .any(|event| matches!(event, tool::Event::Removed))
    );
    assert_eq!(server.tablet_cursors().count(), 0);
    assert_ne!(canvas.draw(&server).0[3 * 80 + 5], 0xffff0000);
}

#[test]
fn tablet_strokes_cancel_on_target_loss_session_pause_and_lock_without_replaying_down() {
    for cause in ["unmap", "pause", "lock", "output"] {
        let mut server = setup();
        let (mut client, native, _image) = window(&mut server, 0);
        let global = bind(&mut client, &mut server);
        enter(&mut server, false, 5.);
        client.sync(&mut server);
        let tool = global.lock().unwrap().tools[0].clone();
        server.state.tablet_tip(&pen(false), true, InputTime::now());
        client.sync(&mut server);
        events(&tool);
        let mut locker = None;
        match cause {
            "unmap" => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
            }
            "pause" => server.set_input_active(false),
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
            }
            "lock" => {
                server.enable_session_lock();
                locker = Some(session_lock::Locker::new(&mut server));
            }
            _ => unreachable!(),
        }
        client.sync(&mut server);
        let cancelled = events(&tool);
        assert!(
            cancelled
                .iter()
                .any(|event| matches!(event, tool::Event::Up)),
            "{cause}"
        );
        assert!(
            cancelled
                .iter()
                .any(|event| matches!(event, tool::Event::ProximityOut)),
            "{cause}"
        );
        if cause == "pause" {
            server.set_input_active(true);
        }
        if let Some(locker) = &mut locker {
            locker.map(&mut server);
            locker.confirm(&mut server);
        }
        server.state.tablet_motion(
            &pen(false),
            (5., 4.).into(),
            AxisFrame::new(),
            InputTime::now(),
        );
        client.sync(&mut server);
        assert!(
            !events(&tool)
                .iter()
                .any(|event| matches!(event, tool::Event::Down { .. }))
        );
    }
}

#[test]
fn grabbed_pen_coordinates_follow_the_target_when_it_moves_away_from_the_tip() {
    let mut server = setup();
    let (mut a, native, _image) = window(&mut server, 0);
    let (_b, _other, _other_image) = window(&mut server, 40);
    let global = bind(&mut a, &mut server);
    enter(&mut server, false, 5.);
    a.sync(&mut server);
    let tool = global.lock().unwrap().tools[0].clone();
    server.state.tablet_tip(&pen(false), true, InputTime::now());
    server.state.tablet_motion(
        &pen(false),
        (45., 3.).into(),
        AxisFrame::new(),
        InputTime::now(),
    );
    a.sync(&mut server);
    events(&tool);
    let id = native.id(&server, &a);
    server.place_window(&id, (10, 0).into());
    server.state.tablet_motion(
        &pen(false),
        (46., 4.).into(),
        AxisFrame::new(),
        InputTime::now(),
    );
    a.sync(&mut server);
    assert!(
        events(&tool)
            .iter()
            .any(|event| matches!(event, tool::Event::Motion { x, y } if (*x, *y) == (36., 4.)))
    );
}

#[test]
#[ignore = "requires an isolated GLES render node"]
fn tablet_cursor_surface_is_composited_by_gles() {
    let mut server = setup();
    let (mut client, _native, _image) = window(&mut server, 0);
    let global = bind(&mut client, &mut server);
    enter(&mut server, false, 5.);
    client.sync(&mut server);
    let tool = global.lock().unwrap().tools[0].clone();
    let cursor = client.create_surface();
    let image = client.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&image.file, 0, &[0xffff0000; 4]);
    image.attach(&cursor);
    cursor.commit();
    tool.set_cursor(proximity_serial(&tool), Some(&cursor), 1, 1);
    client.sync(&mut server);
    let mut canvas = background::Canvas::new((80, 40), 1., Transform::Normal);
    assert_eq!(canvas.draw(&server).0[2 * 80 + 4], 0xffff0000);
    server
        .state
        .tablet_proximity_out(&pen(false), InputTime::now());
    client.sync(&mut server);
    assert_ne!(canvas.draw(&server).0[2 * 80 + 4], 0xffff0000);
}

#[test]
fn tablet_cursors_reject_existing_surface_roles_and_reuse_by_another_tool() {
    for shared in [false, true] {
        let mut server = setup();
        let (mut bad, native, _image) = window(&mut server, 0);
        let (mut healthy, healthy_window, _healthy_image) = window(&mut server, 40);
        let global = bind(&mut bad, &mut server);
        enter(&mut server, false, 5.);
        bad.sync(&mut server);
        let tool = global.lock().unwrap().tools[0].clone();
        if shared {
            let cursor = bad.create_surface();
            tool.set_cursor(proximity_serial(&tool), Some(&cursor), 0, 0);
            bad.sync(&mut server);
            enter(&mut server, true, 6.);
            bad.sync(&mut server);
            let eraser = global.lock().unwrap().tools[1].clone();
            eraser.set_cursor(proximity_serial(&eraser), Some(&cursor), 0, 0);
        } else {
            tool.set_cursor(proximity_serial(&tool), Some(&native.surface), 0, 0);
        }
        bad.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            bad.data.upgrade().is_none(),
            "cursor role violation was accepted"
        );
        assert!(bad.queue.blocking_dispatch(&mut bad.probe).is_err());
        let error = bad.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, "zwp_tablet_tool_v2");
        assert_eq!(error.code, tool::Error::Role as u32);
        healthy.sync(&mut server);
        assert!(
            server
                .window(&healthy_window.id(&server, &healthy))
                .is_some()
        );
    }
}
