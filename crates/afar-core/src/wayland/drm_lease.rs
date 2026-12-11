use std::{
    collections::{HashMap, HashSet},
    io,
    os::fd::{AsFd, OwnedFd},
    sync::Mutex,
};

use smithay::{
    reexports::{
        drm::control::connector,
        wayland_protocols::wp::drm_lease::v1::server::{
            wp_drm_lease_connector_v1 as lease_connector,
            wp_drm_lease_device_v1 as lease_device,
            wp_drm_lease_request_v1 as lease_request,
            wp_drm_lease_v1 as lease,
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource,
            backend::{ClientId, GlobalId},
        },
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use super::{ClientState, ObjectId, State, WaylandServer};

/// Metadata describing one non-desktop DRM connector offered via
/// `wp_drm_lease_device_v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmLeaseConnectorInfo {
    pub handle: connector::Handle,
    pub name: String,
    pub description: String,
}

/// A client lease submission awaiting KMS resource allocation (`create_lease`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDrmLeaseRequest {
    pub id: u64,
    pub connectors: Vec<connector::Handle>,
}

struct ConnectorInstance {
    resource: lease_connector::WpDrmLeaseConnectorV1,
    device_id: ObjectId,
}

struct AdvertisedConnector {
    info: DrmLeaseConnectorInfo,
    leased_by: Option<u64>,
    instances: Vec<ConnectorInstance>,
}

struct PendingLease {
    id: u64,
    connectors: Vec<connector::Handle>,
    resource: lease::WpDrmLeaseV1,
}

struct ActiveLease {
    connectors: Vec<connector::Handle>,
    resource: lease::WpDrmLeaseV1,
}

pub(super) struct DrmLease {
    display: DisplayHandle,
    generation: u64,
    global: Option<GlobalId>,
    open_drm_fd: Option<Box<dyn Fn() -> io::Result<OwnedFd>>>,
    suspended: bool,
    next_lease_id: u64,
    peers: Vec<lease_device::WpDrmLeaseDeviceV1>,
    connectors: Vec<AdvertisedConnector>,
    queued_requests: Vec<PendingLease>,
    inflight_requests: HashMap<u64, PendingLease>,
    active_leases: HashMap<u64, ActiveLease>,
    ended_leases: Vec<u64>,
    pending_revocations: HashMap<u64, Vec<connector::Handle>>,
}

impl DrmLease {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            display: display.clone(),
            generation: 0,
            global: None,
            open_drm_fd: None,
            suspended: false,
            next_lease_id: 1,
            peers: Vec::new(),
            connectors: Vec::new(),
            queued_requests: Vec::new(),
            inflight_requests: HashMap::new(),
            active_leases: HashMap::new(),
            ended_leases: Vec::new(),
            pending_revocations: HashMap::new(),
        }
    }

    fn advertise_connector_to_peer(
        display: &DisplayHandle,
        generation: u64,
        peer: &lease_device::WpDrmLeaseDeviceV1,
        connector: &mut AdvertisedConnector,
    ) -> bool {
        if !peer.is_alive() {
            return false;
        }
        let Ok(client) = display.get_client(peer.id()) else {
            return false;
        };
        let Ok(resource) = client
            .create_resource::<lease_connector::WpDrmLeaseConnectorV1, _, State>(
                display,
                1,
                ConnectorData {
                    generation,
                    device_id: peer.id(),
                    handle: connector.info.handle,
                },
            )
        else {
            return false;
        };
        peer.connector(&resource);
        resource.name(connector.info.name.clone());
        resource.description(connector.info.description.clone());
        resource.connector_id(u32::from(connector.info.handle));
        resource.done();
        connector.instances.push(ConnectorInstance {
            resource,
            device_id: peer.id(),
        });
        true
    }

    fn withdraw_connector_instances(
        connector: &mut AdvertisedConnector,
        dirty_peers: &mut HashSet<ObjectId>,
    ) {
        for instance in connector.instances.drain(..) {
            if instance.resource.is_alive() {
                instance.resource.withdrawn();
                dirty_peers.insert(instance.device_id);
            }
        }
    }

    fn send_done_to_peers(&mut self, dirty_peers: &HashSet<ObjectId>) {
        self.peers.retain(|peer| peer.is_alive());
        for peer in &self.peers {
            if dirty_peers.contains(&peer.id()) {
                peer.done();
            }
        }
    }

    fn finish_requests_referencing(&mut self, handle: connector::Handle) {
        let mut remaining = Vec::with_capacity(self.queued_requests.len());
        for req in self.queued_requests.drain(..) {
            if req.connectors.contains(&handle) {
                if req.resource.is_alive() {
                    req.resource.finished();
                }
            } else {
                remaining.push(req);
            }
        }
        self.queued_requests = remaining;

        let doomed: Vec<u64> = self
            .inflight_requests
            .iter()
            .filter_map(|(&id, req)| req.connectors.contains(&handle).then_some(id))
            .collect();
        for id in doomed {
            if let Some(req) = self.inflight_requests.remove(&id)
                && req.resource.is_alive()
            {
                req.resource.finished();
            }
        }
    }

    fn advertise_available_connectors(
        &mut self,
        filter: Option<&[connector::Handle]>,
        dirty_peers: &mut HashSet<ObjectId>,
    ) {
        if self.suspended {
            return;
        }
        self.peers.retain(|peer| peer.is_alive());
        let peers = self.peers.clone();
        for peer in &peers {
            let mut advertised_any = false;
            for connector in &mut self.connectors {
                if connector.leased_by.is_some() {
                    continue;
                }
                if let Some(filter) = filter
                    && !filter.contains(&connector.info.handle)
                {
                    continue;
                }
                if connector
                    .instances
                    .iter()
                    .any(|instance| instance.device_id == peer.id() && instance.resource.is_alive())
                {
                    continue;
                }
                if Self::advertise_connector_to_peer(&self.display, self.generation, peer, connector) {
                    advertised_any = true;
                }
            }
            if advertised_any {
                dirty_peers.insert(peer.id());
            }
        }
    }
}

pub(super) struct DeviceGlobal {
    generation: u64,
}

pub(super) struct DeviceData {
    generation: u64,
}

pub(super) struct ConnectorData {
    generation: u64,
    device_id: ObjectId,
    handle: connector::Handle,
}

pub(super) struct RequestData {
    generation: u64,
    device_id: ObjectId,
    connectors: Mutex<Vec<(connector::Handle, lease_connector::WpDrmLeaseConnectorV1)>>,
}

pub(super) struct LeaseData {
    generation: u64,
    id: u64,
}

impl GlobalDispatch2<lease_device::WpDrmLeaseDeviceV1, State> for DeviceGlobal {
    fn bind(
        &self,
        state: &mut State,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<lease_device::WpDrmLeaseDeviceV1>,
        data_init: &mut DataInit<'_, State>,
    ) {
        let device = data_init.init(
            resource,
            DeviceData {
                generation: self.generation,
            },
        );
        let lease_state = &mut state.drm_lease;
        if lease_state.generation != self.generation {
            device.released();
            return;
        }
        let Some(open_drm_fd) = lease_state.open_drm_fd.as_ref() else {
            device.released();
            return;
        };
        let Ok(fd) = open_drm_fd() else {
            device.released();
            return;
        };
        device.drm_fd(fd.as_fd());
        if !lease_state.suspended {
            let display = lease_state.display.clone();
            let generation = lease_state.generation;
            for connector in &mut lease_state.connectors {
                if connector.leased_by.is_none() {
                    let _ = DrmLease::advertise_connector_to_peer(
                        &display, generation, &device, connector,
                    );
                }
            }
        }
        device.done();
        lease_state.peers.push(device);
    }

    fn can_view(&self, client: &Client) -> bool {
        ClientState::is_unrestricted(client)
    }
}

impl Dispatch2<lease_device::WpDrmLeaseDeviceV1, State> for DeviceData {
    fn request(
        &self,
        state: &mut State,
        _client: &Client,
        resource: &lease_device::WpDrmLeaseDeviceV1,
        request: lease_device::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            lease_device::Request::CreateLeaseRequest { id } => {
                data_init.init(
                    id,
                    RequestData {
                        generation: self.generation,
                        device_id: resource.id(),
                        connectors: Mutex::new(Vec::new()),
                    },
                );
            }
            lease_device::Request::Release => {
                if state.drm_lease.generation == self.generation {
                    state.drm_lease.peers.retain(|peer| peer != resource);
                }
                resource.released();
            }
            _ => {}
        }
    }

    fn destroyed(
        &self,
        state: &mut State,
        _client: ClientId,
        resource: &lease_device::WpDrmLeaseDeviceV1,
    ) {
        if state.drm_lease.generation == self.generation {
            state.drm_lease.peers.retain(|peer| peer != resource);
            for connector in &mut state.drm_lease.connectors {
                connector
                    .instances
                    .retain(|instance| instance.device_id != resource.id());
            }
        }
    }
}

impl Dispatch2<lease_connector::WpDrmLeaseConnectorV1, State> for ConnectorData {
    fn request(
        &self,
        _state: &mut State,
        _client: &Client,
        _resource: &lease_connector::WpDrmLeaseConnectorV1,
        _request: lease_connector::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
    }

    fn destroyed(
        &self,
        state: &mut State,
        _client: ClientId,
        resource: &lease_connector::WpDrmLeaseConnectorV1,
    ) {
        if state.drm_lease.generation == self.generation {
            for connector in &mut state.drm_lease.connectors {
                connector
                    .instances
                    .retain(|instance| instance.resource != *resource);
            }
        }
    }
}

impl Dispatch2<lease_request::WpDrmLeaseRequestV1, State> for RequestData {
    fn request(
        &self,
        state: &mut State,
        _client: &Client,
        resource: &lease_request::WpDrmLeaseRequestV1,
        request: lease_request::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            lease_request::Request::RequestConnector { connector } => {
                let data = connector
                    .data::<ConnectorData>()
                    .expect("DRM lease connector carries ConnectorData");
                if data.generation != self.generation || data.device_id != self.device_id {
                    resource.post_error(
                        lease_request::Error::WrongDevice,
                        "connector does not belong to this wp_drm_lease_device_v1",
                    );
                    return;
                }
                let mut requested = self.connectors.lock().unwrap();
                if requested.iter().any(|(handle, _)| *handle == data.handle) {
                    resource.post_error(
                        lease_request::Error::DuplicateConnector,
                        "connector was requested more than once in the same lease",
                    );
                    return;
                }
                requested.push((data.handle, connector));
            }
            lease_request::Request::Submit { id } => {
                let requested = std::mem::take(&mut *self.connectors.lock().unwrap());
                if requested.is_empty() {
                    let _ = data_init.init(
                        id,
                        LeaseData {
                            generation: self.generation,
                            id: 0,
                        },
                    );
                    resource.post_error(
                        lease_request::Error::EmptyLease,
                        "DRM lease request must include at least one connector",
                    );
                    return;
                }
                let lease_state = &mut state.drm_lease;
                let eligible = lease_state.generation == self.generation
                    && !lease_state.suspended
                    && requested.iter().all(|(handle, conn_res)| {
                        lease_state.connectors.iter().any(|connector| {
                            connector.info.handle == *handle
                                && connector.leased_by.is_none()
                                && connector
                                    .instances
                                    .iter()
                                    .any(|instance| instance.resource == *conn_res)
                        })
                    });
                if !eligible {
                    let lease_obj = data_init.init(
                        id,
                        LeaseData {
                            generation: self.generation,
                            id: 0,
                        },
                    );
                    lease_obj.finished();
                    return;
                }
                let lease_id = lease_state.next_lease_id;
                lease_state.next_lease_id = lease_state
                    .next_lease_id
                    .checked_add(1)
                    .expect("DRM lease identifier counter exhausted");
                let lease_obj = data_init.init(
                    id,
                    LeaseData {
                        generation: self.generation,
                        id: lease_id,
                    },
                );
                let connectors = requested.into_iter().map(|(handle, _)| handle).collect();
                lease_state.queued_requests.push(PendingLease {
                    id: lease_id,
                    connectors,
                    resource: lease_obj,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch2<lease::WpDrmLeaseV1, State> for LeaseData {
    fn request(
        &self,
        _state: &mut State,
        _client: &Client,
        _resource: &lease::WpDrmLeaseV1,
        _request: lease::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
    }

    fn destroyed(&self, state: &mut State, _client: ClientId, _resource: &lease::WpDrmLeaseV1) {
        if self.id == 0 || state.drm_lease.generation != self.generation {
            return;
        }
        state
            .drm_lease
            .queued_requests
            .retain(|req| req.id != self.id);
        if let Some(active) = state.drm_lease.active_leases.remove(&self.id) {
            state
                .drm_lease
                .pending_revocations
                .insert(self.id, active.connectors);
            state.drm_lease.ended_leases.push(self.id);
        }
    }
}

impl WaylandServer {
    /// Advertise `wp_drm_lease_device_v1` v1 for a direct primary DRM device.
    /// `open_drm_fd` must return a fresh non-master file descriptor on each call.
    pub fn enable_drm_lease(
        &mut self,
        open_drm_fd: impl Fn() -> io::Result<OwnedFd> + 'static,
    ) {
        self.disable_drm_lease();
        let lease_state = &mut self.state.drm_lease;
        lease_state.generation = lease_state
            .generation
            .checked_add(1)
            .expect("DRM lease device generation counter exhausted");
        let generation = lease_state.generation;
        lease_state.open_drm_fd = Some(Box::new(open_drm_fd));
        lease_state.global = Some(
            self.display
                .handle()
                .create_global::<State, lease_device::WpDrmLeaseDeviceV1, _>(
                    1,
                    DeviceGlobal { generation },
                ),
        );
    }

    /// Withdraw `wp_drm_lease_device_v1`, finishing any active leases and
    /// releasing bound device objects.
    pub fn disable_drm_lease(&mut self) {
        let lease_state = &mut self.state.drm_lease;
        lease_state.generation = lease_state.generation.wrapping_add(1);
        if let Some(global) = lease_state.global.take() {
            self.display.handle().remove_global::<State>(global);
        }
        lease_state.open_drm_fd = None;
        for req in lease_state.queued_requests.drain(..) {
            if req.resource.is_alive() {
                req.resource.finished();
            }
        }
        for (_, req) in lease_state.inflight_requests.drain() {
            if req.resource.is_alive() {
                req.resource.finished();
            }
        }
        for (_, active) in lease_state.active_leases.drain() {
            if active.resource.is_alive() {
                active.resource.finished();
            }
        }
        for mut connector in lease_state.connectors.drain(..) {
            for instance in connector.instances.drain(..) {
                if instance.resource.is_alive() {
                    instance.resource.withdrawn();
                }
            }
        }
        for peer in lease_state.peers.drain(..) {
            if peer.is_alive() {
                peer.released();
            }
        }
        lease_state.ended_leases.clear();
        lease_state.pending_revocations.clear();
        lease_state.suspended = false;
    }

    /// Synchronize the set of connected non-desktop connectors eligible for
    /// leasing. Returns lease IDs that were finished because their connector
    /// disappeared.
    pub fn sync_drm_lease_connectors(&mut self, next: Vec<DrmLeaseConnectorInfo>) -> Vec<u64> {
        let lease_state = &mut self.state.drm_lease;
        let mut dirty_peers = HashSet::new();
        let mut finished_leases = Vec::new();

        // Remove disappeared connectors and finish any leases/requests referencing them.
        let mut removed_handles = Vec::new();
        let mut retained = Vec::with_capacity(lease_state.connectors.len());
        for mut existing in lease_state.connectors.drain(..) {
            if let Some(updated) = next
                .iter()
                .find(|info| info.handle == existing.info.handle)
            {
                if existing.info != *updated {
                    existing.info = updated.clone();
                    DrmLease::withdraw_connector_instances(&mut existing, &mut dirty_peers);
                }
                retained.push(existing);
            } else {
                removed_handles.push(existing.info.handle);
                DrmLease::withdraw_connector_instances(&mut existing, &mut dirty_peers);
            }
        }
        lease_state.connectors = retained;

        for handle in removed_handles {
            lease_state.finish_requests_referencing(handle);
            let doomed: Vec<u64> = lease_state
                .active_leases
                .iter()
                .filter_map(|(&id, active)| active.connectors.contains(&handle).then_some(id))
                .collect();
            for id in doomed {
                if let Some(active) = lease_state.active_leases.remove(&id)
                    && active.resource.is_alive()
                {
                    active.resource.finished();
                }
                finished_leases.push(id);
            }
        }

        // Add newly appeared connectors.
        for info in next {
            if !lease_state
                .connectors
                .iter()
                .any(|existing| existing.info.handle == info.handle)
            {
                lease_state.connectors.push(AdvertisedConnector {
                    info,
                    leased_by: None,
                    instances: Vec::new(),
                });
            }
        }

        lease_state.advertise_available_connectors(None, &mut dirty_peers);
        lease_state.send_done_to_peers(&dirty_peers);
        finished_leases
    }

    /// Temporarily withdraw (on VT pause or session lock) or re-advertise
    /// leasable connectors. Active kernel leases should be revoked via
    /// `finish_drm_lease` alongside suspending.
    pub fn set_drm_lease_suspended(&mut self, suspended: bool) {
        let lease_state = &mut self.state.drm_lease;
        if lease_state.suspended == suspended {
            return;
        }
        lease_state.suspended = suspended;
        let mut dirty_peers = HashSet::new();
        if suspended {
            for req in lease_state.queued_requests.drain(..) {
                if req.resource.is_alive() {
                    req.resource.finished();
                }
            }
            for (_, req) in lease_state.inflight_requests.drain() {
                if req.resource.is_alive() {
                    req.resource.finished();
                }
            }
            for connector in &mut lease_state.connectors {
                DrmLease::withdraw_connector_instances(connector, &mut dirty_peers);
            }
        } else {
            lease_state.advertise_available_connectors(None, &mut dirty_peers);
        }
        lease_state.send_done_to_peers(&dirty_peers);
    }

    /// Drain newly submitted client lease requests for the direct backend to
    /// validate and satisfy with kernel `create_lease`.
    pub fn take_drm_lease_requests(&mut self) -> Vec<PendingDrmLeaseRequest> {
        let lease_state = &mut self.state.drm_lease;
        let mut out = Vec::new();
        for req in lease_state.queued_requests.drain(..) {
            if !req.resource.is_alive() {
                continue;
            }
            out.push(PendingDrmLeaseRequest {
                id: req.id,
                connectors: req.connectors.clone(),
            });
            lease_state.inflight_requests.insert(req.id, req);
        }
        out
    }

    /// Complete a pending lease request returned by `take_drm_lease_requests`.
    /// Returns `true` if `Ok(fd)` was delivered to a live client; returns `false`
    /// if the request was denied or the client destroyed the lease before delivery
    /// (in which case the caller must immediately revoke the kernel lease).
    pub fn complete_drm_lease_request(
        &mut self,
        id: u64,
        result: Result<OwnedFd, ()>,
    ) -> bool {
        let lease_state = &mut self.state.drm_lease;
        let Some(pending) = lease_state.inflight_requests.remove(&id) else {
            return false;
        };
        let Ok(fd) = result else {
            if pending.resource.is_alive() {
                pending.resource.finished();
            }
            return false;
        };
        if !pending.resource.is_alive() || lease_state.suspended {
            if pending.resource.is_alive() {
                pending.resource.finished();
            }
            return false;
        }
        let all_free = pending.connectors.iter().all(|handle| {
            lease_state
                .connectors
                .iter()
                .any(|c| c.info.handle == *handle && c.leased_by.is_none())
        });
        if !all_free {
            pending.resource.finished();
            return false;
        }
        pending.resource.lease_fd(fd.as_fd());
        let mut dirty_peers = HashSet::new();
        for handle in &pending.connectors {
            if let Some(connector) = lease_state
                .connectors
                .iter_mut()
                .find(|c| c.info.handle == *handle)
            {
                connector.leased_by = Some(id);
                DrmLease::withdraw_connector_instances(connector, &mut dirty_peers);
            }
        }
        lease_state.active_leases.insert(
            id,
            ActiveLease {
                connectors: pending.connectors,
                resource: pending.resource,
            },
        );
        lease_state.send_done_to_peers(&dirty_peers);
        true
    }

    /// Drain IDs of active leases destroyed by their client (explicit `destroy`
    /// or client disconnect). Call `notify_drm_lease_revoked(id)` after revoking
    /// the kernel lease so the connectors can be re-advertised safely.
    pub fn take_ended_drm_leases(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.state.drm_lease.ended_leases)
    }

    /// Mark a client-destroyed lease as revoked in KMS and re-advertise any
    /// still-connected connectors to waiting clients.
    pub fn notify_drm_lease_revoked(&mut self, id: u64) {
        let lease_state = &mut self.state.drm_lease;
        let Some(handles) = lease_state.pending_revocations.remove(&id) else {
            return;
        };
        for handle in &handles {
            if let Some(connector) = lease_state
                .connectors
                .iter_mut()
                .find(|c| c.info.handle == *handle && c.leased_by == Some(id))
            {
                connector.leased_by = None;
            }
        }
        let mut dirty_peers = HashSet::new();
        lease_state.advertise_available_connectors(Some(&handles), &mut dirty_peers);
        lease_state.send_done_to_peers(&dirty_peers);
    }

    /// Compositor-initiated revocation of an active or inflight lease (for
    /// example on connector unplug, VT switch, or session lock).
    pub fn finish_drm_lease(&mut self, id: u64) {
        let lease_state = &mut self.state.drm_lease;
        lease_state.queued_requests.retain(|req| {
            if req.id == id {
                if req.resource.is_alive() {
                    req.resource.finished();
                }
                false
            } else {
                true
            }
        });
        if let Some(req) = lease_state.inflight_requests.remove(&id)
            && req.resource.is_alive()
        {
            req.resource.finished();
        }
        let released = if let Some(active) = lease_state.active_leases.remove(&id) {
            if active.resource.is_alive() {
                active.resource.finished();
            }
            Some(active.connectors)
        } else {
            lease_state.pending_revocations.remove(&id)
        };
        lease_state.ended_leases.retain(|&ended| ended != id);
        if let Some(handles) = released {
            for handle in &handles {
                if let Some(connector) = lease_state
                    .connectors
                    .iter_mut()
                    .find(|c| c.info.handle == *handle && c.leased_by == Some(id))
                {
                    connector.leased_by = None;
                }
            }
            let mut dirty_peers = HashSet::new();
            lease_state.advertise_available_connectors(Some(&handles), &mut dirty_peers);
            lease_state.send_done_to_peers(&dirty_peers);
        }
    }
}
