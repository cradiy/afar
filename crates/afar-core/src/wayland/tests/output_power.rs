use super::*;
use wayland_client::protocol::wl_output;
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1 as manager, zwlr_output_power_v1 as control,
};

#[derive(Default)]
struct Globals {
    manager: Option<manager::ZwlrOutputPowerManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
}
type SharedGlobals = Arc<Mutex<Globals>>;
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Mode(bool),
    Failed,
}
type Log = Arc<Mutex<Vec<Event>>>;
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
            let mut globals = globals.lock().unwrap();
            match interface.as_str() {
                "zwlr_output_power_manager_v1" => {
                    assert_eq!(version, 1);
                    globals.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => {
                    for _ in 0..2 {
                        globals
                            .outputs
                            .push(registry.bind(name, version.min(4), qh, ()));
                    }
                }
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: manager::ZwlrOutputPowerManagerV1);
impl Dispatch<control::ZwlrOutputPowerV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &control::ZwlrOutputPowerV1,
        event: control::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.lock().unwrap().push(match event {
            control::Event::Mode { mode } => {
                Event::Mode(mode.into_result().unwrap() == control::Mode::On)
            }
            control::Event::Failed => Event::Failed,
            _ => unreachable!(),
        });
    }
}
pub(super) struct Controller {
    pub(super) client: TestClient,
    globals: SharedGlobals,
}
impl Controller {
    pub(super) fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = SharedGlobals::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        Self { client, globals }
    }
    pub(super) fn control(
        &mut self,
        server: &mut WaylandServer,
        output: usize,
    ) -> (control::ZwlrOutputPowerV1, Log) {
        let log = Log::default();
        let globals = self.globals.lock().unwrap();
        let resource = globals.manager.as_ref().unwrap().get_output_power(
            &globals.outputs[output],
            &self.client.queue.handle(),
            log.clone(),
        );
        drop(globals);
        self.client.sync(server);
        (resource, log)
    }
}
fn take(log: &Log) -> Vec<Event> {
    std::mem::take(&mut *log.lock().unwrap())
}
fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 4).into(),
        refresh_millihertz: 0,
        scale: 1.,
        location: (0, 0).into(),
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_power();
    server.publish_output(OutputDescription::nested(), configuration());
    server
}

#[test]
fn controllers_follow_backend_completion_and_outlive_manager_bindings() {
    let mut server = server();
    let mut a = Controller::new(&mut server);
    let mut b = Controller::new(&mut server);
    let (first, first_log) = a.control(&mut server, 0);
    let (second, second_log) = b.control(&mut server, 1);
    assert_eq!(take(&first_log), [Event::Mode(false)]);
    assert_eq!(take(&second_log), [Event::Mode(false)]);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert_eq!(take(&first_log), [Event::Mode(true)]);
    assert_eq!(take(&second_log), [Event::Mode(true)]);
    a.globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .destroy();
    a.globals.lock().unwrap().outputs[0].release();
    first.set_mode(control::Mode::Off);
    a.client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(false)
    );
    assert!(
        server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output))
    );
    assert!(take(&first_log).is_empty());
    first.destroy();
    a.client.sync(&mut server);
    server.set_output_powered(&server.output_identity().unwrap(), false);
    b.client.sync(&mut server);
    assert_eq!(take(&second_log), [Event::Mode(false)]);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        None
    );

    second.set_mode(control::Mode::On);
    b.client.sync(&mut server);
    server.set_output_powered(&server.output_identity().unwrap(), false);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(true),
        "an older clear cannot consume a later enable request"
    );
    server.set_input_active(false);
    b.client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(true)
    );
    assert!(
        !server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output))
    );
    server.set_input_active(true);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    b.client.sync(&mut server);
    assert_eq!(take(&second_log), [Event::Mode(true)]);
    second.set_mode(control::Mode::On);
    b.client.sync(&mut server);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    b.client.sync(&mut server);
    assert!(
        take(&second_log).is_empty(),
        "a no-op must not duplicate the mode event"
    );

    second.set_mode(control::Mode::Off);
    b.client.sync(&mut server);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    second.destroy();
    b.client.sync(&mut server);
    b.client.disconnect(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(false)
    );
    server.set_output_powered(&server.output_identity().unwrap(), false);
    assert!(
        !server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output)),
        "accepted requests outlive cleanly destroyed controlling resources"
    );
}

#[test]
fn abrupt_disconnect_of_off_controller_restores_output_power() {
    let mut server = server();
    let output = server.output_identity().unwrap();
    server.set_output_powered(&output, true);

    let mut observer = Controller::new(&mut server);
    let (_observer_control, observer_log) = observer.control(&mut server, 0);
    assert_eq!(take(&observer_log), [Event::Mode(true)]);

    // 1. Already-dark output recovers when the controller holding Off crashes.
    let mut a = Controller::new(&mut server);
    let (a_control, _) = a.control(&mut server, 0);
    a_control.set_mode(control::Mode::Off);
    a.client.sync(&mut server);
    server.set_output_powered(&output, false);
    observer.client.sync(&mut server);
    assert_eq!(take(&observer_log), [Event::Mode(false)]);
    server.take_output_update();

    a.client.disconnect(&mut server);
    assert!(server.output_power_enabled(&output));
    assert_eq!(server.output_power_request(&output), Some(true));
    assert!(server.take_output_update());

    server.set_output_powered(&output, true);
    observer.client.sync(&mut server);
    assert_eq!(take(&observer_log), [Event::Mode(true)]);
    assert_eq!(server.output_power_request(&output), None);

    // 2. Pending-off output also cancels Off and restores On on abrupt disconnect.
    let mut b = Controller::new(&mut server);
    let (b_control, _) = b.control(&mut server, 0);
    b_control.set_mode(control::Mode::Off);
    b.client.sync(&mut server);
    assert_eq!(server.output_power_request(&output), Some(false));
    b.client.disconnect(&mut server);
    assert!(server.output_power_enabled(&output));
    assert_eq!(server.output_power_request(&output), Some(true));

    server.set_output_powered(&output, true);
    observer.client.sync(&mut server);
    take(&observer_log);

    // 3. A passive bystander crash must not override another controller's Off.
    let mut owner = Controller::new(&mut server);
    let (owner_control, _) = owner.control(&mut server, 0);
    let mut bystander = Controller::new(&mut server);
    let (_bystander_control, _) = bystander.control(&mut server, 0);
    owner_control.set_mode(control::Mode::Off);
    owner.client.sync(&mut server);
    server.set_output_powered(&output, false);
    assert_eq!(server.output_power_request(&output), None);

    bystander.client.disconnect(&mut server);
    assert!(!server.output_power_enabled(&output));
    assert_eq!(server.output_power_request(&output), None);

    owner.client.disconnect(&mut server);
    assert!(server.output_power_enabled(&output));
    assert_eq!(server.output_power_request(&output), Some(true));
}

#[test]
fn retired_controls_cannot_reach_replacement_outputs_or_retain_identity() {
    let mut server = server();
    server.set_output_powered(&server.output_identity().unwrap(), true);
    let mut client = Controller::new(&mut server);
    let (old, old_log) = client.control(&mut server, 0);
    take(&old_log);
    let output = server.state.outputs.focused().unwrap().output.downgrade();
    server.replace_output(
        &server.output_identity().unwrap(),
        OutputDescription::nested(),
        configuration(),
    );
    client.client.sync(&mut server);
    assert_eq!(take(&old_log), [Event::Failed]);
    assert!(output.upgrade().is_none());
    let (stale, stale_log) = client.control(&mut server, 1);
    assert_eq!(take(&stale_log), [Event::Failed]);
    old.set_mode(control::Mode::Off);
    stale.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(true)
    );
    server.set_output_powered(&server.output_identity().unwrap(), true);
    let (current, current_log) = client.control(&mut server, 2);
    assert_eq!(take(&current_log), [Event::Mode(true)]);
    current.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    server.remove_output(&server.output_identity().unwrap());
    client.client.sync(&mut server);
    assert_eq!(take(&current_log), [Event::Failed]);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        None
    );
    server.publish_output(OutputDescription::nested(), configuration());
    client.client.sync(&mut server);
    current.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(true),
        "a new connection starts enabled"
    );
}

#[test]
fn backend_failures_invalidate_controls_and_bad_modes_isolate_the_offender() {
    let mut server = server();
    server.set_output_powered(&server.output_identity().unwrap(), true);
    let mut client = Controller::new(&mut server);
    let (failed, failed_log) = client.control(&mut server, 0);
    take(&failed_log);
    failed.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    server.fail_output_power(&server.output_identity().unwrap(), true);
    client.client.sync(&mut server);
    assert_eq!(take(&failed_log), [Event::Failed]);
    assert!(
        server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output))
    );
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        None
    );
    failed.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        None
    );
    let mut bad = Controller::new(&mut server);
    let (invalid, _) = bad.control(&mut server, 0);
    invalid
        .send_request(control::Request::SetMode {
            mode: wayland_client::WEnum::Unknown(2),
        })
        .unwrap();
    bad.client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(
        bad.client
            .queue
            .blocking_dispatch(&mut bad.client.probe)
            .is_err()
    );
    let error = bad.client.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, "zwlr_output_power_v1");
    assert_eq!(error.code, control::Error::InvalidMode as u32);
    let (healthy, log) = client.control(&mut server, 1);
    assert_eq!(take(&log), [Event::Mode(true)]);
    healthy.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(false)
    );
}

#[test]
fn a_failed_clear_keeps_admission_for_an_enabled_frame_that_is_not_displayed_yet() {
    let mut server = server();
    let mut client = Controller::new(&mut server);
    let (control, log) = client.control(&mut server, 0);
    assert_eq!(take(&log), [Event::Mode(false)]);
    control.set_mode(control::Mode::Off);
    client.client.sync(&mut server);
    server.fail_output_power(&server.output_identity().unwrap(), true);
    client.client.sync(&mut server);
    assert_eq!(take(&log), [Event::Failed]);
    assert!(
        !server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output))
    );
    assert!(
        server.output_power_enabled(&server.output_identity().unwrap()),
        "failure must allow the pending enabled scene to finish and repaint"
    );
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        None
    );
    server.set_output_powered(&server.output_identity().unwrap(), true);
    let (_replacement, log) = client.control(&mut server, 1);
    assert_eq!(take(&log), [Event::Mode(true)]);
}

#[test]
fn retired_backend_acknowledgements_cannot_complete_or_fail_a_new_outputs_request() {
    let mut server = server();
    let retired = server.output_identity().unwrap();
    server.remove_output(&server.output_identity().unwrap());
    server.publish_output(OutputDescription::nested(), configuration());
    let current = server.output_identity().unwrap();
    let mut client = Controller::new(&mut server);
    let (_, log) = client.control(&mut server, 0);
    assert_eq!(take(&log), [Event::Mode(false)]);
    server.set_output_powered(&retired, true);
    server.fail_output_power(&retired, false);
    client.client.sync(&mut server);
    assert!(take(&log).is_empty());
    assert_eq!(server.output_power_request(&current), Some(true));
    assert!(!server.output_powered(&current));
    server.set_output_powered(&current, true);
    client.client.sync(&mut server);
    assert_eq!(take(&log), [Event::Mode(true)]);
    assert_eq!(server.output_power_request(&current), None);
}
