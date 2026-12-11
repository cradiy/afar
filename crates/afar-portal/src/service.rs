use crate::{Result, RunningStream, SourceTarget};
use async_lock::{Mutex, Semaphore, SemaphoreGuardArc};
use futures_lite::{StreamExt, future};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use zbus::{
    Connection, fdo,
    message::Header,
    object_server::{ObjectServer, SignalEmitter},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

pub const BUS: &str = "org.freedesktop.impl.portal.desktop.afar.screencast";
const ROOT: &str = "/org/freedesktop/portal/desktop";
type Dict = HashMap<String, OwnedValue>;
#[derive(Clone, Copy)]
struct Selection {
    types: u32,
    multiple: bool,
    cursor: bool,
}
enum Phase {
    Created,
    Selected(Selection),
    Starting,
    Streaming {
        _streams: Vec<RunningStream>,
        _permits: Vec<SemaphoreGuardArc>,
    },
    Closed,
}
struct Session {
    owner: String,
    app_id: String,
    phase: Mutex<Phase>,
    cancel: async_channel::Sender<()>,
    cancelled: async_channel::Receiver<()>,
}
type Sessions = Arc<Mutex<HashMap<OwnedObjectPath, Arc<Session>>>>;

struct Request {
    owner: String,
    cancel: async_channel::Sender<()>,
}
#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        if sender(&header)? != self.owner {
            return Err(fdo::Error::AccessDenied(
                "Request belongs to another caller".into(),
            ));
        }
        self.cancel.close();
        Ok(())
    }
}
struct SessionObject {
    session: Arc<Session>,
    path: OwnedObjectPath,
    sessions: Sessions,
}
#[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
impl SessionObject {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<()> {
        if sender(&header)? != self.session.owner {
            return Err(fdo::Error::AccessDenied(
                "Session belongs to another caller".into(),
            ));
        }
        self.session.cancel.close();
        *self.session.phase.lock().await = Phase::Closed;
        if self.sessions.lock().await.remove(&self.path).is_some() {
            connection
                .object_server()
                .remove::<SessionObject, _>(&self.path)
                .await?;
        }
        Ok(())
    }
}
struct Backend {
    path: PathBuf,
    access: Option<String>,
    sessions: Sessions,
    streams: Arc<Semaphore>,
}
fn sender(header: &Header<'_>) -> fdo::Result<String> {
    header
        .sender()
        .map(ToString::to_string)
        .ok_or_else(|| fdo::Error::AccessDenied("Missing D-Bus sender".into()))
}
async fn frontend(connection: &Connection, header: &Header<'_>) -> fdo::Result<String> {
    let sender = sender(header)?;
    let owner = zbus::fdo::DBusProxy::new(connection)
        .await?
        .get_name_owner("org.freedesktop.portal.Desktop".try_into().unwrap())
        .await?;
    if owner.as_str() != sender {
        return Err(fdo::Error::AccessDenied(
            "Only the desktop portal may call this backend".into(),
        ));
    }
    Ok(sender)
}
impl Backend {
    async fn session(
        &self,
        path: &OwnedObjectPath,
        owner: &str,
        app_id: &str,
    ) -> fdo::Result<Arc<Session>> {
        let sessions = self.sessions.lock().await;
        let session = sessions
            .get(path)
            .ok_or_else(|| fdo::Error::InvalidArgs("Unknown ScreenCast session".into()))?;
        if session.owner != owner || session.app_id != app_id {
            return Err(fdo::Error::AccessDenied(
                "ScreenCast session belongs to another caller".into(),
            ));
        }
        Ok(session.clone())
    }
    async fn request(
        &self,
        server: &ObjectServer,
        path: &OwnedObjectPath,
        owner: String,
    ) -> fdo::Result<async_channel::Receiver<()>> {
        let (cancel, cancelled) = async_channel::bounded(1);
        if !server.at(path, Request { owner, cancel }).await? {
            return Err(fdo::Error::InvalidArgs(
                "Request path is already in use".into(),
            ));
        }
        Ok(cancelled)
    }
}
#[zbus::interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl Backend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        3
    }
    // D-Bus arguments and injected dispatch context follow the standard interface.
    #[allow(clippy::too_many_arguments)]
    async fn create_session(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = frontend(connection, &header).await?;
        let _request = self
            .request(connection.object_server(), &handle, owner.clone())
            .await?;
        let result = async {
            let mut sessions = self.sessions.lock().await;
            if sessions.len() >= 32 {
                return Err(fdo::Error::LimitsExceeded(
                    "ScreenCast session limit reached".into(),
                ));
            }
            if sessions.contains_key(&session_handle) {
                return Err(fdo::Error::InvalidArgs(
                    "ScreenCast session already exists".into(),
                ));
            }
            let (cancel, cancelled) = async_channel::bounded(1);
            let session = Arc::new(Session {
                owner,
                app_id,
                phase: Mutex::new(Phase::Created),
                cancel,
                cancelled,
            });
            if !connection
                .object_server()
                .at(
                    &session_handle,
                    SessionObject {
                        session: session.clone(),
                        path: session_handle.clone(),
                        sessions: self.sessions.clone(),
                    },
                )
                .await?
            {
                return Err(fdo::Error::InvalidArgs(
                    "Session path is already in use".into(),
                ));
            }
            sessions.insert(session_handle, session);
            Ok((0, Dict::new()))
        }
        .await;
        connection
            .object_server()
            .remove::<Request, _>(&handle)
            .await?;
        result
    }
    #[allow(clippy::too_many_arguments)]
    async fn select_sources(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = frontend(connection, &header).await?;
        let session = self.session(&session_handle, &owner, &app_id).await?;
        let _request = self
            .request(connection.object_server(), &handle, owner)
            .await?;
        let result = async {
            let mut phase = session.phase.lock().await;
            if !matches!(*phase, Phase::Created) {
                return Err(fdo::Error::InvalidArgs(
                    "Sources have already been selected".into(),
                ));
            }
            let types = options
                .get("types")
                .map(u32::try_from)
                .transpose()
                .map_err(|_| fdo::Error::InvalidArgs("types must be a uint32".into()))?
                .unwrap_or(1);
            let cursor = options
                .get("cursor_mode")
                .map(u32::try_from)
                .transpose()
                .map_err(|_| fdo::Error::InvalidArgs("cursor_mode must be a uint32".into()))?
                .unwrap_or(1);
            let multiple = options
                .get("multiple")
                .map(bool::try_from)
                .transpose()
                .map_err(|_| fdo::Error::InvalidArgs("multiple must be a boolean".into()))?
                .unwrap_or(false);
            if types == 0 || types & !3 != 0 || !matches!(cursor, 1 | 2) {
                return Err(fdo::Error::InvalidArgs(
                    "Unsupported source type or cursor mode".into(),
                ));
            }
            *phase = Phase::Selected(Selection {
                types,
                multiple,
                cursor: cursor == 2,
            });
            Ok((0, Dict::new()))
        }
        .await;
        connection
            .object_server()
            .remove::<Request, _>(&handle)
            .await?;
        result
    }
    #[allow(clippy::too_many_arguments)]
    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        _options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = frontend(connection, &header).await?;
        let session = self.session(&session_handle, &owner, &app_id).await?;
        let cancelled = self
            .request(connection.object_server(), &handle, owner)
            .await?;
        let result = self
            .start_session(
                connection,
                &handle,
                &session_handle,
                &session,
                &parent_window,
                &cancelled,
            )
            .await;
        connection
            .object_server()
            .remove::<Request, _>(&handle)
            .await?;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                log::warn!("ScreenCast start: {error}");
                (2, Dict::new())
            }
        };
        if result.0 != 0 {
            session.cancel.close();
            *session.phase.lock().await = Phase::Closed;
            if self.sessions.lock().await.remove(&session_handle).is_some() {
                let emitter = SignalEmitter::new(connection, session_handle.as_str())?;
                SessionObject::closed(&emitter).await?;
                connection
                    .object_server()
                    .remove::<SessionObject, _>(&session_handle)
                    .await?;
            }
        }
        Ok(result)
    }
}
impl Backend {
    async fn start_session(
        &self,
        connection: &Connection,
        handle: &OwnedObjectPath,
        path: &OwnedObjectPath,
        session: &Arc<Session>,
        parent: &str,
        request_cancelled: &async_channel::Receiver<()>,
    ) -> Result<(u32, Dict)> {
        let mut phase = session.phase.lock().await;
        let Phase::Selected(selection) = *phase else {
            return Err("Sources must be selected before ScreenCast.Start".into());
        };
        *phase = Phase::Starting;
        let cancel = || {
            future::or(
                async {
                    let _ = request_cancelled.recv().await;
                },
                async {
                    let _ = session.cancelled.recv().await;
                },
            )
        };
        let discovery = future::or(
            async { Some(crate::discover(self.path.clone()).await) },
            async {
                cancel().await;
                None
            },
        )
        .await;
        let Some(sources) = discovery else {
            *phase = Phase::Closed;
            return Ok((1, Dict::new()));
        };
        let sources: Vec<_> = sources?
            .into_iter()
            .filter(|source| match &source.target {
                SourceTarget::Monitor(_) => selection.types & 1 != 0,
                SourceTarget::Window(_) => selection.types & 2 != 0,
            })
            .collect();
        if sources.is_empty() {
            return Err("No matching screen capture sources are available".into());
        }
        if request_cancelled.is_closed() || session.cancelled.is_closed() {
            *phase = Phase::Closed;
            return Ok((1, Dict::new()));
        }
        let selected = crate::selector::select(
            connection,
            self.access.as_deref(),
            handle,
            &session.app_id,
            parent,
            selection.multiple,
            &sources,
            cancel(),
        )
        .await?;
        let Some(selected) = selected else {
            *phase = Phase::Closed;
            return Ok((1, Dict::new()));
        };
        // Reserve the whole selection before any worker can publish a node.
        let mut permits = Vec::new();
        for _ in &selected {
            permits.push(
                self.streams
                    .try_acquire_arc()
                    .ok_or("The four-stream capture limit has been reached")?,
            );
        }
        let mut running = Vec::new();
        let mut streams = Vec::<(u32, Dict)>::new();
        let mut ends = Vec::new();
        for index in selected {
            let source = &sources[index];
            let pending =
                RunningStream::start(self.path.clone(), source.target.clone(), selection.cursor)?;
            let ready = future::or(async { pending.ready.recv().await.ok() }, async {
                cancel().await;
                None
            })
            .await;
            let Some(ready) = ready else {
                *phase = Phase::Closed;
                return Ok((1, Dict::new()));
            };
            let node = ready
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { error.into() })?;
            let source_type = match source.target {
                SourceTarget::Monitor(_) => 1_u32,
                SourceTarget::Window(_) => 2,
            };
            streams.push((
                node,
                HashMap::from([("source_type".into(), OwnedValue::from(source_type))]),
            ));
            ends.push(pending.running.ended.clone());
            running.push(pending.running);
        }
        *phase = Phase::Streaming {
            _streams: running,
            _permits: permits,
        };
        drop(phase);
        let session = session.clone();
        let path = path.clone();
        let sessions = self.sessions.clone();
        let watcher = connection.clone();
        connection
            .executor()
            .spawn(
                async move {
                    type Wait = std::pin::Pin<
                        Box<
                            dyn std::future::Future<
                                    Output = std::result::Result<
                                        std::result::Result<(), String>,
                                        async_channel::RecvError,
                                    >,
                                > + Send,
                        >,
                    >;
                    let mut wait: Wait = Box::pin(future::pending());
                    for end in ends {
                        wait = Box::pin(future::or(wait, async move { end.recv().await }));
                    }
                    if let Ok(Err(error)) = wait.await {
                        log::info!("ScreenCast session ended: {error}");
                    }
                    session.cancel.close();
                    let mut phase = session.phase.lock().await;
                    if matches!(*phase, Phase::Closed) {
                        return;
                    }
                    *phase = Phase::Closed;
                    drop(phase);
                    if sessions.lock().await.remove(&path).is_none() {
                        return;
                    }
                    if let Ok(emitter) = SignalEmitter::new(&watcher, path.as_str()) {
                        let _ = SessionObject::closed(&emitter).await;
                    }
                    let _ = watcher
                        .object_server()
                        .remove::<SessionObject, _>(&path)
                        .await;
                },
                "afar-screencast-session",
            )
            .detach();
        Ok((
            0,
            HashMap::from([("streams".into(), Value::new(streams).try_to_owned()?)]),
        ))
    }
}

const SCREENSHOT_TARGET_SCREEN: u32 = 1;
const SCREENSHOT_TARGET_WINDOW: u32 = 2;
const SCREENSHOT_TARGET_AREA: u32 = 4;
const SCREENSHOT_AVAILABLE_TARGETS: u32 =
    SCREENSHOT_TARGET_SCREEN | SCREENSHOT_TARGET_WINDOW | SCREENSHOT_TARGET_AREA;

struct ScreenshotBackend {
    path: PathBuf,
    access: Option<String>,
}

impl ScreenshotBackend {
    async fn request(
        &self,
        server: &ObjectServer,
        path: &OwnedObjectPath,
        owner: String,
    ) -> fdo::Result<async_channel::Receiver<()>> {
        let (cancel, cancelled) = async_channel::bounded(1);
        if !server.at(path, Request { owner, cancel }).await? {
            return Err(fdo::Error::InvalidArgs(
                "Request path is already in use".into(),
            ));
        }
        Ok(cancelled)
    }

    async fn run_screenshot(
        &self,
        connection: &Connection,
        handle: &OwnedObjectPath,
        app_id: &str,
        parent_window: &str,
        interactive: bool,
        requested_target: Option<u32>,
        cancelled: async_channel::Receiver<()>,
    ) -> Result<(u32, Dict)> {
        if requested_target == Some(SCREENSHOT_TARGET_AREA) {
            let Some(frame) = crate::picker::select_area(self.path.clone(), cancelled).await?
            else {
                return Ok((1, Dict::new()));
            };
            let (_file_path, uri) =
                crate::screenshot::write_screenshot_png(frame.size, &frame.pixels)?;
            return Ok((
                0,
                HashMap::from([(
                    "uri".into(),
                    OwnedValue::from(zbus::zvariant::Str::from(uri)),
                )]),
            ));
        }

        let sources = future::or(
            async { Some(crate::discover(self.path.clone()).await) },
            async {
                let _ = cancelled.recv().await;
                None
            },
        )
        .await;
        let Some(sources) = sources else {
            return Ok((1, Dict::new()));
        };
        let mut sources = sources?;
        match requested_target {
            Some(SCREENSHOT_TARGET_SCREEN) => {
                sources.retain(|source| matches!(source.target, SourceTarget::Monitor(_)));
            }
            Some(SCREENSHOT_TARGET_WINDOW) => {
                sources.retain(|source| matches!(source.target, SourceTarget::Window(_)));
            }
            _ => {}
        }
        if sources.is_empty() {
            return Ok((2, Dict::new()));
        }
        let needs_selector = match requested_target {
            Some(SCREENSHOT_TARGET_WINDOW) => true,
            Some(SCREENSHOT_TARGET_SCREEN) => interactive,
            _ => interactive,
        };
        let target = if needs_selector {
            let application = if app_id.is_empty() {
                "An application"
            } else {
                app_id
            };
            let subtitle = format!("{application} wants to take a screenshot");
            let selected = crate::selector::select_with_prompt(
                connection,
                self.access.as_deref(),
                handle,
                app_id,
                parent_window,
                false,
                &sources,
                crate::selector::Prompt {
                    title: "Take a screenshot",
                    subtitle: &subtitle,
                    body: "Choose what this application may capture.",
                    choice_label: "Capture",
                    grant_label: "Capture",
                },
                async {
                    let _ = cancelled.recv().await;
                },
            )
            .await?;
            let Some(indices) = selected else {
                return Ok((1, Dict::new()));
            };
            sources[indices[0]].target.clone()
        } else {
            let Some(monitor) = sources
                .iter()
                .find(|source| matches!(source.target, SourceTarget::Monitor(_)))
            else {
                return Ok((2, Dict::new()));
            };
            monitor.target.clone()
        };
        let Some(frame) =
            crate::screenshot::capture_one_frame(self.path.clone(), target, false, cancelled)
                .await?
        else {
            return Ok((1, Dict::new()));
        };
        let (_file_path, uri) =
            crate::screenshot::write_screenshot_png(frame.size, &frame.pixels)?;
        Ok((
            0,
            HashMap::from([(
                "uri".into(),
                OwnedValue::from(zbus::zvariant::Str::from(uri)),
            )]),
        ))
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl ScreenshotBackend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property, name = "AvailableTargets")]
    fn available_targets(&self) -> u32 {
        SCREENSHOT_AVAILABLE_TARGETS
    }

    #[allow(clippy::too_many_arguments)]
    async fn screenshot(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = frontend(connection, &header).await?;
        let interactive = options
            .get("interactive")
            .map(bool::try_from)
            .transpose()
            .map_err(|_| fdo::Error::InvalidArgs("interactive must be a boolean".into()))?
            .unwrap_or(false);
        let requested_target = options
            .get("target")
            .map(u32::try_from)
            .transpose()
            .map_err(|_| fdo::Error::InvalidArgs("target must be a uint32".into()))?;
        if let Some(target) = requested_target
            && !matches!(
                target,
                SCREENSHOT_TARGET_SCREEN | SCREENSHOT_TARGET_WINDOW | SCREENSHOT_TARGET_AREA
            )
        {
            return Err(fdo::Error::InvalidArgs(format!(
                "Unsupported screenshot target {target}"
            )));
        }
        let cancelled = self
            .request(connection.object_server(), &handle, owner)
            .await?;
        let outcome = self
            .run_screenshot(
                connection,
                &handle,
                &app_id,
                &parent_window,
                interactive,
                requested_target,
                cancelled,
            )
            .await;
        connection
            .object_server()
            .remove::<Request, _>(&handle)
            .await?;
        match outcome {
            Ok(reply) => Ok(reply),
            Err(error) => {
                log::warn!("Screenshot failed: {error}");
                Ok((2, Dict::new()))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn pick_color(
        &self,
        handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        _options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = frontend(connection, &header).await?;
        let cancelled = self
            .request(connection.object_server(), &handle, owner)
            .await?;
        let outcome = crate::picker::pick_color(self.path.clone(), cancelled).await;
        connection
            .object_server()
            .remove::<Request, _>(&handle)
            .await?;
        match outcome {
            Ok(Some((r, g, b))) => Ok((
                0,
                HashMap::from([(
                    "color".into(),
                    Value::from((r, g, b))
                        .try_to_owned()
                        .map_err(|error| fdo::Error::Failed(error.to_string()))?,
                )]),
            )),
            Ok(None) => Ok((1, Dict::new())),
            Err(error) => {
                log::warn!("PickColor failed: {error}");
                Ok((2, Dict::new()))
            }
        }
    }
}

pub async fn serve(path: PathBuf, access: Option<String>) -> Result<()> {
    if let Some(name) = &access {
        let _: zbus::names::WellKnownName<'_> = name.as_str().try_into()?;
    }
    let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
    let connection = zbus::connection::Builder::session()?
        .name(BUS)?
        .serve_at(
            ROOT,
            Backend {
                path: path.clone(),
                access: access.clone(),
                sessions: sessions.clone(),
                streams: Arc::new(Semaphore::new(4)),
            },
        )?
        .serve_at(ROOT, ScreenshotBackend { path, access })?
        .build()
        .await?;
    let dbus = zbus::fdo::DBusProxy::new(&connection).await?;
    let mut owners = dbus.receive_name_owner_changed().await?;
    while let Some(event) = owners.next().await {
        let args = event.args()?;
        if args.name().as_str() == "org.freedesktop.portal.Desktop" && args.old_owner().is_some() {
            let retired = std::mem::take(&mut *sessions.lock().await);
            for (path, session) in retired {
                session.cancel.close();
                *session.phase.lock().await = Phase::Closed;
                connection
                    .object_server()
                    .remove::<SessionObject, _>(&path)
                    .await?;
            }
        }
    }
    Ok(())
}
