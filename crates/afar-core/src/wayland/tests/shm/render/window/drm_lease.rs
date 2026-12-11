use super::*;
use std::{
    num::NonZeroU32,
    os::{fd::OwnedFd, unix::net::UnixListener},
};
use smithay::reexports::drm::control::connector;
use wayland_client::event_created_child;
use wayland_protocols::wp::{
    drm_lease::v1::client::{
        wp_drm_lease_connector_v1 as lease_connector, wp_drm_lease_device_v1 as lease_device,
        wp_drm_lease_request_v1 as lease_request, wp_drm_lease_v1 as lease,
    },
    security_context::v1::client::wp_security_context_manager_v1 as sec_manager,
};

#[derive(Default)]
struct LeaseConnectorState {
    name: Option<String>,
    description: Option<String>,
    connector_id: Option<u32>,
    done: usize,
    withdrawn: usize,
}

#[derive(Default)]
struct LeaseDeviceState {
    drm_fds: usize,
    done: usize,
    released: usize,
    connectors: Vec<(
        lease_connector::WpDrmLeaseConnectorV1,
        Arc<Mutex<LeaseConnectorState>>,
    )>,
}

#[derive(Default)]
struct LeaseHandleState {
    lease_fds: usize,
    finished: usize,
}

#[derive(Default)]
struct LeaseRegistry {
    device: Option<lease_device::WpDrmLeaseDeviceV1>,
    device_state: Arc<Mutex<LeaseDeviceState>>,
    sec_manager: Option<sec_manager::WpSecurityContextManagerV1>,
    interfaces: Vec<String>,
}

type SharedLeaseRegistry = Arc<Mutex<LeaseRegistry>>;

impl Dispatch<wl_registry::WlRegistry, SharedLeaseRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedLeaseRegistry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut reg = data.lock().unwrap();
            if interface == "wp_drm_lease_device_v1" {
                assert_eq!(version, 1);
                let device_state = reg.device_state.clone();
                reg.device = Some(registry.bind(name, 1, qh, device_state));
            } else if interface == "wp_security_context_manager_v1" {
                reg.sec_manager = Some(registry.bind(name, 1, qh, ()));
            }
            reg.interfaces.push(interface);
        }
    }
}

impl Dispatch<lease_device::WpDrmLeaseDeviceV1, Arc<Mutex<LeaseDeviceState>>> for Probe {
    fn event(
        _: &mut Self,
        _: &lease_device::WpDrmLeaseDeviceV1,
        event: lease_device::Event,
        data: &Arc<Mutex<LeaseDeviceState>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut state = data.lock().unwrap();
        match event {
            lease_device::Event::DrmFd { fd: _ } => state.drm_fds += 1,
            lease_device::Event::Connector { id } => {
                let conn_state = id
                    .data::<Arc<Mutex<LeaseConnectorState>>>()
                    .unwrap()
                    .clone();
                state.connectors.push((id, conn_state));
            }
            lease_device::Event::Done => state.done += 1,
            lease_device::Event::Released => state.released += 1,
            _ => {}
        }
    }

    event_created_child!(Probe, lease_device::WpDrmLeaseDeviceV1, [
        lease_device::EVT_CONNECTOR_OPCODE => (lease_connector::WpDrmLeaseConnectorV1, Arc::new(Mutex::new(LeaseConnectorState::default()))),
    ]);
}

impl Dispatch<lease_connector::WpDrmLeaseConnectorV1, Arc<Mutex<LeaseConnectorState>>> for Probe {
    fn event(
        _: &mut Self,
        _: &lease_connector::WpDrmLeaseConnectorV1,
        event: lease_connector::Event,
        data: &Arc<Mutex<LeaseConnectorState>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut state = data.lock().unwrap();
        match event {
            lease_connector::Event::Name { name } => state.name = Some(name),
            lease_connector::Event::Description { description } => {
                state.description = Some(description)
            }
            lease_connector::Event::ConnectorId { connector_id } => {
                state.connector_id = Some(connector_id)
            }
            lease_connector::Event::Done => state.done += 1,
            lease_connector::Event::Withdrawn => state.withdrawn += 1,
            _ => {}
        }
    }
}

delegate_noop!(Probe: lease_request::WpDrmLeaseRequestV1);

impl Dispatch<lease::WpDrmLeaseV1, Arc<Mutex<LeaseHandleState>>> for Probe {
    fn event(
        _: &mut Self,
        _: &lease::WpDrmLeaseV1,
        event: lease::Event,
        data: &Arc<Mutex<LeaseHandleState>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut state = data.lock().unwrap();
        match event {
            lease::Event::LeaseFd { leased_fd: _ } => state.lease_fds += 1,
            lease::Event::Finished => state.finished += 1,
            _ => {}
        }
    }
}

fn dummy_fd() -> io::Result<OwnedFd> {
    tempfile::tempfile().map(OwnedFd::from)
}

fn connector_handle(id: u32) -> connector::Handle {
    connector::Handle::from(NonZeroU32::new(id).unwrap())
}

fn connect_lease_client(server: &mut WaylandServer) -> (TestClient, SharedLeaseRegistry) {
    let mut client = TestClient::connect(server);
    let reg = SharedLeaseRegistry::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), reg.clone());
    client.sync(server);
    client.sync(server);
    (client, reg)
}

#[test]
fn drm_lease_lifecycle_advertises_grants_withdraws_and_readvertises_across_clients() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_drm_lease(dummy_fd);
    let hmd = connector_handle(42);
    server.sync_drm_lease_connectors(vec![DrmLeaseConnectorInfo {
        handle: hmd,
        name: "DP-2".into(),
        description: "Afar DRM connector DP-2".into(),
    }]);

    let (mut client_a, reg_a) = connect_lease_client(&mut server);
    let (mut client_b, reg_b) = connect_lease_client(&mut server);

    // Both clients receive drm_fd, connector metadata, and device done.
    let (dev_a, conn_a) = {
        let reg = reg_a.lock().unwrap();
        let dev = reg.device.clone().expect("client A sees lease device");
        let dev_state = reg.device_state.lock().unwrap();
        assert_eq!(dev_state.drm_fds, 1);
        assert_eq!(dev_state.done, 1);
        assert_eq!(dev_state.connectors.len(), 1);
        let (conn, conn_state) = &dev_state.connectors[0];
        let cs = conn_state.lock().unwrap();
        assert_eq!(cs.name.as_deref(), Some("DP-2"));
        assert_eq!(cs.description.as_deref(), Some("Afar DRM connector DP-2"));
        assert_eq!(cs.connector_id, Some(42));
        assert_eq!(cs.done, 1);
        assert_eq!(cs.withdrawn, 0);
        (dev, conn.clone())
    };
    let (dev_b, conn_b_state) = {
        let reg = reg_b.lock().unwrap();
        let dev = reg.device.clone().expect("client B sees lease device");
        let dev_state = reg.device_state.lock().unwrap();
        assert_eq!(dev_state.connectors.len(), 1);
        (dev, dev_state.connectors[0].1.clone())
    };

    // Client A requests and receives the lease; client B's connector is withdrawn.
    let req_a = dev_a.create_lease_request(&client_a.queue.handle(), ());
    req_a.request_connector(&conn_a);
    let lease_a_state = Arc::new(Mutex::new(LeaseHandleState::default()));
    let lease_a = req_a.submit(&client_a.queue.handle(), lease_a_state.clone());
    client_a.sync(&mut server);

    let pending = server.take_drm_lease_requests();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].connectors, vec![hmd]);
    assert!(server.complete_drm_lease_request(pending[0].id, Ok(dummy_fd().unwrap())));
    server.flush().unwrap();

    client_a.sync(&mut server);
    client_b.sync(&mut server);
    assert_eq!(lease_a_state.lock().unwrap().lease_fds, 1);
    assert_eq!(lease_a_state.lock().unwrap().finished, 0);
    assert_eq!(conn_b_state.lock().unwrap().withdrawn, 1);

    // Client A destroys its lease: connector stays withheld until KMS revocation completes.
    lease_a.destroy();
    client_a.sync(&mut server);
    let ended = server.take_ended_drm_leases();
    assert_eq!(ended, vec![pending[0].id]);
    client_b.sync(&mut server);
    assert_eq!(
        reg_b.lock().unwrap().device_state.lock().unwrap().connectors.len(),
        1,
        "connector must not be re-advertised before KMS revokes the kernel lease"
    );

    // Once KMS revocation is confirmed, client B receives a fresh leasable connector.
    server.notify_drm_lease_revoked(pending[0].id);
    server.flush().unwrap();
    client_b.sync(&mut server);
    let conn_b2 = {
        let reg = reg_b.lock().unwrap();
        let dev_state = reg.device_state.lock().unwrap();
        assert_eq!(dev_state.connectors.len(), 2);
        assert_eq!(dev_state.connectors[1].1.lock().unwrap().connector_id, Some(42));
        dev_state.connectors[1].0.clone()
    };

    // Client B leases the headset, then the headset unplugs -> active lease finishes.
    let req_b = dev_b.create_lease_request(&client_b.queue.handle(), ());
    req_b.request_connector(&conn_b2);
    let lease_b_state = Arc::new(Mutex::new(LeaseHandleState::default()));
    let _lease_b = req_b.submit(&client_b.queue.handle(), lease_b_state.clone());
    client_b.sync(&mut server);
    let pending_b = server.take_drm_lease_requests();
    assert_eq!(pending_b.len(), 1);
    assert!(server.complete_drm_lease_request(pending_b[0].id, Ok(dummy_fd().unwrap())));
    client_b.sync(&mut server);
    assert_eq!(lease_b_state.lock().unwrap().lease_fds, 1);

    let revoked_on_unplug = server.sync_drm_lease_connectors(Vec::new());
    assert_eq!(revoked_on_unplug, vec![pending_b[0].id]);
    server.flush().unwrap();
    client_b.sync(&mut server);
    assert_eq!(lease_b_state.lock().unwrap().finished, 1);

    // Device detach sends released to bound clients.
    server.disable_drm_lease();
    server.flush().unwrap();
    client_a.sync(&mut server);
    client_b.sync(&mut server);
    assert_eq!(reg_a.lock().unwrap().device_state.lock().unwrap().released, 1);
    assert_eq!(reg_b.lock().unwrap().device_state.lock().unwrap().released, 1);
}

#[test]
fn drm_lease_is_hidden_from_sandboxed_security_context_clients() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_drm_lease(dummy_fd);

    let (mut unrestricted, unrestricted_reg) = connect_lease_client(&mut server);
    let sec_mgr = unrestricted_reg
        .lock()
        .unwrap()
        .sec_manager
        .clone()
        .expect("unrestricted client sees security context manager");
    assert!(
        unrestricted_reg
            .lock()
            .unwrap()
            .interfaces
            .iter()
            .any(|iface| iface == "wp_drm_lease_device_v1")
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (_close, close_fd) = UnixStream::pair().unwrap();
    let ctx = sec_mgr.create_listener(
        listener.as_fd(),
        close_fd.as_fd(),
        &unrestricted.queue.handle(),
        (),
    );
    ctx.set_sandbox_engine("org.example.Sandbox".into());
    ctx.set_app_id("vr-sandbox".into());
    ctx.set_instance_id("1".into());
    ctx.commit();
    unrestricted.sync(&mut server);

    let socket = UnixStream::connect(&path).unwrap();
    let conn = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
    let mut queue = conn.new_event_queue();
    let sandbox_reg = SharedLeaseRegistry::default();
    conn.display()
        .get_registry(&queue.handle(), sandbox_reg.clone());
    conn.flush().unwrap();
    let mut probe = Probe::default();
    roundtrip(&conn, &mut queue, &mut probe, || {
        server.dispatch().unwrap();
    });

    assert!(
        !sandbox_reg
            .lock()
            .unwrap()
            .interfaces
            .iter()
            .any(|iface| iface == "wp_drm_lease_device_v1"),
        "sandboxed security_context clients must not see wp_drm_lease_device_v1"
    );
}

#[test]
fn drm_lease_finishes_withdrawn_connector_submission_and_rejects_empty_lease() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_drm_lease(dummy_fd);
    let hmd = connector_handle(77);
    server.sync_drm_lease_connectors(vec![DrmLeaseConnectorInfo {
        handle: hmd,
        name: "HDMI-A-2".into(),
        description: "Afar DRM connector HDMI-A-2".into(),
    }]);

    let (mut client, reg) = connect_lease_client(&mut server);
    let (dev, conn) = {
        let reg = reg.lock().unwrap();
        let dev = reg.device.clone().unwrap();
        let dev_state = reg.device_state.lock().unwrap();
        (dev, dev_state.connectors[0].0.clone())
    };

    // Withdraw the connector (e.g. VT pause) before the client submits its request:
    // the request must finish gracefully without a WrongDevice protocol error.
    server.set_drm_lease_suspended(true);
    let req = dev.create_lease_request(&client.queue.handle(), ());
    req.request_connector(&conn);
    let lease_state = Arc::new(Mutex::new(LeaseHandleState::default()));
    let _lease = req.submit(&client.queue.handle(), lease_state.clone());
    client.sync(&mut server);
    assert_eq!(lease_state.lock().unwrap().lease_fds, 0);
    assert_eq!(lease_state.lock().unwrap().finished, 1);
    assert!(server.take_drm_lease_requests().is_empty());

    // Submitting an empty lease request must raise the EmptyLease protocol error.
    let empty_req = dev.create_lease_request(&client.queue.handle(), ());
    let empty_state = Arc::new(Mutex::new(LeaseHandleState::default()));
    let _empty_lease = empty_req.submit(&client.queue.handle(), empty_state);
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    server.flush().unwrap();
    let _ = client.queue.dispatch_pending(&mut client.probe);
    if let Some(guard) = client.connection.prepare_read() {
        let _ = guard.read();
    }
    let _ = client.queue.dispatch_pending(&mut client.probe);
    assert!(
        client.connection.protocol_error().is_some_and(|err| {
            err.code == lease_request::Error::EmptyLease as u32
        }),
        "empty lease submission must post wp_drm_lease_request_v1::empty_lease"
    );
}
