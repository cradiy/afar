use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use afar_control::{Failure, Publisher, Reply, Request, Responder, json};
use afar_core::wayland::WaylandServer;
use smithay::input::keyboard::Keycode;

use crate::config::{Chord, EffectivePortalAppearance, Settings};

pub(crate) const BINDING_LIMIT: usize = 256;
const OWNER_LIMIT: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Owner {
    Ipc(u64),
    Portal(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BindingId(u64);

struct Binding {
    owner: Owner,
    name: Arc<str>,
    chord: Chord,
    active: Option<Keycode>,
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
        self.notices.push(Notice {
            owner: binding.owner,
            id: binding.name.clone(),
            kind,
            timestamp: self.epoch.elapsed().as_millis() as u64,
        });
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
        for notice in self.notices.drain(..) {
            match notice.owner {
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
