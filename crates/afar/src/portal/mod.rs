use async_channel::{Receiver, Sender};
use calloop::{
    LoopHandle, RegistrationToken,
    ping::{Ping, make_ping},
};
use futures_lite::{StreamExt, future};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    io,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use zbus::{
    Connection, fdo,
    message::Header,
    object_server::{ObjectServer, SignalEmitter},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use crate::{
    config::{Chord, EffectivePortalAppearance, Settings},
    global_shortcuts::{
        Kind, Notice, Owner, PortalAppearanceChannel, PortalSessionLockChannel, Registry,
    },
};

mod backend;
mod inhibit;
mod settings;
use backend::{Backend, BackendSignals, SessionObject};
use inhibit::{InhibitBackend, InhibitState};
use settings::SettingsBackend;

const BUS: &str = "org.freedesktop.impl.portal.desktop.afar";
const ROOT: &str = "/org/freedesktop/portal/desktop";
type Dict = HashMap<String, OwnedValue>;
type Shortcuts = Vec<(String, Dict)>;
type Metadata = Arc<Mutex<HashMap<u64, SessionInfo>>>;

struct Definition {
    id: String,
    description: String,
    trigger: Option<String>,
}
struct SessionInfo {
    path: OwnedObjectPath,
    owner: String,
    shortcuts: Shortcuts,
}
struct CoreSession {
    owner: String,
    bound: bool,
    shortcuts: Vec<(String, String, String)>,
}

enum Action {
    Create(String),
    Bind(u64, String, Vec<Definition>),
    List(u64, String),
    Close(u64, String),
    RemoveOwner(String),
    SetIdleInhibited(bool),
    Stop,
}
enum Answer {
    Created(u64),
    Shortcuts(Shortcuts),
    Done,
}
struct Message {
    action: Action,
    cancelled: Arc<AtomicBool>,
    reply: Sender<fdo::Result<Answer>>,
}

#[derive(Clone)]
struct Core {
    send: Sender<Message>,
    ping: Ping,
}
impl Core {
    async fn call(&self, action: Action, cancelled: Arc<AtomicBool>) -> fdo::Result<Answer> {
        let (send, recv) = async_channel::bounded(1);
        self.send
            .send(Message {
                action,
                cancelled,
                reply: send,
            })
            .await
            .map_err(|_| fdo::Error::Failed("Compositor shortcut service stopped".into()))?;
        self.ping.ping();
        recv.recv()
            .await
            .map_err(|_| fdo::Error::Failed("Compositor shortcut service stopped".into()))?
    }
    async fn action(&self, action: Action) -> fdo::Result<Answer> {
        self.call(action, Arc::new(AtomicBool::new(false))).await
    }
}

pub(crate) struct Service<S> {
    handle: LoopHandle<'static, S>,
    token: RegistrationToken,
    stop: Sender<()>,
    commands: Sender<Message>,
}
impl<S> Drop for Service<S> {
    fn drop(&mut self) {
        self.stop.close();
        self.commands.close();
        self.handle.remove(self.token);
    }
}

pub(crate) fn install<S: 'static>(
    handle: &LoopHandle<'static, S>,
    registry: Rc<RefCell<Registry>>,
    settings: Rc<RefCell<Settings>>,
    mut on_idle_inhibit: impl FnMut(&mut S, bool) + 'static,
) -> io::Result<Service<S>> {
    let (ping, source) = make_ping()?;
    let (send, commands) = async_channel::bounded::<Message>(64);
    let (events, notifications) = async_channel::bounded(256);
    let initial_appearance = settings.borrow().effective_portal_appearance();
    let appearance = Arc::new(Mutex::new(initial_appearance));
    let (appearance_wake, appearance_changed) = async_channel::bounded(1);
    let session_locked = Arc::new(AtomicBool::new(false));
    let (lock_wake, lock_changed) = async_channel::bounded(1);
    {
        let mut guard = registry.borrow_mut();
        guard.portal = Some(events);
        guard.portal_appearance = Some(PortalAppearanceChannel {
            current: appearance.clone(),
            wake: appearance_wake,
        });
        guard.portal_session_locked = Some(PortalSessionLockChannel {
            locked: session_locked.clone(),
            wake: lock_wake,
        });
    }
    let (stop, stopping) = async_channel::bounded(1);
    let mut sessions = BTreeMap::<u64, CoreSession>::new();
    let mut next = 0_u64;
    let wake = ping.clone();
    let token = handle
        .insert_source(source, move |_, _, state| {
            for _ in 0..64 {
                let Ok(message) = commands.try_recv() else {
                    break;
                };
                let result = if message.cancelled.load(Ordering::Acquire) {
                    Err(fdo::Error::Failed("Shortcut request cancelled".into()))
                } else {
                    process(
                        message.action,
                        &mut registry.borrow_mut(),
                        &settings.borrow(),
                        &mut sessions,
                        &mut next,
                        |inhibited| on_idle_inhibit(state, inhibited),
                    )
                };
                // The portal may cancel and drop its request while the core applies it.
                let _ = message.reply.try_send(result);
            }
            if !commands.is_empty() {
                wake.ping();
            }
        })
        .map_err(|error| error.error)?;
    let core = Core {
        send: send.clone(),
        ping,
    };
    thread::Builder::new()
        .name("afar-portal".into())
        .spawn(move || {
            let shutdown = stopping.clone();
            if let Err(error) = future::block_on(run(
                core.clone(),
                notifications,
                appearance,
                appearance_changed,
                session_locked,
                lock_changed,
                stopping,
            )) && !shutdown.is_closed()
            {
                log::warn!("Afar portal backend: {error}");
            }
            let _ = future::block_on(core.action(Action::Stop));
        })?;
    Ok(Service {
        handle: handle.clone(),
        token,
        stop,
        commands: send,
    })
}

fn process(
    action: Action,
    registry: &mut Registry,
    settings: &Settings,
    sessions: &mut BTreeMap<u64, CoreSession>,
    next: &mut u64,
    mut on_idle_inhibit: impl FnMut(bool),
) -> fdo::Result<Answer> {
    match action {
        Action::Create(owner) => {
            if sessions.len() >= 64 {
                return Err(fdo::Error::LimitsExceeded(
                    "Shortcut session limit reached".into(),
                ));
            }
            *next = next
                .checked_add(1)
                .expect("portal shortcut session identity exhausted");
            sessions.insert(
                *next,
                CoreSession {
                    owner,
                    bound: false,
                    shortcuts: Vec::new(),
                },
            );
            Ok(Answer::Created(*next))
        }
        Action::RemoveOwner(owner) => {
            let ids: Vec<_> = sessions
                .iter()
                .filter_map(|(&id, s)| (s.owner == owner).then_some(id))
                .collect();
            for id in ids {
                registry.remove_owner(Owner::Portal(id));
                sessions.remove(&id);
            }
            Ok(Answer::Done)
        }
        Action::SetIdleInhibited(inhibited) => {
            on_idle_inhibit(inhibited);
            Ok(Answer::Done)
        }
        Action::Stop => {
            for &id in sessions.keys() {
                registry.remove_owner(Owner::Portal(id));
            }
            sessions.clear();
            registry.portal = None;
            registry.portal_appearance = None;
            registry.portal_session_locked = None;
            on_idle_inhibit(false);
            Ok(Answer::Done)
        }
        Action::Bind(id, owner, definitions) => {
            let session = session(sessions, id, &owner)?;
            if session.bound {
                return Err(fdo::Error::InvalidArgs(
                    "Session shortcuts are already bound".into(),
                ));
            }
            session.bound = true;
            for definition in definitions {
                let Some(trigger) = definition.trigger else {
                    continue;
                };
                let Ok(chord) = portal_chord(&trigger) else {
                    continue;
                };
                match registry.register(Owner::Portal(id), &definition.id, chord, settings) {
                    Ok(_) => {
                        session
                            .shortcuts
                            .push((definition.id, definition.description, trigger))
                    }
                    Err(error) if error.code == "shortcut_conflict" => (),
                    Err(error) => {
                        registry.remove_owner(Owner::Portal(id));
                        session.shortcuts.clear();
                        return Err(fdo::Error::Failed(error.message));
                    }
                }
            }
            Ok(Answer::Shortcuts(list(session, registry, id)))
        }
        Action::List(id, owner) => {
            let session = session(sessions, id, &owner)?;
            Ok(Answer::Shortcuts(list(session, registry, id)))
        }
        Action::Close(id, owner) => {
            session(sessions, id, &owner)?;
            registry.remove_owner(Owner::Portal(id));
            sessions.remove(&id);
            Ok(Answer::Done)
        }
    }
}

fn session<'a>(
    sessions: &'a mut BTreeMap<u64, CoreSession>,
    id: u64,
    owner: &str,
) -> fdo::Result<&'a mut CoreSession> {
    sessions
        .get_mut(&id)
        .filter(|s| s.owner == owner)
        .ok_or_else(|| {
            fdo::Error::AccessDenied("Shortcut session does not belong to this caller".into())
        })
}
fn list(session: &CoreSession, registry: &Registry, id: u64) -> Shortcuts {
    session
        .shortcuts
        .iter()
        .filter(|(name, _, _)| registry.contains(Owner::Portal(id), name))
        .map(|(name, description, trigger)| {
            (
                name.clone(),
                HashMap::from([
                    (
                        "description".into(),
                        Value::from(description.as_str())
                            .try_to_owned()
                            .expect("string value owns no file descriptors"),
                    ),
                    (
                        "trigger_description".into(),
                        Value::from(trigger.as_str())
                            .try_to_owned()
                            .expect("string value owns no file descriptors"),
                    ),
                ]),
            )
        })
        .collect()
}
fn portal_chord(trigger: &str) -> Result<Chord, String> {
    let mut parts: Vec<_> = trigger.split('+').collect();
    let key = parts.pop().ok_or("Missing shortcut key")?;
    let mut names = Vec::new();
    for modifier in parts {
        names.push(match modifier {
            "CTRL" => "Ctrl",
            "ALT" => "Alt",
            "SHIFT" => "Shift",
            "LOGO" => "Super",
            _ => return Err("Unsupported shortcut modifier".into()),
        });
    }
    names.push(key);
    Chord::parse(&names.join("+"))
}
fn sender(header: &Header<'_>) -> fdo::Result<String> {
    header
        .sender()
        .map(|name| name.to_string())
        .ok_or_else(|| fdo::Error::AccessDenied("Missing D-Bus sender".into()))
}

async fn run(
    core: Core,
    events: Receiver<Notice>,
    appearance: Arc<Mutex<EffectivePortalAppearance>>,
    appearance_changed: Receiver<()>,
    session_locked: Arc<AtomicBool>,
    lock_changed: Receiver<()>,
    stop: Receiver<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    let metadata: Metadata = Arc::new(Mutex::new(HashMap::new()));
    let creation = Arc::new(async_lock::Mutex::new(()));
    let inhibit_state = Arc::new(Mutex::new(InhibitState::default()));
    let mut last_appearance = *appearance.lock().unwrap();
    let mut last_locked = session_locked.load(Ordering::Acquire);
    let connection = zbus::connection::Builder::session()?
        .name(BUS)?
        .max_queued(64)
        .serve_at(
            ROOT,
            Backend {
                core: core.clone(),
                creation: creation.clone(),
                metadata: metadata.clone(),
            },
        )?
        .serve_at(
            ROOT,
            SettingsBackend {
                appearance: appearance.clone(),
            },
        )?
        .serve_at(
            ROOT,
            InhibitBackend {
                core: core.clone(),
                creation: creation.clone(),
                state: inhibit_state.clone(),
                session_locked: session_locked.clone(),
            },
        )?
        .build()
        .await?;
    let dbus = zbus::fdo::DBusProxy::new(&connection).await?;
    let mut owners = dbus.receive_name_owner_changed().await?;
    enum Next {
        Notice(Result<Notice, async_channel::RecvError>),
        Appearance(Result<(), async_channel::RecvError>),
        SessionLock(Result<(), async_channel::RecvError>),
        Owner(Option<zbus::fdo::NameOwnerChanged>),
        Stop,
    }
    loop {
        let next = future::or(
            future::or(
                future::or(async { Next::Notice(events.recv().await) }, async {
                    Next::Appearance(appearance_changed.recv().await)
                }),
                future::or(
                    async { Next::SessionLock(lock_changed.recv().await) },
                    async { Next::Owner(owners.next().await) },
                ),
            ),
            async {
                let _ = stop.recv().await;
                Next::Stop
            },
        )
        .await;
        match next {
            Next::Stop
            | Next::Notice(Err(_))
            | Next::Appearance(Err(_))
            | Next::SessionLock(Err(_))
            | Next::Owner(None) => {
                break;
            }
            Next::Appearance(Ok(())) => {
                let current = *appearance.lock().unwrap();
                if current != last_appearance {
                    let emitter = SignalEmitter::new(&connection, ROOT)?;
                    settings::emit_changes(&emitter, last_appearance, current).await?;
                    last_appearance = current;
                }
            }
            Next::SessionLock(Ok(())) => {
                let current = session_locked.load(Ordering::Acquire);
                if current != last_locked {
                    inhibit::emit_state_changed(
                        &connection,
                        &inhibit_state,
                        current,
                        inhibit::SESSION_RUNNING,
                    )
                    .await?;
                    last_locked = current;
                }
            }
            Next::Owner(Some(event)) => {
                let args = event.args()?;
                if args.name().starts_with(':') && args.new_owner().is_none() {
                    let _creation = creation.lock().await;
                    let owner = args.name().to_string();
                    core.action(Action::RemoveOwner(owner.clone())).await?;
                    inhibit::remove_owner(&connection, &core, &inhibit_state, &owner).await?;
                    let paths: Vec<_> = {
                        let mut metadata = metadata.lock().unwrap();
                        let paths = metadata
                            .values()
                            .filter(|info| info.owner == owner)
                            .map(|info| info.path.clone())
                            .collect();
                        metadata.retain(|_, info| info.owner != owner);
                        paths
                    };
                    for path in paths {
                        connection
                            .object_server()
                            .remove::<SessionObject, _>(&path)
                            .await?;
                    }
                }
            }
            Next::Notice(Ok(notice)) => {
                let Owner::Portal(id) = notice.owner else {
                    unreachable!()
                };
                let target = {
                    let mut sessions = metadata.lock().unwrap();
                    sessions.get_mut(&id).map(|session| {
                        if notice.kind == Kind::Revoked {
                            session.shortcuts.retain(|(name, _)| name != &*notice.id);
                        }
                        (
                            session.owner.clone(),
                            session.path.clone(),
                            if notice.kind == Kind::Revoked {
                                session
                                    .shortcuts
                                    .iter()
                                    .map(|(id, v)| {
                                        (
                                            id.clone(),
                                            v.iter()
                                                .map(|(k, v)| (k.clone(), v.try_clone().unwrap()))
                                                .collect(),
                                        )
                                    })
                                    .collect::<Shortcuts>()
                            } else {
                                Vec::new()
                            },
                        )
                    })
                };
                if let Some((owner, path, shortcuts)) = target {
                    let emitter = SignalEmitter::new(&connection, ROOT)?
                        .set_destination(owner.as_str().try_into()?);
                    match notice.kind {
                        Kind::Activated => {
                            emitter
                                .activated(&path, &notice.id, notice.timestamp, Dict::new())
                                .await?
                        }
                        Kind::Deactivated => {
                            emitter
                                .deactivated(&path, &notice.id, notice.timestamp, Dict::new())
                                .await?
                        }
                        Kind::Revoked => emitter.shortcuts_changed(&path, shortcuts).await?,
                    }
                }
            }
        }
    }
    Ok(())
}
