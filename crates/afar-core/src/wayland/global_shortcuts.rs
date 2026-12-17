use std::{collections::HashMap, sync::Arc};

use afar_protocols::hyprland_global_shortcuts::server::{
    hyprland_global_shortcut_v1::{self as shortcut, HyprlandGlobalShortcutV1},
    hyprland_global_shortcuts_manager_v1::{self as manager, HyprlandGlobalShortcutsManagerV1},
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
};

use super::{ClientState, State, WaylandServer};

const MAX_WAYLAND_SHORTCUTS: usize = 256;

/// Opaque identity of a registered `hyprland_global_shortcut_v1` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WaylandShortcutId(pub u64);

/// Metadata registered by a `hyprland_global_shortcuts_v1` client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandGlobalShortcut {
    pub handle: WaylandShortcutId,
    pub app_id: Arc<str>,
    pub id: Arc<str>,
    pub description: Arc<str>,
    pub trigger_description: Arc<str>,
}

/// Lifecycle updates emitted by `hyprland_global_shortcuts_v1` clients for the
/// desktop shortcut policy to reconcile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaylandGlobalShortcutEvent {
    Registered(WaylandGlobalShortcut),
    Unregistered(WaylandShortcutId),
}

struct RegisteredShortcut {
    resource: HyprlandGlobalShortcutV1,
    app_id: Arc<str>,
    id: Arc<str>,
}

pub(super) struct GlobalShortcuts {
    _global: GlobalId,
    next_id: u64,
    by_id: HashMap<WaylandShortcutId, RegisteredShortcut>,
    by_key: HashMap<(Arc<str>, Arc<str>), WaylandShortcutId>,
    pending_events: Vec<WaylandGlobalShortcutEvent>,
}

impl GlobalShortcuts {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<State, HyprlandGlobalShortcutsManagerV1, _>(1, ()),
            next_id: 0,
            by_id: HashMap::new(),
            by_key: HashMap::new(),
            pending_events: Vec::new(),
        }
    }
}

fn split_timestamp(timestamp_nanos: u64) -> (u32, u32, u32) {
    let secs = timestamp_nanos / 1_000_000_000;
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = secs as u32;
    let tv_nsec = (timestamp_nanos % 1_000_000_000) as u32;
    (tv_sec_hi, tv_sec_lo, tv_nsec)
}

impl WaylandServer {
    /// Drains queued `hyprland_global_shortcuts_v1` registration and removal events.
    pub fn drain_global_shortcut_events(&mut self) -> Vec<WaylandGlobalShortcutEvent> {
        std::mem::take(&mut self.state.global_shortcuts.pending_events)
    }

    /// Sends `hyprland_global_shortcut_v1::pressed` for a live registered shortcut.
    pub fn send_global_shortcut_pressed(
        &self,
        handle: WaylandShortcutId,
        timestamp_nanos: u64,
    ) -> bool {
        let Some(entry) = self.state.global_shortcuts.by_id.get(&handle) else {
            return false;
        };
        if !entry.resource.is_alive() {
            return false;
        }
        let (hi, lo, nsec) = split_timestamp(timestamp_nanos);
        entry.resource.pressed(hi, lo, nsec);
        true
    }

    /// Sends `hyprland_global_shortcut_v1::released` for a live registered shortcut.
    pub fn send_global_shortcut_released(
        &self,
        handle: WaylandShortcutId,
        timestamp_nanos: u64,
    ) -> bool {
        let Some(entry) = self.state.global_shortcuts.by_id.get(&handle) else {
            return false;
        };
        if !entry.resource.is_alive() {
            return false;
        }
        let (hi, lo, nsec) = split_timestamp(timestamp_nanos);
        entry.resource.released(hi, lo, nsec);
        true
    }
}

impl State {
    fn unregister_wayland_shortcut(&mut self, handle: WaylandShortcutId) {
        let Some(entry) = self.global_shortcuts.by_id.remove(&handle) else {
            return;
        };
        self.global_shortcuts
            .by_key
            .remove(&(entry.app_id, entry.id));
        self.global_shortcuts
            .pending_events
            .push(WaylandGlobalShortcutEvent::Unregistered(handle));
        self.placement_update = true;
    }
}

impl GlobalDispatch<HyprlandGlobalShortcutsManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<HyprlandGlobalShortcutsManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_unrestricted(&client)
    }
}

impl Dispatch<HyprlandGlobalShortcutsManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &HyprlandGlobalShortcutsManagerV1,
        request: manager::Request,
        _: &(),
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::RegisterShortcut {
                shortcut,
                id,
                app_id,
                description,
                trigger_description,
            } => {
                let app_id: Arc<str> = Arc::from(app_id);
                let id: Arc<str> = Arc::from(id);
                if state
                    .global_shortcuts
                    .by_key
                    .contains_key(&(app_id.clone(), id.clone()))
                {
                    manager.post_error(
                        manager::Error::AlreadyTaken,
                        "the app_id + id combination has already been registered",
                    );
                    return;
                }
                if state.global_shortcuts.by_id.len() >= MAX_WAYLAND_SHORTCUTS {
                    super::post_no_memory(
                        display,
                        client.id(),
                        "Global shortcut capacity exceeded".into(),
                    );
                    return;
                }
                state.global_shortcuts.next_id = state
                    .global_shortcuts
                    .next_id
                    .checked_add(1)
                    .expect("global shortcut identity exhausted");
                let handle = WaylandShortcutId(state.global_shortcuts.next_id);
                let resource = data_init.init(shortcut, handle);
                state
                    .global_shortcuts
                    .by_key
                    .insert((app_id.clone(), id.clone()), handle);
                state.global_shortcuts.by_id.insert(
                    handle,
                    RegisteredShortcut {
                        resource,
                        app_id: app_id.clone(),
                        id: id.clone(),
                    },
                );
                state
                    .global_shortcuts
                    .pending_events
                    .push(WaylandGlobalShortcutEvent::Registered(
                        WaylandGlobalShortcut {
                            handle,
                            app_id,
                            id,
                            description: Arc::from(description),
                            trigger_description: Arc::from(trigger_description),
                        },
                    ));
                state.placement_update = true;
            }
            manager::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<HyprlandGlobalShortcutV1, WaylandShortcutId> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &HyprlandGlobalShortcutV1,
        request: shortcut::Request,
        handle: &WaylandShortcutId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, shortcut::Request::Destroy) {
            state.unregister_wayland_shortcut(*handle);
        }
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        _: &HyprlandGlobalShortcutV1,
        handle: &WaylandShortcutId,
    ) {
        state.unregister_wayland_shortcut(*handle);
    }
}
