use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use afar_control::{Failure, Publisher, Reply, Request, Responder, json};
use afar_core::wayland::{
    WaylandGlobalShortcut, WaylandGlobalShortcutEvent, WaylandServer, WaylandShortcutId,
};
use smithay::input::keyboard::Keycode;

use crate::config::{Action, Chord, EffectivePortalAppearance, Modifiers, Settings};

pub(crate) const BINDING_LIMIT: usize = 256;
const OWNER_LIMIT: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Owner {
    Ipc(u64),
    Portal(u64),
    Wayland(WaylandShortcutId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BindingId(u64);

struct Binding {
    owner: Owner,
    name: Arc<str>,
    chord: Chord,
    active: Option<Keycode>,
}

struct ActiveConfiguredTrigger {
    key: Keycode,
    modifiers: Modifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Activated,
    Deactivated,
    Revoked,
}

pub(crate) struct Notice {
    pub owner: Owner,
    pub id: Arc<str>,
    pub kind: Kind,
    pub timestamp: u64,
    pub timestamp_nanos: u64,
}

pub(crate) struct PortalAppearanceChannel {
    pub current: Arc<Mutex<EffectivePortalAppearance>>,
    pub wake: async_channel::Sender<()>,
}

pub(crate) struct PortalSessionLockChannel {
    pub locked: Arc<AtomicBool>,
    pub wake: async_channel::Sender<()>,
}

impl PortalSessionLockChannel {
    pub fn set_locked(&self, locked: bool) {
        if self.locked.swap(locked, Ordering::AcqRel) != locked {
            let _ = self.wake.try_send(());
        }
    }
}

pub(crate) struct Registry {
    entries: BTreeMap<BindingId, Binding>,
    chords: BTreeMap<Chord, BindingId>,
    wayland_shortcuts: BTreeMap<WaylandShortcutId, WaylandGlobalShortcut>,
    wayland_configured_active: BTreeMap<WaylandShortcutId, ActiveConfiguredTrigger>,
    next_id: u64,
    epoch: Instant,
    notices: Vec<Notice>,
    pub portal: Option<async_channel::Sender<Notice>>,
    pub portal_appearance: Option<PortalAppearanceChannel>,
    pub portal_session_locked: Option<PortalSessionLockChannel>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            chords: BTreeMap::new(),
            wayland_shortcuts: BTreeMap::new(),
            wayland_configured_active: BTreeMap::new(),
            next_id: 0,
            epoch: Instant::now(),
            notices: Vec::new(),
            portal: None,
            portal_appearance: None,
            portal_session_locked: None,
        }
    }
}

impl Registry {
    pub fn register(
        &mut self,
        owner: Owner,
        name: &str,
        chord: Chord,
        settings: &Settings,
    ) -> Result<BindingId, Failure> {
        let failure = |code, message| Failure::new(code, message);
        if name.is_empty() || name.len() > 128 || name.contains('\0') {
            return Err(failure(
                "invalid_params",
                "Shortcut id must contain 1 to 128 bytes without NUL",
            ));
        }
        if self
            .entries
            .values()
            .any(|binding| binding.owner == owner && &*binding.name == name)
        {
            return Err(failure(
                "duplicate_shortcut",
                "Shortcut id is already registered on this connection",
            ));
        }
        if settings.bindings.contains_key(&chord) || self.chords.contains_key(&chord) {
            return Err(failure(
                "shortcut_conflict",
                "Shortcut trigger is already bound",
            ));
        }
        if self.entries.len() >= BINDING_LIMIT
            || self
                .entries
                .values()
                .filter(|binding| binding.owner == owner)
                .count()
                >= OWNER_LIMIT
        {
            return Err(failure("resource_limit", "Runtime shortcut limit reached"));
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("shortcut identity exhausted");
        let id = BindingId(self.next_id);
        self.chords.insert(chord, id);
        self.entries.insert(
            id,
            Binding {
                owner,
                name: name.into(),
                chord,
                active: None,
            },
        );
        Ok(id)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, owner: Owner, name: &str) -> bool {
        self.entries
            .values()
            .any(|binding| binding.owner == owner && &*binding.name == name)
    }

    pub fn occupied(&self, chord: &Chord, settings: &Settings) -> bool {
        settings.bindings.contains_key(chord) || self.chords.contains_key(chord)
    }

    pub fn find(&self, chord: &Chord) -> Option<BindingId> {
        self.chords.get(chord).copied()
    }

    fn notify(&mut self, id: BindingId, kind: Kind) {
        let binding = &self.entries[&id];
        let elapsed = self.epoch.elapsed();
        self.notices.push(Notice {
            owner: binding.owner,
            id: binding.name.clone(),
            kind,
            timestamp: elapsed.as_millis() as u64,
            timestamp_nanos: elapsed.as_nanos() as u64,
        });
    }

    pub fn activate_wayland_trigger(
        &mut self,
        app_id: &str,
        id: &str,
        modifiers: Modifiers,
        key: Keycode,
        server: &WaylandServer,
    ) {
        if !server.input_active()
            || server.session_locked()
            || server.keyboard_shortcuts_inhibited()
        {
            return;
        }
        let Some((&handle, shortcut)) = self
            .wayland_shortcuts
            .iter()
            .find(|(_, item)| &*item.app_id == app_id && &*item.id == id)
        else {
            return;
        };
        if self
            .wayland_configured_active
            .insert(handle, ActiveConfiguredTrigger { key, modifiers })
            .is_none()
        {
            let elapsed = self.epoch.elapsed();
            self.notices.push(Notice {
                owner: Owner::Wayland(handle),
                id: shortcut.id.clone(),
                kind: Kind::Activated,
                timestamp: elapsed.as_millis() as u64,
                timestamp_nanos: elapsed.as_nanos() as u64,
            });
        }
    }

    pub fn sync_wayland(&mut self, server: &mut WaylandServer, settings: &Settings) {
        for event in server.drain_global_shortcut_events() {
            match event {
                WaylandGlobalShortcutEvent::Registered(shortcut) => {
                    let handle = shortcut.handle;
                    let explicit = settings.bindings.values().any(|binding| {
                        matches!(
                            &binding.action,
                            Action::TriggerGlobalShortcut { app_id, id }
                                if **app_id == *shortcut.app_id && **id == *shortcut.id
                        )
                    });
                    if !explicit
                        && let Ok(chord) = parse_wayland_trigger(&shortcut.trigger_description)
                    {
                        let _ = self.register(
                            Owner::Wayland(handle),
                            &shortcut.id,
                            chord,
                            settings,
                        );
                    }
                    self.wayland_shortcuts.insert(handle, shortcut);
                }
                WaylandGlobalShortcutEvent::Unregistered(handle) => {
                    self.wayland_shortcuts.remove(&handle);
                    self.wayland_configured_active.remove(&handle);
                    self.remove_owner(Owner::Wayland(handle));
                }
            }
        }
        self.refresh(server, settings);
        self.dispatch_wayland_notices(server);
    }

    pub fn dispatch_wayland_notices(&mut self, server: &WaylandServer) {
        if self.notices.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        for notice in self.notices.drain(..) {
            match notice.owner {
                Owner::Wayland(handle) => match notice.kind {
                    Kind::Activated => {
                        server.send_global_shortcut_pressed(handle, notice.timestamp_nanos);
                    }
                    Kind::Deactivated => {
                        server.send_global_shortcut_released(handle, notice.timestamp_nanos);
                    }
                    Kind::Revoked => {}
                },
                _ => remaining.push(notice),
            }
        }
        self.notices = remaining;
    }

    pub fn activate(&mut self, id: BindingId, key: Keycode, server: &WaylandServer) {
        if !server.input_active()
            || server.session_locked()
            || server.keyboard_shortcuts_inhibited()
        {
            return;
        }
        let Some(binding) = self.entries.get_mut(&id) else {
            return;
        };
        if binding.active.replace(key).is_none() {
            self.notify(id, Kind::Activated);
        }
    }

    pub fn refresh(&mut self, server: &WaylandServer, settings: &Settings) {
        if self.entries.is_empty() && self.wayland_configured_active.is_empty() {
            return;
        }
        let modifiers = server.physical_keyboard_modifiers();
        let mut released = Vec::new();
        let mut revoked = Vec::new();
        for (&id, binding) in &mut self.entries {
            let conflict = settings.bindings.contains_key(&binding.chord);
            if binding.active.is_some_and(|key| {
                !server.keyboard_shortcut_key_held(key)
                    || !binding.chord.modifiers.matches(&modifiers)
                    || server.keyboard_shortcuts_inhibited()
                    || conflict
            }) {
                binding.active = None;
                released.push(id);
            }
            if conflict {
                revoked.push(id);
            }
        }
        for id in released {
            self.notify(id, Kind::Deactivated);
        }
        for id in revoked {
            self.notify(id, Kind::Revoked);
            self.remove(id);
        }
        let mut released_configured = Vec::new();
        for (&handle, active) in &self.wayland_configured_active {
            if !server.keyboard_shortcut_key_held(active.key)
                || !active.modifiers.matches(&modifiers)
                || server.keyboard_shortcuts_inhibited()
                || server.session_locked()
                || !self.wayland_shortcuts.contains_key(&handle)
            {
                released_configured.push(handle);
            }
        }
        for handle in released_configured {
            self.wayland_configured_active.remove(&handle);
            let elapsed = self.epoch.elapsed();
            self.notices.push(Notice {
                owner: Owner::Wayland(handle),
                id: self
                    .wayland_shortcuts
                    .get(&handle)
                    .map_or_else(|| Arc::from(""), |shortcut| shortcut.id.clone()),
                kind: Kind::Deactivated,
                timestamp: elapsed.as_millis() as u64,
                timestamp_nanos: elapsed.as_nanos() as u64,
            });
        }
    }

    fn remove(&mut self, id: BindingId) {
        if self.entries[&id].active.is_some() {
            self.notify(id, Kind::Deactivated);
        }
        let binding = self.entries.remove(&id).unwrap();
        self.chords.remove(&binding.chord);
    }

    pub fn remove_owner(&mut self, owner: Owner) {
        let ids: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(id, b)| (b.owner == owner).then_some(*id))
            .collect();
        for id in ids {
            self.remove(id);
        }
    }

    pub fn unregister(&mut self, owner: Owner, name: &str) -> Result<(), Failure> {
        let id = self
            .entries
            .iter()
            .find_map(|(&id, b)| (b.owner == owner && &*b.name == name).then_some(id))
            .ok_or_else(|| {
                Failure::new(
                    "not_found",
                    "Shortcut id is not registered on this connection",
                )
            })?;
        self.remove(id);
        Ok(())
    }

    pub fn request(
        &mut self,
        request: Request,
        responder: Responder,
        settings: &Settings,
    ) -> std::io::Result<()> {
        let owner = Owner::Ipc(responder.connection());
        let reply: Reply = (|| {
            if request.method == "shortcuts.check" {
                let trigger = request
                    .params
                    .get("trigger")
                    .and_then(|value| value.as_str())
                    .filter(|_| request.params.len() == 1)
                    .ok_or_else(|| {
                        Failure::new("invalid_params", "Expected only a trigger string")
                    })?;
                let chord = Chord::parse(trigger)
                    .map_err(|message| Failure::new("invalid_params", message))?;
                return Ok(json!({"trigger":trigger,"occupied":self.occupied(&chord, settings)}));
            }
            let expected = if request.method == "shortcuts.register" {
                2
            } else {
                1
            };
            let name = request
                .params
                .get("id")
                .and_then(|value| value.as_str())
                .ok_or_else(|| Failure::new("invalid_params", "Shortcut id must be a string"))?;
            if request.params.len() != expected
                || name.is_empty()
                || name.len() > 128
                || name.contains('\0')
            {
                return Err(Failure::new(
                    "invalid_params",
                    "Invalid shortcut parameters",
                ));
            }
            if request.method == "shortcuts.register" {
                let trigger = request
                    .params
                    .get("trigger")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| {
                        Failure::new("invalid_params", "Shortcut trigger must be a string")
                    })?;
                let chord = Chord::parse(trigger)
                    .map_err(|message| Failure::new("invalid_params", message))?;
                self.register(owner, name, chord, settings)?;
                Ok(json!({"id": name,"trigger":trigger}))
            } else {
                self.unregister(owner, name)?;
                Ok(json!({"id": name}))
            }
        })();
        responder.respond(reply)
    }

    pub fn flush(
        &mut self,
        server: &WaylandServer,
        settings: &Settings,
        publisher: &Publisher,
    ) -> std::io::Result<()> {
        let disconnected: Vec<_> = self
            .entries
            .values()
            .filter_map(|binding| match binding.owner {
                Owner::Ipc(connection) if !publisher.connection_is_live(connection) => {
                    Some(binding.owner)
                }
                _ => None,
            })
            .collect();
        for owner in disconnected {
            self.remove_owner(owner);
        }
        self.refresh(server, settings);
        self.dispatch_wayland_notices(server);
        for notice in self.notices.drain(..) {
            match notice.owner {
                Owner::Wayland(_) => unreachable!("wayland notices already dispatched"),
                Owner::Ipc(connection) => {
                    let event = match notice.kind {
                        Kind::Activated => "shortcut.activated",
                        Kind::Deactivated => "shortcut.deactivated",
                        Kind::Revoked => "shortcut.revoked",
                    };
                    let data = if notice.kind == Kind::Revoked {
                        json!({"id":&*notice.id,"reason":"configuration_conflict"})
                    } else {
                        json!({"id":&*notice.id,"timestamp":notice.timestamp.to_string()})
                    };
                    publisher.send_to(connection, &json!({"v":1,"event":event,"data":data}))?;
                }
                Owner::Portal(_) => {
                    if let Some(sender) = &self.portal
                        && sender.try_send(notice).is_err()
                    {
                        log::error!(
                            "GlobalShortcuts portal notification queue closed or exceeded its limit; retiring portal bindings"
                        );
                        sender.close();
                    }
                }
            }
        }
        if self
            .portal
            .as_ref()
            .is_some_and(|sender| sender.is_closed())
        {
            self.portal = None;
            let owners: Vec<_> = self
                .entries
                .values()
                .filter_map(|binding| {
                    matches!(binding.owner, Owner::Portal(_)).then_some(binding.owner)
                })
                .collect();
            for owner in owners {
                self.remove_owner(owner);
            }
        }
        Ok(())
    }
}

fn parse_wayland_trigger(trigger: &str) -> Result<Chord, String> {
    let trimmed = trigger.trim();
    if trimmed.is_empty() {
        return Err("Empty shortcut trigger".into());
    }
    if let Ok(chord) = Chord::parse(trimmed) {
        return Ok(chord);
    }
    let mut parts: Vec<_> = trimmed.split('+').map(str::trim).collect();
    let key = parts.pop().filter(|part| !part.is_empty()).ok_or("Missing shortcut key")?;
    let mut names = Vec::with_capacity(parts.len() + 1);
    for modifier in parts {
        names.push(match modifier.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => "Ctrl",
            "ALT" => "Alt",
            "SHIFT" => "Shift",
            "LOGO" | "SUPER" | "META" => "Super",
            _ => return Err("Unsupported shortcut modifier".into()),
        });
    }
    names.push(key);
    Chord::parse(&names.join("+"))
}
