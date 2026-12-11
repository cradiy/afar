use super::{
    ClientState, ObjectId, OutputConfiguration, OutputDescription, OutputScale, OutputVrr,
    Resource, State, WaylandServer,
    output_power::OutputPower,
    output_scale::{RuntimeOutputGeometry, Scaling},
};
use smithay::{
    output::{Mode, WeakOutput},
    reexports::{
        wayland_protocols_wlr::output_management::v1::server::{
            zwlr_output_configuration_head_v1 as head_config,
            zwlr_output_configuration_v1 as config, zwlr_output_head_v1 as head,
            zwlr_output_manager_v1 as manager, zwlr_output_mode_v1 as mode,
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, WEnum,
            backend::{ClientId, GlobalId},
            protocol::wl_output,
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER, Transform},
    wayland::{Dispatch2, GlobalDispatch2},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, PartialEq)]
struct Snapshot {
    identity: WeakOutput,
    backend: WeakOutput,
    enabled: bool,
    name: String,
    description: String,
    make: String,
    model: String,
    serial_number: String,
    physical: (i32, i32),
    modes: Vec<Mode>,
    preferred: Option<Mode>,
    configuration: OutputConfiguration,
    vrr_supported: bool,
    adaptive_sync: bool,
}
impl Snapshot {
    fn read(output: &super::output::SceneOutput) -> Self {
        let props = output.output.physical_properties();
        let backend = output.output.downgrade();
        let effective_vrr = output.runtime_vrr.or(output.config.vrr).unwrap_or_default();
        Self {
            identity: output
                .management_head
                .clone()
                .unwrap_or_else(|| backend.clone()),
            backend,
            enabled: true,
            name: output.output.name(),
            description: output.output.description(),
            make: props.make,
            model: props.model,
            serial_number: props.serial_number,
            physical: (props.size.w, props.size.h),
            modes: output.output.modes(),
            preferred: output.output.preferred_mode(),
            configuration: output.configuration,
            vrr_supported: output.vrr_supported,
            adaptive_sync: output.vrr_supported && effective_vrr != OutputVrr::Off,
        }
    }
}
struct AdvertisedHead {
    resource: head::ZwlrOutputHeadV1,
    identity: WeakOutput,
    modes: Vec<(Mode, bool, mode::ZwlrOutputModeV1)>,
}
struct Peer {
    manager: manager::ZwlrOutputManagerV1,
    heads: Vec<AdvertisedHead>,
}
pub(super) struct Management {
    _global: GlobalId,
    display: DisplayHandle,
    serial: u32,
    current: Vec<Snapshot>,
    peers: HashMap<ObjectId, Peer>,
    positioning: Positioning,
    allow_hardware_changes: bool,
    parked: Vec<ParkedOutput>,
    pending: Option<PendingChange>,
    applying: Option<config::ZwlrOutputConfigurationV1>,
}

struct ParkedOutput {
    head: Snapshot,
    scaling: Scaling,
    vrr_supported: bool,
    runtime_vrr: Option<OutputVrr>,
}

#[derive(Clone, Copy)]
pub enum OutputHardwareChange {
    Enabled(bool),
    Mode(Mode),
}

struct PendingChange {
    resource: config::ZwlrOutputConfigurationV1,
    output: WeakOutput,
    change: OutputHardwareChange,
    test_only: bool,
    geometry: Vec<RuntimeOutputGeometry>,
    manual: bool,
}

#[derive(PartialEq, Eq)]
enum Positioning {
    Fixed,
    Automatic,
    Manual,
}

pub(super) struct Manager;
pub(super) struct Head {
    identity: WeakOutput,
}
pub(super) struct OutputMode {
    identity: WeakOutput,
    value: Mode,
    active: AtomicBool,
}
pub(super) struct Configuration {
    transaction: Arc<Mutex<Transaction>>,
}
struct Transaction {
    serial: u32,
    identities: Vec<WeakOutput>,
    used: bool,
    selected: Vec<Selected>,
    children: Vec<head_config::ZwlrOutputConfigurationHeadV1>,
}
struct Selected {
    identity: WeakOutput,
    enabled: bool,
    properties: Arc<Mutex<Properties>>,
}
#[derive(Default)]
struct Properties {
    mode: Option<ModeRequest>,
    position: Option<(i32, i32)>,
    transform: Option<wl_output::Transform>,
    scale: Option<f64>,
    adaptive_sync: Option<head::AdaptiveSyncState>,
}
enum ModeRequest {
    Advertised(Mode),
    Custom(i32, i32, i32),
}
pub(super) struct ConfigurationHead {
    transaction: Weak<Mutex<Transaction>>,
    configuration: config::ZwlrOutputConfigurationV1,
    properties: Arc<Mutex<Properties>>,
    identity: WeakOutput,
}

fn destroy<R: Resource>(resource: &R) {
    if let Some(handle) = resource.handle().upgrade() {
        let _ = handle.destroy_object::<State>(&resource.id());
    }
}
impl AdvertisedHead {
    fn finish(self) {
        // Keep finished objects inert until client release (v3+) or disconnect
        // instead of reusing IDs before the client dispatches finished.
        for (_, _, mode) in self.modes {
            mode.data::<OutputMode>()
                .unwrap()
                .active
                .store(false, Ordering::Relaxed);
            if mode.is_alive() {
                mode.finished();
            }
        }
        if self.resource.is_alive() {
            self.resource.finished();
        }
    }
    fn update(&mut self, current: &Snapshot, previous: Option<&Snapshot>, display: &DisplayHandle) {
        if !self.resource.is_alive() {
            return;
        }
        self.modes.retain(|(value, preferred, resource)| {
            if !resource.is_alive() {
                return false;
            }
            if current.modes.contains(value) && *preferred == (current.preferred == Some(*value)) {
                true
            } else {
                resource
                    .data::<OutputMode>()
                    .unwrap()
                    .active
                    .store(false, Ordering::Relaxed);
                resource.finished();
                false
            }
        });
        let Some(client) = self.resource.client() else {
            return;
        };
        let mode_version = self.resource.version().min(3);
        for value in &current.modes {
            if self.modes.iter().any(|(mode, _, _)| mode == value) {
                continue;
            }
            let Ok(resource) = client.create_resource::<mode::ZwlrOutputModeV1, _, State>(
                display,
                mode_version,
                OutputMode {
                    identity: self.identity.clone(),
                    value: *value,
                    active: AtomicBool::new(true),
                },
            ) else {
                return;
            };
            self.resource.mode(&resource);
            resource.size(value.size.w, value.size.h);
            if value.refresh > 0 {
                resource.refresh(value.refresh);
            }
            let preferred = current.preferred == Some(*value);
            if preferred {
                resource.preferred();
            }
            self.modes.push((*value, preferred, resource));
        }
        if previous.is_none_or(|old| old.enabled != current.enabled) {
            self.resource.enabled(i32::from(current.enabled));
        }
        if !current.enabled {
            return;
        }
        let previous = previous.filter(|old| old.enabled);
        if previous.is_none_or(|old| old.configuration.transform != current.configuration.transform)
        {
            self.resource
                .transform(current.configuration.transform.into());
        }
        if previous.is_none_or(|old| {
            old.configuration.size != current.configuration.size
                || old.configuration.refresh_millihertz != current.configuration.refresh_millihertz
                || old.preferred != current.preferred
        }) {
            let (_, _, mode) = self
                .modes
                .iter()
                .find(|(mode, _, _)| {
                    mode.size == current.configuration.size
                        && mode.refresh == current.configuration.refresh_millihertz
                })
                .expect("current output mode was advertised");
            self.resource.current_mode(mode);
        }
        if previous.is_none_or(|old| old.configuration.location != current.configuration.location) {
            self.resource.position(
                current.configuration.location.x,
                current.configuration.location.y,
            );
        }
        if previous.is_none_or(|old| old.configuration.scale != current.configuration.scale) {
            self.resource.scale(current.configuration.scale);
        }
        if self.resource.version() >= 4
            && previous.is_none_or(|old| old.adaptive_sync != current.adaptive_sync)
        {
            self.resource.adaptive_sync(if current.adaptive_sync {
                head::AdaptiveSyncState::Enabled
            } else {
                head::AdaptiveSyncState::Disabled
            });
        }
    }
}
impl Peer {
    fn update(&mut self, current: &[Snapshot], previous: &[Snapshot], display: &DisplayHandle) {
        let mut index = 0;
        while index < self.heads.len() {
            if current
                .iter()
                .any(|output| output.identity == self.heads[index].identity)
            {
                index += 1;
            } else {
                self.heads.remove(index).finish();
            }
        }
        for current in current {
            let index = self
                .heads
                .iter()
                .position(|head| head.identity == current.identity);
            let fresh = index.is_none();
            let index = if let Some(index) = index {
                index
            } else {
                let Some(client) = self.manager.client() else {
                    return;
                };
                let head_version = self.manager.version();
                let Ok(resource) = client.create_resource::<head::ZwlrOutputHeadV1, _, State>(
                    display,
                    head_version,
                    Head {
                        identity: current.identity.clone(),
                    },
                ) else {
                    return;
                };
                self.manager.head(&resource);
                resource.name(current.name.clone());
                resource.description(current.description.clone());
                if head_version >= 2 {
                    if !current.make.is_empty() {
                        resource.make(current.make.clone());
                    }
                    if !current.model.is_empty() {
                        resource.model(current.model.clone());
                    }
                    if !current.serial_number.is_empty() {
                        resource.serial_number(current.serial_number.clone());
                    }
                }
                if current.physical.0 > 0 && current.physical.1 > 0 {
                    resource.physical_size(current.physical.0, current.physical.1);
                }
                self.heads.push(AdvertisedHead {
                    resource,
                    identity: current.identity.clone(),
                    modes: Vec::new(),
                });
                self.heads.len() - 1
            };
            let previous = if fresh {
                None
            } else {
                previous
                    .iter()
                    .find(|output| output.identity == current.identity)
            };
            self.heads[index].update(current, previous, display);
        }
    }
    fn finish(self) {
        for head in self.heads {
            head.finish();
        }
    }
}

impl WaylandServer {
    /// Standard output-management v4 exposes published heads, scale, positioning,
    /// modes, metadata (`make`/`model`/`serial_number`), and `adaptive_sync`.
    pub fn enable_output_management(&mut self) {
        assert!(self.state.output_management.is_none());
        let display = self.display.handle();
        self.state.output_management = Some(Management {
            _global: display.create_global::<State, manager::ZwlrOutputManagerV1, _>(4, Manager),
            display,
            serial: SERIAL_COUNTER.next_serial().into(),
            current: Vec::new(),
            peers: HashMap::new(),
            positioning: Positioning::Fixed,
            allow_hardware_changes: false,
            parked: Vec::new(),
            pending: None,
            applying: None,
        });
        self.state.refresh_output_management();
    }

    /// Allows clients to arrange outputs owned by the compositor.
    pub fn enable_output_positioning(&mut self) {
        self.state.output_management.as_mut().unwrap().positioning = Positioning::Automatic;
    }

    pub fn output_positions_are_manual(&self) -> bool {
        self.state
            .output_management
            .as_ref()
            .is_some_and(|management| management.positioning == Positioning::Manual)
    }

    pub fn enable_output_hardware_changes(&mut self) {
        self.state
            .output_management
            .as_mut()
            .unwrap()
            .allow_hardware_changes = true;
    }

    /// The DRM owner must confirm the scanout transition before publishing it.
    pub fn pending_output_change(&self) -> Option<(&WeakOutput, OutputHardwareChange, bool)> {
        let pending = self.state.output_management.as_ref()?.pending.as_ref()?;
        Some((&pending.output, pending.change, pending.test_only))
    }

    pub fn reject_output_change(&mut self) {
        self.state
            .output_management
            .as_mut()
            .unwrap()
            .pending
            .take()
            .unwrap()
            .resource
            .failed();
    }

    fn park_output_record(&mut self, target: &WeakOutput) {
        let output = self.state.outputs.get(target).unwrap();
        let mut head = Snapshot::read(output);
        head.enabled = false;
        let scaling = output.scaling;
        let vrr_supported = output.vrr_supported;
        let runtime_vrr = output.runtime_vrr;
        if let Some(management) = self.state.output_management.as_mut()
            && !management
                .parked
                .iter()
                .any(|parked| &parked.head.backend == target)
        {
            management.parked.push(ParkedOutput {
                head,
                scaling,
                vrr_supported,
                runtime_vrr,
            });
        }
        self.remove_output(target);
        self.confirm_removed_output_lock(target);
    }

    fn unpark_output_record(
        &mut self,
        target: &WeakOutput,
        description: &OutputDescription,
    ) -> Option<WeakOutput> {
        let management = self.state.output_management.as_mut()?;
        let index = management
            .parked
            .iter()
            .position(|parked| &parked.head.backend == target)?;
        let parked = management.parked.remove(index);
        let headless = self.state.outputs.is_empty();
        let output = self.install_output(
            description.clone(),
            parked.head.configuration,
            parked.scaling,
            OutputPower::new(self.state.output_power.available()),
        );
        let identity = output.downgrade();
        let inserted = self.state.outputs.get_mut(&identity).unwrap();
        inserted.management_head = Some(parked.head.identity);
        inserted.vrr_supported = parked.vrr_supported;
        inserted.runtime_vrr = parked.runtime_vrr;
        if headless {
            self.restore_headless_output(&output);
        }
        Some(identity)
    }

    /// Parks an active output (e.g. a closed laptop lid panel) while keeping its
    /// management head metadata and geometry so it can be restored cleanly later.
    pub fn park_output(&mut self, identity: &WeakOutput) -> bool {
        if self.state.outputs.get(identity).is_none() {
            return false;
        }
        if self
            .state
            .output_management
            .as_ref()
            .is_some_and(|management| {
                management
                    .pending
                    .as_ref()
                    .is_some_and(|pending| &pending.output == identity)
            })
        {
            self.reject_output_change();
        }
        self.park_output_record(identity);
        true
    }

    /// Restores a previously parked output with updated hardware description.
    pub fn unpark_output(
        &mut self,
        identity: &WeakOutput,
        description: &OutputDescription,
    ) -> Option<WeakOutput> {
        if self
            .state
            .output_management
            .as_ref()
            .is_some_and(|management| {
                management
                    .pending
                    .as_ref()
                    .is_some_and(|pending| &pending.output == identity)
            })
        {
            self.reject_output_change();
        }
        let new_identity = self.unpark_output_record(identity, description)?;
        self.state.refresh_output_configuration();
        Some(new_identity)
    }

    pub fn finish_output_change(&mut self, description: &OutputDescription) -> Option<WeakOutput> {
        let management = self.state.output_management.as_mut().unwrap();
        let mut pending = management.pending.take().unwrap();
        if pending.test_only {
            pending.resource.succeeded();
            return None;
        }
        management.applying = Some(pending.resource);
        let new_identity = match pending.change {
            OutputHardwareChange::Enabled(true) => {
                let target = pending.output.clone();
                let identity = self.unpark_output_record(&target, description).unwrap();
                for change in &mut pending.geometry {
                    if change.output == target {
                        change.output = identity.clone();
                    }
                }
                Some(identity)
            }
            OutputHardwareChange::Enabled(false) => {
                let target = pending.output.clone();
                self.park_output_record(&target);
                None
            }
            OutputHardwareChange::Mode(_) => None,
        };
        self.state.stage_runtime_output_geometry(&pending.geometry);
        let management = self.state.output_management.as_mut().unwrap();
        if pending.manual {
            management.positioning = Positioning::Manual;
        }
        self.state.refresh_output_configuration();
        new_identity
    }

    /// Publish the complete transaction after the output owner has reflowed the desktop.
    pub fn publish_output_change(&mut self) {
        let Some(resource) = self
            .state
            .output_management
            .as_mut()
            .and_then(|management| management.applying.take())
        else {
            return;
        };
        self.state.refresh_output_management();
        resource.succeeded();
    }

    /// The physical connector disappeared, including when its desktop output was disabled.
    pub fn retire_disabled_output(&mut self, identity: &WeakOutput) {
        let management = self.state.output_management.as_mut().unwrap();
        management
            .parked
            .retain(|parked| &parked.head.backend != identity);
        self.state.refresh_output_management();
    }
}

fn position_fits(configuration: OutputConfiguration, position: Point<i32, Logical>) -> bool {
    // Keep client-selected geometry in the signed Wayland fixed-point range.
    const LIMIT: f64 = (1 << 23) as f64;
    let size = configuration.bounds().size;
    f64::from(position.x) >= -LIMIT
        && f64::from(position.x) + size.w <= LIMIT
        && f64::from(position.y) >= -LIMIT
        && f64::from(position.y) + size.h <= LIMIT
}
impl State {
    pub(super) fn refresh_output_management(&mut self) {
        let Some(management) = self.output_management.as_mut() else {
            return;
        };
        if management.applying.is_some() {
            return;
        }
        let mut current: Vec<_> = self
            .outputs
            .iter()
            .map(Snapshot::read)
            .chain(management.parked.iter().map(|parked| parked.head.clone()))
            .collect();
        current.sort_by(|first, second| first.name.cmp(&second.name));
        if management.current == current {
            return;
        }
        management.serial = SERIAL_COUNTER.next_serial().into();
        if let Some(pending) = management.pending.take() {
            pending.resource.cancelled();
        }
        for peer in management.peers.values_mut() {
            peer.update(&current, &management.current, &management.display);
            peer.manager.done(management.serial);
        }
        management.current = current;
    }
}

impl GlobalDispatch2<manager::ZwlrOutputManagerV1, State> for Manager {
    fn can_view(&self, client: &Client) -> bool {
        ClientState::is_unrestricted(client)
    }
    fn bind(
        &self,
        state: &mut State,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::ZwlrOutputManagerV1>,
        data: &mut DataInit<'_, State>,
    ) {
        let resource = data.init(resource, Manager);
        let management = state.output_management.as_mut().unwrap();
        let mut peer = Peer {
            manager: resource.clone(),
            heads: Vec::new(),
        };
        peer.update(&management.current, &[], &management.display);
        resource.done(management.serial);
        management.peers.insert(resource.id(), peer);
    }
}
impl Dispatch2<manager::ZwlrOutputManagerV1, State> for Manager {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &manager::ZwlrOutputManagerV1,
        request: manager::Request,
        _: &DisplayHandle,
        data: &mut DataInit<'_, State>,
    ) {
        match request {
            manager::Request::CreateConfiguration { id, serial } => {
                let identities = state
                    .output_management
                    .as_ref()
                    .unwrap()
                    .current
                    .iter()
                    .map(|output| output.identity.clone())
                    .collect();
                data.init(
                    id,
                    Configuration {
                        transaction: Arc::new(Mutex::new(Transaction {
                            serial,
                            identities,
                            used: false,
                            selected: Vec::new(),
                            children: Vec::new(),
                        })),
                    },
                );
            }
            manager::Request::Stop => {
                if let Some(peer) = state
                    .output_management
                    .as_mut()
                    .unwrap()
                    .peers
                    .remove(&resource.id())
                {
                    peer.finish();
                }
                resource.finished();
            }
            _ => unreachable!(),
        }
    }
    fn destroyed(&self, state: &mut State, _: ClientId, resource: &manager::ZwlrOutputManagerV1) {
        if let Some(peer) = state
            .output_management
            .as_mut()
            .unwrap()
            .peers
            .remove(&resource.id())
        {
            peer.finish();
        }
    }
}
impl Dispatch2<head::ZwlrOutputHeadV1, State> for Head {
    fn request(
        &self,
        _: &mut State,
        _: &Client,
        _: &head::ZwlrOutputHeadV1,
        request: head::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            head::Request::Release => {}
            _ => unreachable!(),
        }
    }
}
impl Dispatch2<mode::ZwlrOutputModeV1, State> for OutputMode {
    fn request(
        &self,
        _: &mut State,
        _: &Client,
        _: &mode::ZwlrOutputModeV1,
        request: mode::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            mode::Request::Release => {}
            _ => unreachable!(),
        }
    }
}
impl Dispatch2<config::ZwlrOutputConfigurationV1, State> for Configuration {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &config::ZwlrOutputConfigurationV1,
        request: config::Request,
        _: &DisplayHandle,
        data: &mut DataInit<'_, State>,
    ) {
        if matches!(request, config::Request::Destroy) {
            return;
        }
        let mut transaction = self.transaction.lock().unwrap();
        if transaction.used && !matches!(request, config::Request::EnableHead { .. }) {
            resource.post_error(
                config::Error::AlreadyUsed,
                "configuration was already applied or tested",
            );
            return;
        }
        match request {
            config::Request::EnableHead { id, head } => {
                let properties = Arc::new(Mutex::new(Properties::default()));
                let identity = head
                    .data::<Head>()
                    .expect("head belongs to this protocol")
                    .identity
                    .clone();
                let child = data.init(
                    id,
                    ConfigurationHead {
                        transaction: Arc::downgrade(&self.transaction),
                        configuration: resource.clone(),
                        properties: properties.clone(),
                        identity: identity.clone(),
                    },
                );
                transaction.children.push(child);
                if transaction.used {
                    resource.post_error(
                        config::Error::AlreadyUsed,
                        "configuration was already applied or tested",
                    );
                    return;
                }

                if transaction
                    .selected
                    .iter()
                    .any(|head| head.identity == identity)
                {
                    resource.post_error(
                        config::Error::AlreadyConfiguredHead,
                        "head was already configured",
                    );
                    return;
                }
                transaction.selected.push(Selected {
                    identity,
                    enabled: true,
                    properties,
                });
            }
            config::Request::DisableHead { head } => {
                let identity = head.data::<Head>().unwrap().identity.clone();
                if transaction
                    .selected
                    .iter()
                    .any(|head| head.identity == identity)
                {
                    resource.post_error(
                        config::Error::AlreadyConfiguredHead,
                        "head was already configured",
                    );
                    return;
                }
                transaction.selected.push(Selected {
                    identity,
                    enabled: false,
                    properties: Arc::new(Mutex::new(Properties::default())),
                });
            }
            config::Request::Apply | config::Request::Test => {
                transaction.used = true;
                let current = state.output_management.as_ref().unwrap();
                if current.serial != transaction.serial {
                    resource.cancelled();
                    return;
                }
                if transaction.identities.iter().any(|identity| {
                    !transaction
                        .selected
                        .iter()
                        .any(|head| &head.identity == identity)
                }) {
                    resource.post_error(
                        config::Error::UnconfiguredHead,
                        "an output head was omitted",
                    );
                    return;
                }
                let mut changes = Vec::new();
                let mut manual = false;
                let mut hardware = None;
                let desktop_active = !state.session_lock.active()
                    && (state.input_activity == super::InputActivity::Enabled
                        || (current.allow_hardware_changes && state.outputs.is_empty()));
                for selected in &transaction.selected {
                    if !transaction.identities.contains(&selected.identity) {
                        resource.cancelled();
                        return;
                    }
                    let output = current
                        .current
                        .iter()
                        .find(|head| head.identity == selected.identity)
                        .expect("current serial identifies advertised heads");
                    if selected.enabled != output.enabled {
                        // One scanout transition can be committed without a partial
                        // hardware update on refusal. Keep a usable desktop output.
                        if !current.allow_hardware_changes
                            || !desktop_active
                            || hardware.is_some()
                            || current.pending.is_some()
                            || !transaction.selected.iter().any(|head| head.enabled)
                        {
                            resource.failed();
                            return;
                        }
                        hardware = Some((
                            output.backend.clone(),
                            OutputHardwareChange::Enabled(selected.enabled),
                        ));
                    }
                    if !selected.enabled {
                        continue;
                    }
                    let properties = selected.properties.lock().unwrap();
                    let mut configuration = output.configuration;
                    let current_mode = Mode {
                        size: configuration.size,
                        refresh: configuration.refresh_millihertz,
                    };
                    let mode = match properties.mode {
                        None => None,
                        Some(ModeRequest::Advertised(mode)) if mode == current_mode => None,
                        Some(ModeRequest::Advertised(mode))
                            if current.allow_hardware_changes
                                && desktop_active
                                && output.enabled
                                && hardware.is_none()
                                && current.pending.is_none()
                                && output.modes.contains(&mode) =>
                        {
                            Some(mode)
                        }
                        Some(ModeRequest::Custom(w, h, refresh))
                            if w == current_mode.size.w
                                && h == current_mode.size.h
                                && (refresh == 0 || refresh == current_mode.refresh) =>
                        {
                            None
                        }
                        _ => {
                            resource.failed();
                            return;
                        }
                    };
                    let transform = properties
                        .transform
                        .map(Transform::from)
                        .filter(|transform| *transform != configuration.transform);
                    if transform.is_some() && (!current.allow_hardware_changes || !desktop_active) {
                        resource.failed();
                        return;
                    }
                    if let Some(transform) = transform {
                        configuration.transform = transform;
                    }
                    if let Some(mode) = mode {
                        configuration.size = mode.size;
                        configuration.refresh_millihertz = mode.refresh;
                        hardware = Some((output.backend.clone(), OutputHardwareChange::Mode(mode)));
                    }
                    let scale = if let Some(value) = properties.scale {
                        let Ok(scale) = OutputScale::new(value) else {
                            resource.failed();
                            return;
                        };
                        if !desktop_active || scale.fits(configuration.size).is_err() {
                            resource.failed();
                            return;
                        }
                        Some(scale)
                    } else {
                        None
                    };
                    if let Some(scale) = scale {
                        configuration.scale = scale.value();
                    }
                    if mode.is_some()
                        && scale.is_none()
                        && configuration.scale
                            > f64::from(configuration.size.w.min(configuration.size.h))
                    {
                        resource.failed();
                        return;
                    }
                    let position = properties
                        .position
                        .map(Point::from)
                        .filter(|position| *position != configuration.location);
                    if let Some(position) = position {
                        if current.positioning == Positioning::Fixed || !desktop_active {
                            resource.failed();
                            return;
                        }
                        configuration.location = position;
                        manual = true;
                    }
                    if (position.is_some() || transform.is_some() || mode.is_some())
                        && !position_fits(configuration, configuration.location)
                    {
                        resource.failed();
                        return;
                    }
                    let vrr_override = match properties.adaptive_sync {
                        Some(head::AdaptiveSyncState::Enabled) => {
                            if !output.vrr_supported || !desktop_active {
                                resource.failed();
                                return;
                            }
                            Some(OutputVrr::On)
                        }
                        Some(head::AdaptiveSyncState::Disabled) => {
                            if output.adaptive_sync && !desktop_active {
                                resource.failed();
                                return;
                            }
                            Some(OutputVrr::Off)
                        }
                        Some(_) => {
                            resource.failed();
                            return;
                        }
                        None => None,
                    };
                    if scale.is_some()
                        || vrr_override.is_some()
                        || configuration != output.configuration
                    {
                        changes.push(RuntimeOutputGeometry {
                            output: output.backend.clone(),
                            configuration,
                            scale_override: scale,
                            vrr_override,
                        });
                    }
                }
                let test_only = matches!(request, config::Request::Test);
                if let Some((output, change)) = hardware
                    && (!test_only || matches!(change, OutputHardwareChange::Mode(_)))
                {
                    state.output_management.as_mut().unwrap().pending = Some(PendingChange {
                        resource: resource.clone(),
                        output,
                        change,
                        test_only,
                        geometry: changes,
                        manual,
                    });
                    return;
                }
                if !test_only {
                    if manual {
                        state.output_management.as_mut().unwrap().positioning = Positioning::Manual;
                    }
                    if state.stage_runtime_output_geometry(&changes) {
                        state.refresh_output_configuration();
                    }
                }
                resource.succeeded();
            }
            _ => unreachable!(),
        }
    }
    fn destroyed(&self, _: &mut State, _: ClientId, _: &config::ZwlrOutputConfigurationV1) {
        for child in self.transaction.lock().unwrap().children.drain(..) {
            destroy(&child);
        }
    }
}
impl Dispatch2<head_config::ZwlrOutputConfigurationHeadV1, State> for ConfigurationHead {
    fn request(
        &self,
        _: &mut State,
        _: &Client,
        resource: &head_config::ZwlrOutputConfigurationHeadV1,
        request: head_config::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        let Some(transaction) = self.transaction.upgrade() else {
            return;
        };
        let transaction = transaction.lock().unwrap();
        if transaction.used {
            self.configuration.post_error(
                config::Error::AlreadyUsed,
                "configuration was already applied or tested",
            );
            return;
        }
        let mut properties = self.properties.lock().unwrap();
        let already_set = match &request {
            head_config::Request::SetMode { .. } | head_config::Request::SetCustomMode { .. } => {
                properties.mode.is_some()
            }
            head_config::Request::SetPosition { .. } => properties.position.is_some(),
            head_config::Request::SetTransform { .. } => properties.transform.is_some(),
            head_config::Request::SetScale { .. } => properties.scale.is_some(),
            head_config::Request::SetAdaptiveSync { .. } => properties.adaptive_sync.is_some(),
            _ => unreachable!(),
        };
        if already_set {
            resource.post_error(
                head_config::Error::AlreadySet,
                "head property was already set",
            );
            return;
        }
        match request {
            head_config::Request::SetMode { mode } => {
                let mode = mode.data::<OutputMode>().unwrap();
                if mode.identity != self.identity || !mode.active.load(Ordering::Relaxed) {
                    resource.post_error(
                        head_config::Error::InvalidMode,
                        "mode does not belong to this head",
                    );
                    return;
                }
                properties.mode = Some(ModeRequest::Advertised(mode.value));
            }
            head_config::Request::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                if width <= 0 || height <= 0 || refresh < 0 {
                    resource
                        .post_error(head_config::Error::InvalidCustomMode, "invalid custom mode");
                    return;
                }
                properties.mode = Some(ModeRequest::Custom(width, height, refresh));
            }
            head_config::Request::SetPosition { x, y } => properties.position = Some((x, y)),
            head_config::Request::SetTransform { transform } => {
                let WEnum::Value(transform) = transform else {
                    resource.post_error(
                        head_config::Error::InvalidTransform,
                        "invalid output transform",
                    );
                    return;
                };
                properties.transform = Some(transform);
            }
            head_config::Request::SetScale { scale } => {
                if scale <= 0. {
                    resource.post_error(head_config::Error::InvalidScale, "scale must be positive");
                    return;
                }
                properties.scale = Some(scale);
            }
            head_config::Request::SetAdaptiveSync { state } => {
                let WEnum::Value(state) = state else {
                    resource.post_error(
                        head_config::Error::InvalidAdaptiveSyncState,
                        "invalid adaptive sync state",
                    );
                    return;
                };
                properties.adaptive_sync = Some(state);
            }
            _ => unreachable!(),
        }
    }
}
