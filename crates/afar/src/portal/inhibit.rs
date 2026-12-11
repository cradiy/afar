use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use zbus::{
    Connection, fdo,
    message::Header,
    object_server::{ObjectServer, SignalEmitter},
    zvariant::{OwnedObjectPath, OwnedValue},
};

use super::{Action, Core, Dict, ROOT, sender};

pub(super) const FLAG_LOGOUT: u32 = 1;
pub(super) const FLAG_USER_SWITCH: u32 = 2;
pub(super) const FLAG_SUSPEND: u32 = 4;
pub(super) const FLAG_IDLE: u32 = 8;
pub(super) const KNOWN_FLAGS: u32 = FLAG_LOGOUT | FLAG_USER_SWITCH | FLAG_SUSPEND | FLAG_IDLE;

pub(super) const SESSION_RUNNING: u32 = 1;

const MAX_INHIBITORS: usize = 128;
const MAX_MONITORS: usize = 64;

struct InhibitorEntry {
    owner: String,
    flags: u32,
}

#[derive(Default)]
pub(super) struct InhibitState {
    inhibitors: HashMap<OwnedObjectPath, InhibitorEntry>,
    monitors: HashMap<OwnedObjectPath, String>,
    idle_inhibited: bool,
}

impl InhibitState {
    fn compute_idle_inhibited(&self) -> bool {
        self.inhibitors
            .values()
            .any(|entry| entry.flags & FLAG_IDLE != 0)
    }

    fn take_idle_transition(&mut self) -> Option<bool> {
        let next = self.compute_idle_inhibited();
        if next != self.idle_inhibited {
            self.idle_inhibited = next;
            Some(next)
        } else {
            None
        }
    }
}

pub(super) struct InhibitRequest {
    owner: String,
    path: OwnedObjectPath,
    core: Core,
    creation: Arc<async_lock::Mutex<()>>,
    state: Arc<Mutex<InhibitState>>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl InhibitRequest {
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<()> {
        let caller = sender(&header)?;
        if caller != self.owner {
            return Err(fdo::Error::AccessDenied(
                "Inhibit request does not belong to this caller".into(),
            ));
        }
        let _guard = self.creation.lock().await;
        let transition = {
            let mut state = self.state.lock().unwrap();
            state.inhibitors.remove(&self.path);
            state.take_idle_transition()
        };
        if let Some(inhibited) = transition {
            self.core.action(Action::SetIdleInhibited(inhibited)).await?;
        }
        let _ = server.remove::<InhibitRequest, _>(&self.path).await;
        Ok(())
    }
}

pub(super) struct MonitorSession {
    owner: String,
    path: OwnedObjectPath,
    creation: Arc<async_lock::Mutex<()>>,
    state: Arc<Mutex<InhibitState>>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
impl MonitorSession {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<()> {
        let caller = sender(&header)?;
        if caller != self.owner {
            return Err(fdo::Error::AccessDenied(
                "Monitor session does not belong to this caller".into(),
            ));
        }
        let _guard = self.creation.lock().await;
        self.state.lock().unwrap().monitors.remove(&self.path);
        let _ = server.remove::<MonitorSession, _>(&self.path).await;
        Ok(())
    }
}

pub(super) struct InhibitBackend {
    pub(super) core: Core,
    pub(super) creation: Arc<async_lock::Mutex<()>>,
    pub(super) state: Arc<Mutex<InhibitState>>,
    pub(super) session_locked: Arc<AtomicBool>,
}

fn validate_flags(flags: u32) -> fdo::Result<()> {
    if flags == 0 || (flags & !KNOWN_FLAGS) != 0 {
        return Err(fdo::Error::InvalidArgs(
            "Inhibit flags must be a non-empty subset of Logout|UserSwitch|Suspend|Idle".into(),
        ));
    }
    if flags & FLAG_IDLE == 0 {
        return Err(fdo::Error::NotSupported(
            "Afar currently implements idle inhibition only".into(),
        ));
    }
    Ok(())
}

fn validate_options(options: &Dict) -> fdo::Result<()> {
    if let Some(reason) = options.get("reason")
        && <&str>::try_from(reason).is_err()
    {
        return Err(fdo::Error::InvalidArgs(
            "Inhibit option 'reason' must be a string".into(),
        ));
    }
    Ok(())
}

fn state_dict(screensaver_active: bool, session_state: u32) -> Dict {
    HashMap::from([
        (
            "screensaver-active".into(),
            OwnedValue::from(screensaver_active),
        ),
        ("session-state".into(), OwnedValue::from(session_state)),
    ])
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Inhibit")]
impl InhibitBackend {
    #[zbus(signal)]
    pub(super) async fn state_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: &OwnedObjectPath,
        state: Dict,
    ) -> zbus::Result<()>;

    #[allow(clippy::too_many_arguments)]
    async fn inhibit(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        _window: String,
        flags: u32,
        options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<()> {
        validate_flags(flags)?;
        validate_options(&options)?;
        let owner = sender(&header)?;
        let _guard = self.creation.lock().await;
        zbus::fdo::DBusProxy::new(connection)
            .await?
            .get_name_owner(
                owner
                    .as_str()
                    .try_into()
                    .map_err(|_| fdo::Error::AccessDenied("Invalid caller name".into()))?,
            )
            .await?;
        {
            let state = self.state.lock().unwrap();
            if state.inhibitors.len() >= MAX_INHIBITORS {
                return Err(fdo::Error::LimitsExceeded(
                    "Inhibit request limit reached".into(),
                ));
            }
            if state.inhibitors.contains_key(&handle) {
                return Err(fdo::Error::InvalidArgs(
                    "Inhibit request path is already in use".into(),
                ));
            }
        }
        let installed = server
            .at(
                &handle,
                InhibitRequest {
                    owner: owner.clone(),
                    path: handle.clone(),
                    core: self.core.clone(),
                    creation: self.creation.clone(),
                    state: self.state.clone(),
                },
            )
            .await?;
        if !installed {
            return Err(fdo::Error::InvalidArgs(
                "Inhibit request path is already in use".into(),
            ));
        }
        let transition = {
            let mut state = self.state.lock().unwrap();
            state
                .inhibitors
                .insert(handle.clone(), InhibitorEntry { owner, flags });
            state.take_idle_transition()
        };
        if let Some(inhibited) = transition
            && let Err(error) = self.core.action(Action::SetIdleInhibited(inhibited)).await
        {
            {
                let mut state = self.state.lock().unwrap();
                state.inhibitors.remove(&handle);
                state.idle_inhibited = state.compute_idle_inhibited();
            }
            let _ = server.remove::<InhibitRequest, _>(&handle).await;
            return Err(error);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_monitor(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _window: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<u32> {
        let owner = sender(&header)?;
        let _guard = self.creation.lock().await;
        zbus::fdo::DBusProxy::new(connection)
            .await?
            .get_name_owner(
                owner
                    .as_str()
                    .try_into()
                    .map_err(|_| fdo::Error::AccessDenied("Invalid caller name".into()))?,
            )
            .await?;
        {
            let state = self.state.lock().unwrap();
            if state.monitors.len() >= MAX_MONITORS {
                return Err(fdo::Error::LimitsExceeded(
                    "Inhibit monitor session limit reached".into(),
                ));
            }
            if state.monitors.contains_key(&session_handle) {
                return Err(fdo::Error::InvalidArgs(
                    "Monitor session path is already in use".into(),
                ));
            }
        }
        let installed = server
            .at(
                &session_handle,
                MonitorSession {
                    owner: owner.clone(),
                    path: session_handle.clone(),
                    creation: self.creation.clone(),
                    state: self.state.clone(),
                },
            )
            .await?;
        if !installed {
            return Err(fdo::Error::InvalidArgs(
                "Monitor session path is already in use".into(),
            ));
        }
        self.state
            .lock()
            .unwrap()
            .monitors
            .insert(session_handle.clone(), owner.clone());
        let locked = self.session_locked.load(Ordering::Acquire);
        if let Ok(emitter) = SignalEmitter::new(connection, ROOT)
            && let Ok(dest) = owner.as_str().try_into()
        {
            let emitter = emitter.set_destination(dest);
            let _ = InhibitBackend::state_changed(
                &emitter,
                &session_handle,
                state_dict(locked, SESSION_RUNNING),
            )
            .await;
        }
        Ok(0)
    }

    async fn query_end_response(
        &self,
        session_handle: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        let owner = sender(&header)?;
        let state = self.state.lock().unwrap();
        match state.monitors.get(&session_handle) {
            Some(session_owner) if session_owner == &owner => Ok(()),
            Some(_) => Err(fdo::Error::AccessDenied(
                "Monitor session does not belong to this caller".into(),
            )),
            None => Err(fdo::Error::InvalidArgs("Unknown monitor session".into())),
        }
    }
}

pub(super) async fn remove_owner(
    connection: &Connection,
    core: &Core,
    state: &Arc<Mutex<InhibitState>>,
    owner: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let (inhibit_paths, monitor_paths, transition) = {
        let mut guard = state.lock().unwrap();
        let inhibit_paths: Vec<_> = guard
            .inhibitors
            .iter()
            .filter_map(|(path, entry)| (entry.owner == owner).then_some(path.clone()))
            .collect();
        guard.inhibitors.retain(|_, entry| entry.owner != owner);
        let monitor_paths: Vec<_> = guard
            .monitors
            .iter()
            .filter_map(|(path, session_owner)| (session_owner == owner).then_some(path.clone()))
            .collect();
        guard
            .monitors
            .retain(|_, session_owner| session_owner != owner);
        (inhibit_paths, monitor_paths, guard.take_idle_transition())
    };
    if let Some(inhibited) = transition {
        core.action(Action::SetIdleInhibited(inhibited)).await?;
    }
    let server = connection.object_server();
    for path in inhibit_paths {
        let _ = server.remove::<InhibitRequest, _>(&path).await;
    }
    for path in monitor_paths {
        let _ = server.remove::<MonitorSession, _>(&path).await;
    }
    Ok(())
}

pub(super) async fn emit_state_changed(
    connection: &Connection,
    state: &Arc<Mutex<InhibitState>>,
    screensaver_active: bool,
    session_state: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let targets: Vec<(OwnedObjectPath, String)> = {
        let guard = state.lock().unwrap();
        guard
            .monitors
            .iter()
            .map(|(path, owner)| (path.clone(), owner.clone()))
            .collect()
    };
    for (path, owner) in targets {
        let emitter =
            SignalEmitter::new(connection, ROOT)?.set_destination(owner.as_str().try_into()?);
        let _ = InhibitBackend::state_changed(
            &emitter,
            &path,
            state_dict(screensaver_active, session_state),
        )
        .await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibit_flags_and_options_validation_enforces_idle_requirement() {
        assert!(validate_flags(FLAG_IDLE).is_ok());
        assert!(validate_flags(FLAG_SUSPEND | FLAG_IDLE).is_ok());
        assert!(matches!(validate_flags(0), Err(fdo::Error::InvalidArgs(_))));
        assert!(matches!(
            validate_flags(16),
            Err(fdo::Error::InvalidArgs(_))
        ));
        assert!(matches!(
            validate_flags(FLAG_LOGOUT),
            Err(fdo::Error::NotSupported(_))
        ));
        assert!(matches!(
            validate_flags(FLAG_SUSPEND),
            Err(fdo::Error::NotSupported(_))
        ));

        let mut ok_opts = Dict::new();
        ok_opts.insert(
            "reason".into(),
            OwnedValue::from(zbus::zvariant::Str::from("Playing video")),
        );
        assert!(validate_options(&ok_opts).is_ok());
        let mut bad_opts = Dict::new();
        bad_opts.insert("reason".into(), OwnedValue::from(42_u32));
        assert!(matches!(
            validate_options(&bad_opts),
            Err(fdo::Error::InvalidArgs(_))
        ));
    }

    #[test]
    fn inhibit_state_refcounts_overlapping_idle_inhibitors() {
        let mut state = InhibitState::default();
        let a = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/a").unwrap();
        let b = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/b").unwrap();

        state.inhibitors.insert(
            a.clone(),
            InhibitorEntry {
                owner: ":1.1".into(),
                flags: FLAG_IDLE,
            },
        );
        assert_eq!(state.take_idle_transition(), Some(true));

        state.inhibitors.insert(
            b.clone(),
            InhibitorEntry {
                owner: ":1.2".into(),
                flags: FLAG_SUSPEND | FLAG_IDLE,
            },
        );
        assert_eq!(state.take_idle_transition(), None);

        state.inhibitors.remove(&a);
        assert_eq!(state.take_idle_transition(), None);

        state.inhibitors.remove(&b);
        assert_eq!(state.take_idle_transition(), Some(false));
    }
}
