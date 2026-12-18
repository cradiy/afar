use smithay::{
    reexports::{
        wayland_protocols::ext::workspace::v1::server::{
            ext_workspace_group_handle_v1 as group, ext_workspace_handle_v1 as handle,
            ext_workspace_manager_v1 as manager,
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, backend::ClientId, protocol::wl_output::WlOutput,
        },
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use super::{ClientState, InputActivity, ObjectId, Resource, SpaceId, SpaceInfo, SpaceKind, State};

const MAX_PENDING_REQUESTS: usize = 64;

pub(super) struct Workspaces {
    display: DisplayHandle,
    managers: Vec<ManagerInstance>,
    dirty: bool,
    synced_space_gen: u64,
}

struct ManagerInstance {
    manager: manager::ExtWorkspaceManagerV1,
    group: group::ExtWorkspaceGroupHandleV1,
    outputs: Vec<WlOutput>,
    workspaces: Vec<WorkspaceInstance>,
    pending: Vec<PendingRequest>,
}

struct WorkspaceInstance {
    space_id: SpaceId,
    handle: handle::ExtWorkspaceHandleV1,
    snapshot: WorkspaceSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceSnapshot {
    id: String,
    name: String,
    coordinates: Vec<u8>,
    state: handle::State,
    capabilities: handle::WorkspaceCapabilities,
}

enum PendingRequest {
    CreateWorkspace(String),
    Activate(SpaceId),
    Remove(SpaceId),
}

struct ManagerGlobal;
struct ManagerData;

struct GroupData {
    manager: ObjectId,
}

struct HandleData {
    manager: ObjectId,
    space: SpaceId,
}

impl Workspaces {
    pub fn new(display: &DisplayHandle) -> Self {
        display.create_global::<State, manager::ExtWorkspaceManagerV1, _>(1, ManagerGlobal);
        Self {
            display: display.clone(),
            managers: Vec::new(),
            dirty: true,
            synced_space_gen: 0,
        }
    }

    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }
}

fn snapshot_for(space: &SpaceInfo, interactive_count: usize) -> WorkspaceSnapshot {
    let id = space.slot.map_or_else(
        || format!("space-{}", space.id.raw()),
        |slot| format!("slot-{slot}"),
    );
    let coordinates = space.slot.map_or_else(Vec::new, |slot| {
        slot.saturating_sub(1).to_ne_bytes().to_vec()
    });
    let state = if space.active {
        handle::State::Active
    } else {
        handle::State::empty()
    };
    let mut capabilities = handle::WorkspaceCapabilities::Activate;
    if !space.active && space.window_count == 0 && interactive_count > 1 {
        capabilities |= handle::WorkspaceCapabilities::Remove;
    }
    WorkspaceSnapshot {
        id,
        name: space.name.clone(),
        coordinates,
        state,
        capabilities,
    }
}

fn client_outputs(state: &State, client: &Client) -> Vec<WlOutput> {
    state
        .outputs
        .iter()
        .flat_map(|output| output.output.client_outputs(client))
        .collect()
}

fn emit_workspace_created(
    manager: &manager::ExtWorkspaceManagerV1,
    group_handle: &group::ExtWorkspaceGroupHandleV1,
    ws_handle: &handle::ExtWorkspaceHandleV1,
    snapshot: &WorkspaceSnapshot,
) {
    manager.workspace(ws_handle);
    ws_handle.id(snapshot.id.clone());
    ws_handle.name(snapshot.name.clone());
    ws_handle.coordinates(snapshot.coordinates.clone());
    ws_handle.state(snapshot.state);
    ws_handle.capabilities(snapshot.capabilities);
    group_handle.workspace_enter(ws_handle);
}

impl State {
    pub(super) fn refresh_workspaces(&mut self) {
        if self.workspaces.managers.is_empty() {
            self.workspaces.dirty = false;
            self.workspaces.synced_space_gen = self.spaces.generation();
            return;
        }
        let space_gen = self.spaces.generation();
        if !self.workspaces.dirty && self.workspaces.synced_space_gen == space_gen {
            return;
        }
        self.workspaces.dirty = false;
        self.workspaces.synced_space_gen = space_gen;
        self.workspaces
            .managers
            .retain(|instance| instance.manager.is_alive() && instance.manager.client().is_some());
        if self.workspaces.managers.is_empty() {
            return;
        }
        let spaces = self.interactive_spaces();
        let interactive_count = spaces.len();
        let snapshots: Vec<(SpaceId, WorkspaceSnapshot)> = spaces
            .iter()
            .map(|space| (space.id, snapshot_for(space, interactive_count)))
            .collect();
        let display = self.workspaces.display.clone();

        let mut managers = std::mem::take(&mut self.workspaces.managers);
        for instance in &mut managers {
            let Some(client) = instance.manager.client() else {
                continue;
            };
            let mut changed = false;

            let current_outputs = client_outputs(self, &client);
            for old in &instance.outputs {
                if !old.is_alive() || !current_outputs.iter().any(|cur| cur == old) {
                    if old.is_alive() {
                        instance.group.output_leave(old);
                    }
                    changed = true;
                }
            }
            for cur in &current_outputs {
                if !instance.outputs.iter().any(|old| old == cur) {
                    instance.group.output_enter(cur);
                    changed = true;
                }
            }
            instance.outputs = current_outputs;

            let mut retained = Vec::with_capacity(instance.workspaces.len());
            for ws in instance.workspaces.drain(..) {
                let still_exists = snapshots.iter().any(|(id, _)| *id == ws.space_id);
                if !still_exists || !ws.handle.is_alive() {
                    if ws.handle.is_alive() {
                        instance.group.workspace_leave(&ws.handle);
                        ws.handle.removed();
                    }
                    changed = true;
                } else {
                    retained.push(ws);
                }
            }
            instance.workspaces = retained;

            for (space_id, next) in &snapshots {
                if let Some(existing) = instance
                    .workspaces
                    .iter_mut()
                    .find(|ws| ws.space_id == *space_id)
                {
                    if existing.snapshot.name != next.name {
                        existing.handle.name(next.name.clone());
                        changed = true;
                    }
                    if existing.snapshot.coordinates != next.coordinates {
                        existing.handle.coordinates(next.coordinates.clone());
                        changed = true;
                    }
                    if existing.snapshot.state != next.state {
                        existing.handle.state(next.state);
                        changed = true;
                    }
                    if existing.snapshot.capabilities != next.capabilities {
                        existing.handle.capabilities(next.capabilities);
                        changed = true;
                    }
                    existing.snapshot = next.clone();
                } else if let Ok(ws_handle) = client.create_resource::<handle::ExtWorkspaceHandleV1, _, State>(
                    &display,
                    instance.manager.version(),
                    HandleData {
                        manager: instance.manager.id(),
                        space: *space_id,
                    },
                ) {
                    emit_workspace_created(&instance.manager, &instance.group, &ws_handle, next);
                    instance.workspaces.push(WorkspaceInstance {
                        space_id: *space_id,
                        handle: ws_handle,
                        snapshot: next.clone(),
                    });
                    changed = true;
                }
            }

            if changed {
                instance.manager.done();
            }
        }
        self.workspaces.managers = managers;
    }

    fn queue_workspace_request(&mut self, manager_id: &ObjectId, request: PendingRequest) {
        if let Some(instance) = self
            .workspaces
            .managers
            .iter_mut()
            .find(|instance| &instance.manager.id() == manager_id)
            && instance.pending.len() < MAX_PENDING_REQUESTS
        {
            instance.pending.push(request);
        }
    }

    fn commit_workspace_requests(&mut self, manager_id: &ObjectId) {
        let Some(pending) = self
            .workspaces
            .managers
            .iter_mut()
            .find(|instance| &instance.manager.id() == manager_id)
            .map(|instance| std::mem::take(&mut instance.pending))
        else {
            return;
        };
        if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
            return;
        }
        for request in pending {
            match request {
                PendingRequest::CreateWorkspace(name) => {
                    let parsed = name
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|slot| (1..=9).contains(slot))
                        .filter(|slot| {
                            !self
                                .interactive_spaces()
                                .iter()
                                .any(|space| space.slot == Some(*slot))
                        });
                    if let Some(slot) = parsed.or_else(|| self.spaces.next_unused_interactive_slot())
                        && self.spaces.ensure_interactive_slot(slot).is_some()
                    {
                        self.placement_update = true;
                    }
                }
                PendingRequest::Activate(space_id) => {
                    if self.spaces.kind(space_id) == Some(SpaceKind::Interactive) {
                        self.switch_space(space_id);
                    }
                }
                PendingRequest::Remove(space_id) => {
                    if self.spaces.kind(space_id) == Some(SpaceKind::Interactive) {
                        self.remove_empty_interactive_space(space_id);
                    }
                }
            }
        }
        self.workspaces.mark_dirty();
        self.refresh_workspaces();
    }
}

impl GlobalDispatch2<manager::ExtWorkspaceManagerV1, State> for ManagerGlobal {
    fn can_view(&self, client: &Client) -> bool {
        ClientState::is_unrestricted(client)
    }

    fn bind(
        &self,
        state: &mut State,
        display: &DisplayHandle,
        client: &Client,
        resource: New<manager::ExtWorkspaceManagerV1>,
        data: &mut DataInit<'_, State>,
    ) {
        let manager = data.init(resource, ManagerData);
        let version = manager.version();
        let Ok(group_handle) = client.create_resource::<group::ExtWorkspaceGroupHandleV1, _, State>(
            display,
            version,
            GroupData {
                manager: manager.id(),
            },
        ) else {
            return;
        };
        manager.workspace_group(&group_handle);
        group_handle.capabilities(group::GroupCapabilities::CreateWorkspace);
        let outputs = client_outputs(state, client);
        for output in &outputs {
            group_handle.output_enter(output);
        }

        let spaces = state.interactive_spaces();
        let interactive_count = spaces.len();
        let mut workspaces = Vec::with_capacity(interactive_count);
        for space in &spaces {
            let snapshot = snapshot_for(space, interactive_count);
            let Ok(ws_handle) = client.create_resource::<handle::ExtWorkspaceHandleV1, _, State>(
                display,
                version,
                HandleData {
                    manager: manager.id(),
                    space: space.id,
                },
            ) else {
                continue;
            };
            emit_workspace_created(&manager, &group_handle, &ws_handle, &snapshot);
            workspaces.push(WorkspaceInstance {
                space_id: space.id,
                handle: ws_handle,
                snapshot,
            });
        }
        manager.done();
        state.workspaces.managers.push(ManagerInstance {
            manager,
            group: group_handle,
            outputs,
            workspaces,
            pending: Vec::new(),
        });
    }
}

impl Dispatch2<manager::ExtWorkspaceManagerV1, State> for ManagerData {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &manager::ExtWorkspaceManagerV1,
        request: manager::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            manager::Request::Commit => state.commit_workspace_requests(&resource.id()),
            manager::Request::Stop => {
                state
                    .workspaces
                    .managers
                    .retain(|instance| instance.manager != *resource);
                resource.finished();
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(
        &self,
        state: &mut State,
        _: ClientId,
        resource: &manager::ExtWorkspaceManagerV1,
    ) {
        state
            .workspaces
            .managers
            .retain(|instance| instance.manager != *resource);
    }
}

impl Dispatch2<group::ExtWorkspaceGroupHandleV1, State> for GroupData {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &group::ExtWorkspaceGroupHandleV1,
        request: group::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            group::Request::CreateWorkspace { workspace } => {
                if state.workspaces.managers.iter().any(|instance| {
                    instance.manager.id() == self.manager && instance.group == *resource
                }) {
                    state.queue_workspace_request(
                        &self.manager,
                        PendingRequest::CreateWorkspace(workspace),
                    );
                }
            }
            group::Request::Destroy => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(
        &self,
        state: &mut State,
        _: ClientId,
        resource: &group::ExtWorkspaceGroupHandleV1,
    ) {
        state
            .workspaces
            .managers
            .retain(|instance| instance.group != *resource);
    }
}

impl Dispatch2<handle::ExtWorkspaceHandleV1, State> for HandleData {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &handle::ExtWorkspaceHandleV1,
        request: handle::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        let is_live_handle = state.workspaces.managers.iter().any(|instance| {
            instance.manager.id() == self.manager
                && instance
                    .workspaces
                    .iter()
                    .any(|ws| ws.handle == *resource && ws.space_id == self.space)
        });
        if !is_live_handle {
            return;
        }
        match request {
            handle::Request::Activate => {
                state.queue_workspace_request(&self.manager, PendingRequest::Activate(self.space));
            }
            handle::Request::Remove => {
                state.queue_workspace_request(&self.manager, PendingRequest::Remove(self.space));
            }
            handle::Request::Deactivate
            | handle::Request::Assign { .. }
            | handle::Request::Destroy => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(
        &self,
        state: &mut State,
        _: ClientId,
        resource: &handle::ExtWorkspaceHandleV1,
    ) {
        if let Some(instance) = state
            .workspaces
            .managers
            .iter_mut()
            .find(|instance| instance.manager.id() == self.manager)
        {
            instance.workspaces.retain(|ws| ws.handle != *resource);
        }
    }
}
