use super::*;
use smithay::backend::input::KeyState;
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1 as notification, ext_idle_notifier_v1 as notifier,
};

#[derive(Default)]
struct Globals {
    manager: Option<notifier::ExtIdleNotifierV1>,
    seats: Vec<wl_seat::WlSeat>,
}
type SharedGlobals = Arc<Mutex<Globals>>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    Idle,
    Resumed,
}
type Log = Arc<Mutex<Vec<(u32, Event)>>>;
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
                "ext_idle_notifier_v1" => {
                    assert_eq!(version, 2);
                    globals.manager = Some(registry.bind(name, 2, qh, ()));
                }
                "wl_seat" => {
                    for _ in 0..2 {
                        globals
                            .seats
                            .push(registry.bind(name, version.min(9), qh, ()));
                    }
                }
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: notifier::ExtIdleNotifierV1);
impl Dispatch<notification::ExtIdleNotificationV1, (u32, Log)> for Probe {
    fn event(
        _: &mut Self,
        _: &notification::ExtIdleNotificationV1,
        event: notification::Event,
        data: &(u32, Log),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            notification::Event::Idled => Event::Idle,
            notification::Event::Resumed => Event::Resumed,
            _ => unreachable!(),
        };
        data.1.lock().unwrap().push((data.0, event));
    }
}

pub(super) struct Observer {
    client: TestClient,
    globals: SharedGlobals,
    log: Log,
}
impl Observer {
    pub(super) fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = SharedGlobals::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        Self {
            client,
            globals,
            log: Log::default(),
        }
    }
    pub(super) fn watch(
        &self,
        timeout: u32,
        input: bool,
        tag: u32,
        seat: usize,
    ) -> notification::ExtIdleNotificationV1 {
        let globals = self.globals.lock().unwrap();
        let manager = globals.manager.as_ref().unwrap();
        let qh = self.client.queue.handle();
        if input {
            manager.get_input_idle_notification(
                timeout,
                &globals.seats[seat],
                &qh,
                (tag, self.log.clone()),
            )
        } else {
            manager.get_idle_notification(
                timeout,
                &globals.seats[seat],
                &qh,
                (tag, self.log.clone()),
            )
        }
    }
    pub(super) fn sync(&mut self, server: &mut WaylandServer) {
        self.client.sync(server);
    }
    pub(super) fn take(&self) -> Vec<(u32, Event)> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
    fn wait(&mut self, server: &mut WaylandServer, count: usize) -> Vec<(u32, Event)> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.log.lock().unwrap().len() < count {
            let fd = server.as_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            let timeout = Timespec::try_from(
                deadline
                    .checked_duration_since(Instant::now())
                    .expect("idle timer did not wake"),
            )
            .unwrap();
            assert_ne!(
                poll(&mut fds, Some(&timeout)).unwrap(),
                0,
                "idle timer did not wake the display poll descriptor"
            );
            server.dispatch().unwrap();
            self.sync(server);
        }
        self.take()
    }
}
fn key(server: &mut WaylandServer, state: KeyState) {
    server.keyboard_key(
        smithay::input::keyboard::Keycode::new(38),
        state,
        smithay::backend::input::InputTime::now(),
    );
}
fn no_readiness(server: &WaylandServer) {
    let fd = server.as_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_eq!(
        poll(&mut fds, Some(&Timespec::default())).unwrap(),
        0,
        "retired idle deadlines left the compositor poll descriptor readable"
    );
}

#[test]
fn notifications_wake_the_display_once_and_keep_tracking_the_logical_seat_after_binding_release() {
    let mut server = WaylandServer::new().unwrap();
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(15, false, 1, 0);
    let _input = observer.watch(15, true, 2, 1);
    observer
        .globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .destroy();
    observer.sync(&mut server);
    let mut events = observer.wait(&mut server, 2);
    events.sort_by_key(|(tag, _)| *tag);
    assert_eq!(events, [(1, Event::Idle), (2, Event::Idle)]);
    no_readiness(&server);
    observer.globals.lock().unwrap().seats[0].release();
    observer.sync(&mut server);
    key(&mut server, KeyState::Pressed);
    observer.sync(&mut server);
    let mut events = observer.take();
    events.sort_by_key(|(tag, _)| *tag);
    assert_eq!(events, [(1, Event::Resumed), (2, Event::Resumed)]);
    let mut events = observer.wait(&mut server, 2);
    events.sort_by_key(|(tag, _)| *tag);
    assert_eq!(events, [(1, Event::Idle), (2, Event::Idle)]);
    no_readiness(&server);
}

#[test]
fn zero_timeouts_and_suspended_input_keep_event_pairs_and_ignore_protocol_requests() {
    let mut server = WaylandServer::new().unwrap();
    let mut observer = Observer::new(&mut server);
    let _notification = observer.watch(0, true, 1, 0);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(1, Event::Idle)]);
    let surface = observer.client.create_surface();
    surface.commit();
    observer.sync(&mut server);
    server.set_input_active(false);
    key(&mut server, KeyState::Pressed);
    server.notify_seat_activity();
    server.set_input_active(true);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    key(&mut server, KeyState::Pressed);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(1, Event::Resumed), (1, Event::Idle)]);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    no_readiness(&server);
}

#[test]
fn notification_destroy_disconnect_and_shutdown_disarm_the_shared_timer() {
    let mut server = WaylandServer::new().unwrap();
    let mut observer = Observer::new(&mut server);
    let notification = observer.watch(u32::MAX, false, 1, 0);
    observer.sync(&mut server);
    notification.destroy();
    observer.sync(&mut server);
    assert_eq!(
        rustix::time::timerfd_gettime(&server.state.idle.timer)
            .unwrap()
            .it_value,
        Timespec::default()
    );
    let _notification = observer.watch(u32::MAX, true, 2, 1);
    observer.sync(&mut server);
    observer.client.disconnect(&mut server);
    assert_eq!(
        rustix::time::timerfd_gettime(&server.state.idle.timer)
            .unwrap()
            .it_value,
        Timespec::default()
    );
    let mut observer = Observer::new(&mut server);
    let _notification = observer.watch(u32::MAX, false, 3, 0);
    observer.sync(&mut server);
    server.shutdown().unwrap();
    assert_eq!(
        rustix::time::timerfd_gettime(&server.state.idle.timer)
            .unwrap()
            .it_value,
        Timespec::default()
    );
    no_readiness(&server);
}

#[test]
fn notification_capacity_disconnects_only_the_offending_client_and_reclaims_its_deadlines() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = Observer::new(&mut server);
    let _notification = healthy.watch(0, true, 1, 0);
    healthy.sync(&mut server);
    healthy.take();
    let mut bad = Observer::new(&mut server);
    let mut notifications = Vec::new();
    for tag in 0..=super::super::idle::MAX_CLIENT_NOTIFICATIONS {
        notifications.push(bad.watch(u32::MAX, false, tag as u32, 0));
    }
    bad.client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(
        bad.client.data.upgrade().is_none(),
        "capacity must retire the offending client"
    );
    let error = loop {
        if let Err(error) = bad.client.queue.blocking_dispatch(&mut bad.client.probe) {
            break error;
        }
    };
    let wayland_client::DispatchError::Backend(wayland_client::backend::WaylandError::Io(error)) =
        error
    else {
        panic!("resource exhaustion must report wl_display.error.no_memory");
    };
    assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
    key(&mut server, KeyState::Pressed);
    healthy.sync(&mut server);
    assert_eq!(healthy.take(), [(1, Event::Resumed), (1, Event::Idle)]);
    no_readiness(&server);
}

#[test]
fn external_idle_inhibition_blocks_only_normal_notifications_and_rearms_on_release() {
    let mut server = WaylandServer::new().unwrap();
    let mut observer = Observer::new(&mut server);
    server.set_external_idle_inhibited(true);
    assert!(server.idle_inhibited());

    let _normal = observer.watch(30, false, 1, 0);
    let _input_only = observer.watch(30, true, 2, 0);
    observer.sync(&mut server);
    // Input-only notification still fires while externally inhibited; normal does not.
    assert_eq!(observer.wait(&mut server, 1), [(2, Event::Idle)]);
    no_readiness(&server);

    // Releasing external inhibition rearms the normal notification timer and fires it.
    server.set_external_idle_inhibited(false);
    assert!(!server.idle_inhibited());
    assert_eq!(observer.wait(&mut server, 1), [(1, Event::Idle)]);
    no_readiness(&server);
}
