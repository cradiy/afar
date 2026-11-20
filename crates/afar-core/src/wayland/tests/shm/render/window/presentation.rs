use super::*;
use rustix::time::ClockId;
use wayland_client::protocol::wl_output;
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};

#[derive(Default)]
struct Globals {
    manager: Option<wp_presentation::WpPresentation>,
    outputs: Vec<wl_output::WlOutput>,
    clock: Option<u32>,
}
type SharedGlobals = Arc<Mutex<Globals>>;
#[derive(Debug, PartialEq, Eq)]
enum Event {
    Output(u32),
    Presented(Duration, u32, u64, u32),
    Discarded,
}
type Log = Arc<Mutex<Vec<(u32, Event)>>>;
struct Request(u32, Log);

impl Dispatch<wl_registry::WlRegistry, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &SharedGlobals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wp_presentation" => {
                    assert_eq!(version, 2);
                    globals.lock().unwrap().manager =
                        Some(registry.bind(name, 2, qh, globals.clone()));
                }
                "wl_output" => {
                    for _ in 0..2 {
                        globals
                            .lock()
                            .unwrap()
                            .outputs
                            .push(registry.bind(name, 4, qh, ()));
                    }
                }
                _ => (),
            }
        }
    }
}
impl Dispatch<wp_presentation::WpPresentation, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        globals: &SharedGlobals,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            globals.lock().unwrap().clock = Some(clk_id);
        }
    }
}
impl Dispatch<wl_output::WlOutput, ()> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_surface::WlSurface, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        globals: &SharedGlobals,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::Enter { output } = event {
            assert!(globals.lock().unwrap().outputs.contains(&output));
        }
    }
}
impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, Request> for Probe {
    fn event(
        _: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        request: &Request,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            wp_presentation_feedback::Event::SyncOutput { output } => {
                Event::Output(output.id().protocol_id())
            }
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => Event::Presented(
                Duration::new((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo), tv_nsec),
                refresh,
                (u64::from(seq_hi) << 32) | u64::from(seq_lo),
                flags.into_result().unwrap().bits(),
            ),
            wp_presentation_feedback::Event::Discarded => Event::Discarded,
            _ => panic!("unexpected presentation event"),
        };
        request.1.lock().unwrap().push((request.0, event));
    }
}

struct App {
    client: TestClient,
    native: Native,
    image: TestBuffer,
    manager: wp_presentation::WpPresentation,
    globals: SharedGlobals,
    log: Log,
}
impl App {
    fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = SharedGlobals::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        client.sync(server);
        assert_eq!(
            globals.lock().unwrap().clock,
            Some(ClockId::Monotonic as u32)
        );
        let manager = globals.lock().unwrap().manager.clone().unwrap();
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&client.queue.handle(), globals.clone());
        let native = Native::on_surface(&client, surface);
        let image = client.buffer(4, 2, wl_shm::Format::Xrgb8888);
        native.map(&mut client, server, &image);
        server.place_window(&native.id(server, &client), (0, 0).into());
        Self {
            client,
            native,
            image,
            manager,
            globals,
            log: Log::default(),
        }
    }
    fn request(&self, surface: &wl_surface::WlSurface, number: u32) {
        self.manager.feedback(
            surface,
            &self.client.queue.handle(),
            Request(number, self.log.clone()),
        );
    }
    fn commit(&mut self, server: &mut WaylandServer, number: u32) {
        self.request(&self.native.surface, number);
        self.native.surface.commit();
        self.client.sync(server);
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_presentation(ClockId::Monotonic);
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (8, 4).into(),
            refresh_millihertz: 60_000,
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    server
}
fn capture(
    server: &WaylandServer,
    canvas: &mut scene::Canvas,
) -> Option<crate::wayland::ScenePresentation> {
    let (_, _, states) = canvas.render(server);
    server.capture_scene_presentation(&server.output_identity().unwrap(), &states)
}
fn present(frame: crate::wayland::ScenePresentation) {
    frame.presented(ClockId::Monotonic, Duration::new(0x1_0000_0002, 123), 0x2_0000_0003,
        smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind::Vsync);
}

#[test]
fn presentation_is_frame_owned_and_reports_all_output_bindings_before_a_single_result() {
    let mut server = server();
    let mut app = App::new(&mut server);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    app.request(&app.native.surface, 1);
    app.commit(&mut server, 2);
    let frame = capture(&server, &mut canvas).unwrap();
    app.commit(&mut server, 3);
    assert!(app.log.lock().unwrap().is_empty());
    app.manager.destroy();
    app.client.sync(&mut server);
    present(frame);
    app.client.sync(&mut server);
    let outputs: Vec<_> = app
        .globals
        .lock()
        .unwrap()
        .outputs
        .iter()
        .map(|output| output.id().protocol_id())
        .collect();
    let log = app.log.lock().unwrap();
    for number in [1, 2] {
        let events: Vec<_> = log
            .iter()
            .filter(|(id, _)| *id == number)
            .map(|(_, event)| event)
            .collect();
        assert_eq!(events.len(), 3);
        assert!(
            events[..2]
                .iter()
                .all(|event| matches!(event, Event::Output(id) if outputs.contains(id)))
        );
        assert_eq!(
            events[2],
            &Event::Presented(
                Duration::new(0x1_0000_0002, 123),
                16_666_666,
                0x2_0000_0003,
                1
            )
        );
    }
    assert!(!log.iter().any(|(number, _)| *number == 3));
    drop(log);
    drop(capture(&server, &mut canvas).unwrap());
    app.client.sync(&mut server);
    assert!(app.log.lock().unwrap().contains(&(3, Event::Discarded)));
}

#[test]
fn a_new_commit_without_feedback_discards_the_superseded_unpresented_update() {
    let mut server = server();
    let mut app = App::new(&mut server);
    app.commit(&mut server, 1);
    app.image.attach(&app.native.surface);
    app.native.surface.commit();
    app.client.sync(&mut server);
    assert_eq!(*app.log.lock().unwrap(), [(1, Event::Discarded)]);
}

#[test]
fn occluded_feedback_stays_pending_until_its_content_becomes_visible() {
    let mut server = server();
    let mut behind = App::new(&mut server);
    let mut front = App::new(&mut server);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    behind.commit(&mut server, 1);
    assert!(capture(&server, &mut canvas).is_none());
    behind.client.sync(&mut server);
    assert!(behind.log.lock().unwrap().is_empty());
    front.native.surface.attach(None, 0, 0);
    front.native.surface.commit();
    front.client.sync(&mut server);
    present(capture(&server, &mut canvas).unwrap());
    behind.client.sync(&mut server);
    assert!(
        behind
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|(number, event)| { *number == 1 && matches!(event, Event::Presented(..)) })
    );
}

#[test]
fn synchronized_child_feedback_waits_for_parent_and_captured_destruction_discards() {
    let mut server = server();
    let mut app = App::new(&mut server);
    let mut canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    let child = app
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&app.client.queue.handle(), app.globals.clone());
    let _subsurface = app.client.subsurface(&child, &app.native.surface);
    let image = app.client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    app.request(&child, 1);
    image.attach(&child);
    child.commit();
    app.client.sync(&mut server);
    assert!(capture(&server, &mut canvas).is_none());
    app.native.surface.commit();
    app.client.sync(&mut server);
    app.native.surface.commit();
    app.client.sync(&mut server);
    let frame = capture(&server, &mut canvas).unwrap();
    assert!(app.log.lock().unwrap().is_empty());
    child.destroy();
    app.client.sync(&mut server);
    present(frame);
    app.client.sync(&mut server);
    assert_eq!(*app.log.lock().unwrap(), [(1, Event::Discarded)]);
}

#[test]
fn two_outputs_report_their_own_refresh_and_callbacks_after_focus_changes() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (16, 8).into(),
            refresh_millihertz: 144_000,
            scale: 2.,
            location: (8, 0).into(),
        },
    );
    let mut left = App::new(&mut server);
    server.state.outputs.focus(&second);
    let mut right = App::new(&mut server);
    server.place_window(&right.native.id(&server, &right.client), (8, 0).into());
    let done = Arc::new(Mutex::new(Vec::new()));
    left.client.request_frame(&left.native.surface, 1, &done);
    right.client.request_frame(&right.native.surface, 2, &done);
    left.commit(&mut server, 1);
    right.commit(&mut server, 2);

    let mut left_canvas = scene::Canvas::new((8, 4), (0, 0), 1.);
    let mut right_canvas = scene::Canvas::new((16, 8), (8, 0), 2.);
    let (_, _, left_states) = left_canvas.render(&server);
    let left_frame = server
        .capture_scene_presentation(&first, &left_states)
        .unwrap();
    let left_callbacks = server.capture_scene_frame_callbacks(Some(&first), &left_states);
    server.state.outputs.focus(&first);
    let (_, _, right_states) = right_canvas.render(&server);
    let right_frame = server
        .capture_scene_presentation(&second, &right_states)
        .unwrap();
    let right_callbacks = server.capture_scene_frame_callbacks(Some(&second), &right_states);
    present(right_frame);
    for callbacks in right_callbacks {
        server.send_frame_callbacks(callbacks, Duration::from_millis(20));
    }
    right.client.sync(&mut server);
    left.client.sync(&mut server);
    assert_eq!(*done.lock().unwrap(), [(2, 20)]);
    assert!(left.log.lock().unwrap().is_empty());
    present(left_frame);
    for callbacks in left_callbacks {
        server.send_frame_callbacks(callbacks, Duration::from_millis(30));
    }
    left.client.sync(&mut server);
    assert_eq!(*done.lock().unwrap(), [(2, 20), (1, 30)]);

    for (app, number, bindings, refresh) in
        [(&left, 1, 0..2, 16_666_666), (&right, 2, 2..4, 6_944_444)]
    {
        let outputs: Vec<_> = app.globals.lock().unwrap().outputs[bindings]
            .iter()
            .map(|output| output.id().protocol_id())
            .collect();
        let log = app.log.lock().unwrap();
        let events: Vec<_> = log
            .iter()
            .filter(|(id, _)| *id == number)
            .map(|(_, event)| event)
            .collect();
        assert_eq!(events.len(), 3);
        for id in outputs {
            assert!(events.contains(&&Event::Output(id)));
        }
        assert!(matches!(events[2], Event::Presented(_, actual, _, _) if *actual == refresh));
    }

    done.lock().unwrap().clear();
    left.client.request_frame(&left.native.surface, 3, &done);
    right.client.request_frame(&right.native.surface, 4, &done);
    left.native.surface.commit();
    right.native.surface.commit();
    left.client.sync(&mut server);
    right.client.sync(&mut server);
    let (_, _, states) = left_canvas.render(&server);
    let stale_left = server.capture_scene_frame_callbacks(Some(&first), &states);
    let (_, _, states) = right_canvas.render(&server);
    let current_right = server.capture_scene_frame_callbacks(Some(&second), &states);
    let configuration = server.state.outputs.get(&first).unwrap().configuration;
    server.state.configure_output_effective(
        &first,
        OutputConfiguration {
            size: (10, 4).into(),
            ..configuration
        },
    );
    server
        .state
        .configure_output_effective(&first, configuration);
    for callbacks in stale_left {
        assert_eq!(
            server.send_frame_callbacks(callbacks, Duration::from_millis(40)),
            0
        );
    }
    for callbacks in current_right {
        server.send_frame_callbacks(callbacks, Duration::from_millis(40));
    }
    left.client.sync(&mut server);
    right.client.sync(&mut server);
    assert_eq!(*done.lock().unwrap(), [(4, 40)]);
    let (_, _, states) = left_canvas.render(&server);
    for callbacks in server.capture_scene_frame_callbacks(Some(&first), &states) {
        server.send_frame_callbacks(callbacks, Duration::from_millis(50));
    }
    left.client.sync(&mut server);
    assert_eq!(*done.lock().unwrap(), [(4, 40), (3, 50)]);
}
