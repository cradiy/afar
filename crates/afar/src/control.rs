use std::{
    io::{self, Read as _},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use afar_control::{
    ACTIONS, Backend, Endpoint, Failure, Hello, Invocation, Publisher, Reply, Request, Responder,
    Source, Value, json,
};
use afar_core::wayland::{
    AgentClipboardRead, AgentScreenshot, AgentScreenshotClip, AgentWindowAction, OperationError,
    OperationOutcome, SpaceId, WaylandServer, Window, WindowId, WindowMode,
};
use calloop::{
    Interest, LoopHandle, Mode as PollMode, PostAction, RegistrationToken,
    generic::Generic,
    timer::{TimeoutAction, Timer},
};
use smithay::backend::input::InputTime;

use crate::{config::reload::ReloadSource, policy::DesktopPolicy};

pub(crate) struct Startup {
    source: Source,
    path: PathBuf,
    session: String,
}

impl Startup {
    pub fn bind(explicit: Option<PathBuf>) -> io::Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let endpoint = Endpoint::bind(runtime.as_deref(), explicit.as_deref())?;
        let path = endpoint.path().to_owned();
        let session = endpoint.session().to_owned();
        Ok(Self {
            source: Source::new(endpoint)?,
            path,
            session,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn publisher(&self) -> Publisher {
        self.source.publisher()
    }

    pub fn register<S: 'static>(
        self,
        handle: &LoopHandle<'static, S>,
        backend: Backend,
        mut request_handler: impl FnMut(Request, Responder, &mut S) -> io::Result<()> + 'static,
    ) -> io::Result<RegistrationToken> {
        let session = self.session;
        let source = self.source;
        handle
            .insert_source(source, move |incoming, _, state| {
                let afar_control::Incoming {
                    request,
                    mut responder,
                } = incoming;
                if request.method == "events.subscribe"
                    && let Err(error) = responder.subscribe()
                {
                    return responder.respond(Err(error));
                }
                if request.method != "hello" {
                    return request_handler(request, responder, state);
                }
                let reply = if !request.params.is_empty() {
                    Err(Failure::new("invalid_params", "Method takes empty params"))
                } else {
                    Ok(json!(Hello {
                        protocol: 1,
                        session: session.clone(),
                        backend,
                        actions: ACTIONS.iter().map(|action| (*action).into()).collect()
                    }))
                };
                responder.respond(reply)
            })
            .map_err(|error| error.error.into())
    }
}

pub(crate) enum Processed {
    Snapshot(Value),
    Mutation(Result<OperationOutcome, Failure>),
    OutputScale(Reply),
    Switcher(Reply),
    Shell(Reply),
    Agent(Reply),
    Spawn(std::sync::Arc<[String]>, crate::launch::LaunchGpu),
    AgentSpawn {
        socket: PathBuf,
        argv: std::sync::Arc<[String]>,
    },
    AgentScreenshot(AgentScreenshotRequest),
    AgentWait(AgentWaitRequest),
    AgentClipboardRead(AgentClipboardReadRequest),
    WindowScreenshot(WindowScreenshotRequest),
    Quit,
}

#[derive(Debug, Clone)]
pub(crate) enum AgentWaitCondition {
    WindowMapped {
        window: Option<u64>,
        app_id: Option<String>,
        title: Option<String>,
    },
    WindowClosed {
        window: Option<u64>,
        app_id: Option<String>,
        title: Option<String>,
    },
    WindowTitle {
        window: Option<u64>,
        app_id: Option<String>,
        title: String,
    },
    FrameCommit {
        before_generation: u64,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct AgentWaitRequest {
    pub space: SpaceId,
    pub condition: AgentWaitCondition,
    pub timeout: Duration,
}

pub(crate) struct AgentScreenshotRequest {
    pub space: SpaceId,
    pub path: PathBuf,
    pub advance_frame: bool,
    pub clip: AgentScreenshotClip,
}

pub(crate) struct AgentClipboardReadRequest {
    pub space: SpaceId,
    pub mime: String,
    pub read_fd: OwnedFd,
    pub available_mimes: Vec<String>,
}

pub(crate) struct WindowScreenshotRequest {
    pub window: WindowId,
    pub handle: String,
    pub path: Option<PathBuf>,
}

pub(crate) enum Response {
    Immediate(Value),
    Spawn(std::sync::Arc<[String]>, crate::launch::LaunchGpu),
    AgentSpawn {
        socket: PathBuf,
        argv: std::sync::Arc<[String]>,
    },
    AgentScreenshot(AgentScreenshotRequest),
    AgentWait(AgentWaitRequest),
    AgentClipboardRead(AgentClipboardReadRequest),
    WindowScreenshot(WindowScreenshotRequest),
    Quit(Value),
}

struct PendingAgentScreenshot {
    id: u64,
    space: SpaceId,
    path: PathBuf,
    clip: AgentScreenshotClip,
    before_generation: u64,
    responder: Responder,
    timer: RegistrationToken,
}

#[derive(Default)]
pub(crate) struct AgentScreenshotQueue {
    next_id: u64,
    pending: Vec<PendingAgentScreenshot>,
    frame_timer: Option<RegistrationToken>,
}

impl AgentScreenshotQueue {
    pub(crate) fn request<S: 'static>(
        &mut self,
        handle: &LoopHandle<'static, S>,
        server: &mut WaylandServer,
        shot: AgentScreenshotRequest,
        responder: Responder,
        mut capture: impl FnMut(&mut WaylandServer, SpaceId, &Path, bool, &AgentScreenshotClip) -> Reply,
        on_timeout: impl Fn(&mut S, u64) + 'static,
    ) -> io::Result<()> {
        const SETTLE_TIMEOUT: Duration = Duration::from_millis(150);
        const MAX_PENDING_SCREENSHOTS: usize = 16;
        let AgentScreenshotRequest {
            space,
            path,
            advance_frame,
            clip,
        } = shot;
        if !server.agent_space_needs_frame_settle(space, Instant::now(), advance_frame)
            || self.pending.len() >= MAX_PENDING_SCREENSHOTS
        {
            return responder.respond(capture(server, space, &path, advance_frame, &clip));
        }
        server.send_agent_space_frame_callbacks(
            space,
            Duration::from_micros(InputTime::now().micros()),
        );
        let _ = server.flush();
        let before_generation = server.agent_space_commit_generation(space).unwrap_or(0);
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let timer = handle
            .insert_source(Timer::from_duration(SETTLE_TIMEOUT), move |_, _, state| {
                on_timeout(state, id);
                TimeoutAction::Drop
            })
            .map_err(|error| error.error)?;
        self.pending.push(PendingAgentScreenshot {
            id,
            space,
            path,
            clip,
            before_generation,
            responder,
            timer,
        });
        Ok(())
    }

    pub(crate) fn complete_timeout(
        &mut self,
        id: u64,
        server: &mut WaylandServer,
        mut capture: impl FnMut(&mut WaylandServer, SpaceId, &Path, bool, &AgentScreenshotClip) -> Reply,
    ) -> io::Result<()> {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return Ok(());
        };
        let entry = self.pending.remove(index);
        let reply = capture(server, entry.space, &entry.path, false, &entry.clip);
        entry.responder.respond(reply)
    }

    pub(crate) fn pace<S: 'static>(
        &mut self,
        handle: &LoopHandle<'static, S>,
        server: &mut WaylandServer,
        mut capture: impl FnMut(&mut WaylandServer, SpaceId, &Path, bool, &AgentScreenshotClip) -> Reply,
        on_pace: impl Fn(&mut S) + 'static,
    ) -> io::Result<()> {
        if let Some(token) = self.frame_timer.take() {
            handle.remove(token);
        }
        if let Some(delay) = server.pace_agent_space_frame_callbacks(Instant::now()) {
            let token = handle
                .insert_source(Timer::from_duration(delay), move |_, _, state| {
                    on_pace(state);
                    TimeoutAction::Drop
                })
                .map_err(|error| error.error)?;
            self.frame_timer = Some(token);
        }
        let mut index = 0;
        while index < self.pending.len() {
            let ready = match server.agent_space_commit_generation(self.pending[index].space) {
                None => true,
                Some(generation) => generation != self.pending[index].before_generation,
            };
            if ready {
                let entry = self.pending.remove(index);
                handle.remove(entry.timer);
                let reply = capture(server, entry.space, &entry.path, false, &entry.clip);
                entry.responder.respond(reply)?;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    pub(crate) fn close<S>(&mut self, handle: &LoopHandle<'static, S>) {
        if let Some(token) = self.frame_timer.take() {
            handle.remove(token);
        }
        for entry in self.pending.drain(..) {
            handle.remove(entry.timer);
        }
    }
}

const MAX_AGENT_CLIPBOARD_SET_BYTES: usize = 48 * 1024;
const MAX_AGENT_CLIPBOARD_GET_BYTES: usize = 256 * 1024;
const AGENT_CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING_AGENT_CLIPBOARD_READS: usize = 16;

struct PendingAgentClipboard {
    id: u64,
    space: SpaceId,
    mime: String,
    available_mimes: Vec<String>,
    bytes: Vec<u8>,
    responder: Responder,
    fd_token: RegistrationToken,
    timer_token: RegistrationToken,
}

#[derive(Default)]
pub(crate) struct AgentClipboardQueue {
    next_id: u64,
    pending: Vec<PendingAgentClipboard>,
}

impl AgentClipboardQueue {
    pub(crate) fn request<S: 'static>(
        &mut self,
        handle: &LoopHandle<'static, S>,
        request: AgentClipboardReadRequest,
        responder: Responder,
        on_readable: impl Fn(&mut S, u64, &std::fs::File) -> PostAction + 'static,
        on_timeout: impl Fn(&mut S, u64) + 'static,
    ) -> io::Result<()> {
        if self.pending.len() >= MAX_PENDING_AGENT_CLIPBOARD_READS {
            return responder.respond(Err(Failure::new(
                "resource_limit",
                "Too many pending agent clipboard reads",
            )));
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let timer_token = handle
            .insert_source(
                Timer::from_duration(AGENT_CLIPBOARD_READ_TIMEOUT),
                move |_, _, state| {
                    on_timeout(state, id);
                    TimeoutAction::Drop
                },
            )
            .map_err(|error| error.error)?;
        let file = std::fs::File::from(request.read_fd);
        let fd_token = match handle.insert_source(
            Generic::new(file, Interest::READ, PollMode::Level),
            move |_, file, state| Ok(on_readable(state, id, file)),
        ) {
            Ok(token) => token,
            Err(error) => {
                handle.remove(timer_token);
                return Err(error.error.into());
            }
        };
        self.pending.push(PendingAgentClipboard {
            id,
            space: request.space,
            mime: request.mime,
            available_mimes: request.available_mimes,
            bytes: Vec::new(),
            responder,
            fd_token,
            timer_token,
        });
        Ok(())
    }

    pub(crate) fn readable<S>(
        &mut self,
        handle: &LoopHandle<'static, S>,
        id: u64,
        mut file: &std::fs::File,
    ) -> PostAction {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return PostAction::Remove;
        };
        let mut chunk = [0u8; 8192];
        loop {
            match file.read(&mut chunk) {
                Ok(0) => {
                    let entry = self.pending.remove(index);
                    handle.remove(entry.timer_token);
                    let reply = match String::from_utf8(entry.bytes) {
                        Ok(text) => Ok(json!({
                            "space": space_handle(entry.space),
                            "mime": entry.mime,
                            "text": text,
                            "available_mimes": entry.available_mimes,
                        })),
                        Err(_) => Err(Failure::new(
                            "unsupported_operation",
                            "Clipboard selection is not valid UTF-8",
                        )),
                    };
                    let _ = entry.responder.respond(reply);
                    return PostAction::Remove;
                }
                Ok(n) => {
                    let entry = &mut self.pending[index];
                    if entry.bytes.len() + n > MAX_AGENT_CLIPBOARD_GET_BYTES {
                        let entry = self.pending.remove(index);
                        handle.remove(entry.timer_token);
                        let _ = entry.responder.respond(Err(Failure::new(
                            "resource_limit",
                            "Clipboard selection exceeds 256 KiB read limit",
                        )));
                        return PostAction::Remove;
                    }
                    entry.bytes.extend_from_slice(&chunk[..n]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return PostAction::Continue;
                }
                Err(error) => {
                    let entry = self.pending.remove(index);
                    handle.remove(entry.timer_token);
                    let _ = entry.responder.respond(Err(Failure::new(
                        "internal_error",
                        format!("Failed reading clipboard selection: {error}"),
                    )));
                    return PostAction::Remove;
                }
            }
        }
    }

    pub(crate) fn complete_timeout<S>(&mut self, handle: &LoopHandle<'static, S>, id: u64) -> io::Result<()> {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return Ok(());
        };
        let entry = self.pending.remove(index);
        handle.remove(entry.fd_token);
        entry.responder.respond(Err(Failure::new(
            "internal_error",
            "Timed out reading clipboard selection",
        )))
    }

    pub(crate) fn close<S>(&mut self, handle: &LoopHandle<'static, S>) {
        for entry in self.pending.drain(..) {
            handle.remove(entry.fd_token);
            handle.remove(entry.timer_token);
        }
    }
}

const MAX_PENDING_AGENT_WAITS: usize = 32;

struct PendingAgentWait {
    id: u64,
    req: AgentWaitRequest,
    started: Instant,
    responder: Responder,
    timer: RegistrationToken,
}

#[derive(Default)]
pub(crate) struct AgentWaitQueue {
    next_id: u64,
    pending: Vec<PendingAgentWait>,
}

fn agent_wait_window_matches(
    window: &Window,
    mapping_filter: Option<u64>,
    app_id_glob: Option<&str>,
    title_glob: Option<&str>,
) -> bool {
    mapping_filter.is_none_or(|mapping| window.mapping_order() == Some(mapping))
        && app_id_glob.is_none_or(|pat| {
            window
                .app_id()
                .as_deref()
                .is_some_and(|value| afar_core::wayland::glob_match(pat, value))
        })
        && title_glob.is_none_or(|pat| {
            window
                .title()
                .as_deref()
                .is_some_and(|value| afar_core::wayland::glob_match(pat, value))
        })
}

pub(crate) fn evaluate_agent_wait(
    server: &WaylandServer,
    req: &AgentWaitRequest,
    started: Instant,
) -> Option<Reply> {
    if server.agent_space_meta(req.space).is_none() {
        return Some(Err(Failure::new(
            "not_found",
            "Agent space was destroyed while waiting",
        )));
    }
    let commit_generation = server.agent_space_commit_generation(req.space).unwrap_or(0);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let all_windows = || -> Vec<Value> {
        server
            .mapped_windows()
            .filter(|window| window.space() == req.space)
            .map(|window| window_record(server, window))
            .collect()
    };
    match &req.condition {
        AgentWaitCondition::WindowMapped {
            window,
            app_id,
            title,
        } => {
            let matched = server.mapped_windows().find(|w| {
                w.space() == req.space
                    && w.location().is_some()
                    && agent_wait_window_matches(w, *window, app_id.as_deref(), title.as_deref())
            })?;
            Some(Ok(json!({
                "space": space_handle(req.space),
                "satisfied": true,
                "elapsed_ms": elapsed_ms,
                "commit_generation": commit_generation,
                "window": window_record(server, matched),
                "windows": all_windows(),
            })))
        }
        AgentWaitCondition::WindowClosed {
            window,
            app_id,
            title,
        } => {
            let still_open = server.mapped_windows().any(|w| {
                w.space() == req.space
                    && agent_wait_window_matches(w, *window, app_id.as_deref(), title.as_deref())
            });
            if still_open {
                return None;
            }
            Some(Ok(json!({
                "space": space_handle(req.space),
                "satisfied": true,
                "elapsed_ms": elapsed_ms,
                "commit_generation": commit_generation,
                "windows": all_windows(),
            })))
        }
        AgentWaitCondition::WindowTitle {
            window,
            app_id,
            title,
        } => {
            let matched = server.mapped_windows().find(|w| {
                w.space() == req.space
                    && agent_wait_window_matches(w, *window, app_id.as_deref(), Some(title.as_str()))
            })?;
            Some(Ok(json!({
                "space": space_handle(req.space),
                "satisfied": true,
                "elapsed_ms": elapsed_ms,
                "commit_generation": commit_generation,
                "window": window_record(server, matched),
                "windows": all_windows(),
            })))
        }
        AgentWaitCondition::FrameCommit { before_generation } => {
            if commit_generation == *before_generation {
                return None;
            }
            Some(Ok(json!({
                "space": space_handle(req.space),
                "satisfied": true,
                "elapsed_ms": elapsed_ms,
                "commit_generation": commit_generation,
            })))
        }
    }
}

impl AgentWaitQueue {
    pub(crate) fn request<S: 'static>(
        &mut self,
        handle: &LoopHandle<'static, S>,
        server: &mut WaylandServer,
        req: AgentWaitRequest,
        responder: Responder,
        on_timeout: impl Fn(&mut S, u64) + 'static,
    ) -> io::Result<()> {
        let started = Instant::now();
        if let Some(reply) = evaluate_agent_wait(server, &req, started) {
            return responder.respond(reply);
        }
        if self.pending.len() >= MAX_PENDING_AGENT_WAITS {
            return responder.respond(Err(Failure::new(
                "resource_limit",
                "Too many pending agent wait requests",
            )));
        }
        if matches!(req.condition, AgentWaitCondition::FrameCommit { .. }) {
            server.send_agent_space_frame_callbacks(
                req.space,
                Duration::from_micros(InputTime::now().micros()),
            );
            let _ = server.flush();
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let timer = handle
            .insert_source(Timer::from_duration(req.timeout), move |_, _, state| {
                on_timeout(state, id);
                TimeoutAction::Drop
            })
            .map_err(|error| error.error)?;
        self.pending.push(PendingAgentWait {
            id,
            req,
            started,
            responder,
            timer,
        });
        Ok(())
    }

    pub(crate) fn poll<S>(
        &mut self,
        handle: &LoopHandle<'static, S>,
        server: &WaylandServer,
    ) -> io::Result<()> {
        let mut index = 0;
        while index < self.pending.len() {
            if let Some(reply) = evaluate_agent_wait(
                server,
                &self.pending[index].req,
                self.pending[index].started,
            ) {
                let entry = self.pending.remove(index);
                handle.remove(entry.timer);
                entry.responder.respond(reply)?;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    pub(crate) fn complete_timeout(&mut self, id: u64) -> io::Result<()> {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return Ok(());
        };
        let entry = self.pending.remove(index);
        entry.responder.respond(Err(Failure::new(
            "timeout",
            "Timed out waiting for agent space condition",
        )))
    }

    pub(crate) fn close<S>(&mut self, handle: &LoopHandle<'static, S>) {
        for entry in self.pending.drain(..) {
            handle.remove(entry.timer);
        }
    }
}

struct ConfigurationCandidate {
    id: u64,
    deferred_from: Option<u64>,
    path: Option<PathBuf>,
    responder: Option<Responder>,
}

enum ConfigurationCompletion {
    Applied,
    Unchanged,
    Rejected(Failure),
    Superseded,
}

pub(crate) struct Observations {
    revision: u64,
    initialized: bool,
    windows: std::collections::HashMap<afar_core::wayland::WindowId, (u64, Value)>,
    order: Vec<u64>,
    focused: Option<u64>,
    outputs: Vec<Value>,
    focused_output: Option<String>,
    active: bool,
    locked: bool,
    spaces: Vec<Value>,
    active_space: String,
    agent_view: Value,
    agent_socket_dir: PathBuf,
    configuration: Value,
    configuration_key: Option<(u64, Option<(u64, bool)>)>,
    publisher: Publisher,
    candidate: Option<ConfigurationCandidate>,
    replies: Vec<(Responder, Reply)>,
    finished: Vec<Value>,
}

impl Observations {
    pub fn new(server: &mut WaylandServer, publisher: Publisher) -> Self {
        server.enable_desktop_observations();
        Self {
            revision: 1,
            initialized: false,
            windows: Default::default(),
            order: Vec::new(),
            focused: None,
            outputs: Vec::new(),
            focused_output: None,
            active: false,
            locked: false,
            spaces: Vec::new(),
            active_space: format!("s{}", server.active_space().raw()),
            agent_view: Value::Null,
            agent_socket_dir: std::env::temp_dir(),
            configuration: Value::Null,
            configuration_key: None,
            publisher,
            candidate: None,
            replies: Vec::new(),
            finished: Vec::new(),
        }
    }

    pub fn set_agent_socket_dir(&mut self, dir: PathBuf) {
        self.agent_socket_dir = dir;
    }

    pub fn switcher_request(
        &self,
        request: Request,
        connection: u64,
        server: &mut WaylandServer,
        policy: &mut DesktopPolicy,
    ) -> Processed {
        Processed::Switcher(policy.switcher_request(server, &self.publisher, connection, request))
    }

    pub fn shell_request(
        &self,
        request: Request,
        connection: u64,
        server: &mut WaylandServer,
    ) -> Processed {
        Processed::Shell(set_dock_targets(server, connection, request))
    }

    pub fn agent_request(
        &self,
        request: Request,
        connection: u64,
        server: &mut WaylandServer,
    ) -> Processed {
        handle_agent_request(server, &self.agent_socket_dir, connection, request)
    }

    pub fn publish_switcher(
        &self,
        server: &mut WaylandServer,
        policy: &mut DesktopPolicy,
    ) -> io::Result<bool> {
        policy.publish_window_switcher(server, &self.publisher)
    }

    pub fn sync(
        &mut self,
        server: &mut WaylandServer,
        policy: &DesktopPolicy,
        reload: &ReloadSource,
    ) -> io::Result<()> {
        server.retain_shell_dock_connections(|connection| {
            self.publisher.connection_is_live(connection)
        });
        server.retire_expired_agent_spaces(std::time::Instant::now(), |connection| {
            self.publisher.connection_is_live(connection)
        });
        policy.publish_shortcuts(server, &self.publisher)?;
        server.observe_desktop(|server, changes| -> io::Result<()> {
            let emit = self.publisher.has_subscribers();
            let mut events = Vec::new();
            let mut changed = false;
            let mut order_changed = changes.order;
            for (id, kind) in &changes.windows {
                if let Some(window) = server
                    .window(id)
                    .filter(|window| window.is_mapped() && !server.is_agent_space(window.space()))
                {
                    let mapping = window.mapping_order().unwrap();
                    if let Some((old_mapping, record)) = self.windows.get_mut(id) {
                        if *old_mapping != mapping {
                            order_changed = true;
                            if emit { events.push(json!({"type":"window.remove","id":format!("w{old_mapping}")})); }
                        }
                        let mut record_changed = false;
                        if *kind == afar_core::wayland::WindowChange::Full || *old_mapping != mapping {
                            let current = window_record(server, window);
                            record_changed = *record != current;
                            *record = current;
                            *old_mapping = mapping;
                        } else {
                            for (key, value) in geometry_record(server, window) {
                                let object = record.as_object_mut().unwrap();
                                if object.get(key) != Some(&value) {
                                    object.insert(key.into(), value);
                                    record_changed = true;
                                }
                            }
                        }
                        changed |= record_changed;
                        if emit && record_changed { events.push(json!({"type":"window.upsert","window":record})); }
                    } else {
                        let record = window_record(server, window);
                        if emit { events.push(json!({"type":"window.upsert","window":record})); }
                        self.windows.insert(id.clone(), (mapping, record));
                        changed = true;
                        order_changed = true;
                    }
                } else if let Some((mapping, _)) = self.windows.remove(id) {
                    if emit { events.push(json!({"type":"window.remove","id":format!("w{mapping}")})); }
                    changed = true;
                    order_changed = true;
                }
            }
            if order_changed {
                let unplaced = server.mapped_windows().filter(|window| window.location().is_none());
                let order: Vec<_> = unplaced
                    .chain(server.scene_windows().rev())
                    .filter(|window| !server.is_agent_space(window.space()))
                    .map(|window| window.mapping_order().unwrap())
                    .collect();
                if self.order != order {
                    changed = true;
                    self.order = order;
                    if emit { events.push(json!({"type":"order.changed","windows":self.order.iter().map(|mapping|format!("w{mapping}")).collect::<Vec<_>>()})); }
                }
            }
            if changes.output {
                let outputs = server.outputs().map(|(identity, output)| json!({
                    "name":identity.name(),
                    "x":output.location.x,"y":output.location.y,"pixel_width":output.size.w,"pixel_height":output.size.h,"scale":output.scale
                })).collect::<Vec<_>>();
                if self.outputs != outputs {
                    changed = true;
                    self.outputs = outputs;
                    if emit { events.push(json!({"type":"outputs.changed","outputs":self.outputs})); }
                }
                let focused_output = server.output_name();
                if self.focused_output != focused_output {
                    changed = true;
                    self.focused_output = focused_output;
                    if emit { events.push(json!({"type":"focused_output.changed","focused_output":self.focused_output})); }
                }
            }
            let focused = server.keyboard_focus().and_then(|id| server.window(id)).and_then(Window::mapping_order);
            if self.focused != focused {
                changed = true;
                self.focused = focused;
                if emit { events.push(json!({"type":"focus.changed","focused_window":focused.map(|mapping|format!("w{mapping}"))})); }
            }
            if self.active != server.input_active() || self.locked != server.session_locked() {
                changed = true;
                self.active = server.input_active();
                self.locked = server.session_locked();
                if emit { events.push(json!({"type":"session.changed","active":self.active,"locked":self.locked})); }
            }
            let spaces = spaces_record(server);
            let active_space = format!("s{}", server.active_space().raw());
            let agent_view = agent_view_record(server);
            if self.spaces != spaces || self.active_space != active_space || self.agent_view != agent_view {
                changed = true;
                self.spaces = spaces;
                self.active_space = active_space;
                self.agent_view = agent_view;
                if emit {
                    events.push(json!({
                        "type": "spaces.changed",
                        "spaces": self.spaces,
                        "active_space": self.active_space,
                        "agent_view": self.agent_view,
                    }));
                }
            }
            self.finish_deferred_configuration(policy);
            let pending = if reload.preparing() { Some((reload.generation(), true)) }
                else if policy.configuration_deferred() { Some((reload.generation(), false)) } else { None };
            let key = (policy.configuration_revision(), pending);
            if self.configuration_key != Some(key) {
                self.configuration_key = Some(key);
                self.configuration = json!({"path":reload.path().to_string_lossy(),"revision":key.0.to_string(),
                    "pending":pending.map(|(candidate, preparing)| json!({"candidate":candidate.to_string(),"phase":if preparing {"preparing"} else {"deferred"}}))});
                changed = true;
                if emit { events.push(json!({"type":"configuration.changed","configuration":self.configuration})); }
            }
            changed |= !self.finished.is_empty();
            if emit { events.append(&mut self.finished); } else { self.finished.clear(); }
            if self.initialized && changed {
                self.revision = self.revision.checked_add(1).expect("state revision exhausted");
                if emit { self.publisher.publish(&json!({"v":1,"event":"desktop.changed","data":{"revision":self.revision.to_string(),"changes":events}}))?; }
            }
            self.initialized = true;
            Ok(())
        })?;
        if let Some(candidate) = &mut self.candidate
            && candidate.deferred_from.is_some()
            && let Some(responder) = candidate.responder.take()
        {
            self.replies.push((
                responder,
                Ok(configuration_result(
                    candidate.id,
                    "deferred",
                    policy.configuration_revision(),
                )),
            ));
        }
        for (responder, reply) in self.replies.drain(..) {
            responder.respond(reply)?;
        }
        Ok(())
    }

    pub fn configuration_request(
        &mut self,
        request: Request,
        responder: Responder,
        server: &mut WaylandServer,
        policy: &mut DesktopPolicy,
        reload: &mut ReloadSource,
    ) -> io::Result<()> {
        if request.method == "config.get" {
            if request.params.len() != 1 {
                return responder
                    .respond(Err(Failure::new("invalid_params", "Expected only source")));
            }
            let runtime = match request.params.get("source").and_then(Value::as_str) {
                Some("file") => None,
                Some("runtime") => Some((
                    policy.shortcut_settings().borrow().clone(),
                    server
                        .outputs()
                        .map(|(output, configuration)| (output.name(), configuration.scale))
                        .collect(),
                )),
                _ => {
                    return responder.respond(Err(Failure::new(
                        "invalid_params",
                        "source must be file or runtime",
                    )));
                }
            };
            return reload.get(responder, policy.configuration_revision(), runtime);
        }
        let candidate = if request.method == "config.apply" {
            if request.params.len() != 2 {
                return responder.respond(Err(Failure::new(
                    "invalid_params",
                    "Expected only kdl and persist",
                )));
            }
            let (Some(source), Some(persist)) = (
                request.params.get("kdl").and_then(Value::as_str),
                request.params.get("persist").and_then(Value::as_bool),
            ) else {
                return responder.respond(Err(Failure::new(
                    "invalid_params",
                    "kdl must be a string and persist must be a boolean",
                )));
            };
            reload.apply(source.into(), persist)
        } else {
            if !request.params.is_empty() {
                return responder.respond(Err(Failure::new(
                    "invalid_params",
                    "Method takes empty params",
                )));
            }
            if request.method == "config.check" {
                return reload.check(responder);
            }
            reload.control_reload()
        };
        let candidate = match candidate {
            Ok(candidate) => candidate,
            Err(error) => return responder.respond(Err(error)),
        };
        self.configuration_requested(candidate, policy, Some(responder));
        policy.discard_pending_configuration();
        self.sync(server, policy, reload)
    }

    pub fn configuration_requested(
        &mut self,
        candidate: u64,
        policy: &DesktopPolicy,
        responder: Option<Responder>,
    ) {
        self.finish_deferred_configuration(policy);
        if self.candidate.is_some() {
            self.configuration_finished(
                ConfigurationCompletion::Superseded,
                policy.configuration_revision(),
            );
        }
        self.candidate = Some(ConfigurationCandidate {
            id: candidate,
            deferred_from: None,
            path: None,
            responder,
        });
    }

    pub fn configuration_event(
        &mut self,
        event: crate::config::reload::Event,
        validation: &mut Option<afar_core::wayland::OutputScaleError>,
        server: &mut WaylandServer,
        policy: &mut DesktopPolicy,
    ) -> io::Result<()> {
        use crate::config::reload::Event;
        match event {
            Event::Validate(settings) => {
                *validation = server
                    .validate_configured_outputs(&settings.configured_outputs(server))
                    .err();
            }
            Event::Requested(candidate) => {
                self.configuration_requested(candidate, policy, None);
                policy.discard_pending_configuration();
            }
            Event::Prepared {
                candidate,
                path,
                result: prepared,
            } => {
                self.candidate
                    .as_mut()
                    .expect("prepared candidate was admitted")
                    .path = Some(path);
                assert_eq!(
                    self.candidate.as_ref().map(|candidate| candidate.id),
                    Some(candidate)
                );
                let completion = match *prepared {
                    Ok(Some(settings)) => {
                        let applied = policy.offer_configuration(server, settings)?;
                        if let Some(error) = policy.take_configuration_rejection() {
                            Some(ConfigurationCompletion::Rejected(
                                self.output_configuration_error(error),
                            ))
                        } else if policy.configuration_deferred() {
                            self.candidate.as_mut().unwrap().deferred_from =
                                Some(policy.configuration_revision());
                            None
                        } else {
                            Some(if applied {
                                ConfigurationCompletion::Applied
                            } else {
                                ConfigurationCompletion::Unchanged
                            })
                        }
                    }
                    Ok(None) => Some(ConfigurationCompletion::Unchanged),
                    Err(error) => {
                        log::warn!("Configuration reload rejected: {error}");
                        Some(ConfigurationCompletion::Rejected(invalid_configuration(
                            error,
                        )))
                    }
                };
                if let Some(completion) = completion {
                    self.configuration_finished(completion, policy.configuration_revision());
                }
            }
            Event::WatchFailed(error) => log::warn!(
                "Automatic configuration watching stopped: {error}; SIGHUP still requests reload"
            ),
            Event::WorkerStopped(error) => return Err(error),
        }
        Ok(())
    }

    fn output_configuration_error(&self, error: afar_core::wayland::OutputScaleError) -> Failure {
        let path = self
            .candidate
            .as_ref()
            .and_then(|candidate| candidate.path.as_ref())
            .expect("output validation follows configuration preparation");
        invalid_configuration(crate::config::Error {
            path: path.clone(),
            line: 1,
            column: 1,
            message: error.to_string(),
        })
    }

    fn finish_deferred_configuration(&mut self, policy: &DesktopPolicy) {
        if let Some(before) = self
            .candidate
            .as_ref()
            .and_then(|candidate| candidate.deferred_from)
            && !policy.configuration_deferred()
        {
            self.configuration_finished(
                if let Some(error) = policy.take_configuration_rejection() {
                    ConfigurationCompletion::Rejected(self.output_configuration_error(error))
                } else if policy.configuration_revision() != before {
                    ConfigurationCompletion::Applied
                } else {
                    ConfigurationCompletion::Unchanged
                },
                policy.configuration_revision(),
            );
        }
    }

    fn configuration_finished(&mut self, completion: ConfigurationCompletion, revision: u64) {
        let candidate = self
            .candidate
            .take()
            .expect("completion has an admitted candidate");
        let (outcome, error) = match &completion {
            ConfigurationCompletion::Applied => ("applied", Value::Null),
            ConfigurationCompletion::Unchanged => ("unchanged", Value::Null),
            ConfigurationCompletion::Rejected(error) => ("rejected", json!(error)),
            ConfigurationCompletion::Superseded => ("superseded", Value::Null),
        };
        self.finished.push(json!({"type":"configuration.finished","candidate":candidate.id.to_string(),"outcome":outcome,"error":error}));
        if let Some(responder) = candidate.responder {
            let reply = match completion {
                ConfigurationCompletion::Applied | ConfigurationCompletion::Unchanged => {
                    Ok(configuration_result(candidate.id, outcome, revision))
                }
                ConfigurationCompletion::Rejected(error) => Err(error),
                ConfigurationCompletion::Superseded => Err(Failure::new(
                    "superseded",
                    "Configuration candidate was replaced by a newer request",
                )),
            };
            self.replies.push((responder, reply));
        }
    }

    pub fn begin(
        &mut self,
        request: Request,
        server: &mut WaylandServer,
        policy: &mut DesktopPolicy,
        reload: &ReloadSource,
    ) -> Result<Processed, Failure> {
        if request.method == "output.set_scale" {
            self.sync(server, policy, reload)
                .map_err(|error| Failure::new("internal_error", error.to_string()))?;
            return Ok(Processed::OutputScale(set_output_scale(server, request)));
        }
        if request.method == "window.screenshot" {
            self.sync(server, policy, reload)
                .map_err(|error| Failure::new("internal_error", error.to_string()))?;
            return window_screenshot_params(server, &request).map(Processed::WindowScreenshot);
        }
        let invocation = match request.method.as_str() {
            "state.get" | "events.subscribe" => {
                if !request.params.is_empty() {
                    return Err(Failure::new("invalid_params", "Method takes empty params"));
                }
                None
            }
            "command.execute" => Some(Invocation::parse(request.params)?),
            _ => return Err(Failure::new("unknown_method", "Unknown control method")),
        };
        self.sync(server, policy, reload)
            .map_err(|error| Failure::new("internal_error", error.to_string()))?;
        Ok(match invocation {
            None => Processed::Snapshot(self.snapshot()),
            Some(invocation) => match policy.execute_control(server, invocation) {
                Ok(crate::policy::ControlEffect::Window(outcome)) => {
                    Processed::Mutation(Ok(outcome))
                }
                Ok(crate::policy::ControlEffect::Spawn(argv, gpu)) => Processed::Spawn(argv, gpu),
                Ok(crate::policy::ControlEffect::Quit) => Processed::Quit,
                Err(error) => Processed::Mutation(Err(error)),
            },
        })
    }

    pub fn finish(&self, result: Result<OperationOutcome, Failure>) -> Reply {
        result.map(|outcome| json!({"outcome":match outcome { OperationOutcome::Applied=>"applied",OperationOutcome::Unchanged=>"unchanged",OperationOutcome::Accepted=>"accepted" },"revision":self.revision.to_string()}))
    }

    pub fn snapshot(&self) -> Value {
        let by_mapping: std::collections::HashMap<_, _> = self
            .windows
            .values()
            .map(|(mapping, record)| (*mapping, record))
            .collect();
        json!({"revision":self.revision.to_string(),"windows":self.order.iter().map(|mapping| by_mapping[mapping]).collect::<Vec<_>>(),
            "focused_window":self.focused.map(|mapping|format!("w{mapping}")),"outputs":self.outputs,"focused_output":self.focused_output,
            "active":self.active,"locked":self.locked,"active_space":self.active_space,"agent_view":self.agent_view,"spaces":self.spaces,"configuration":self.configuration})
    }
}

pub(crate) fn gpu_status_value(
    configured: &crate::config::GpuConfig,
    state: &crate::startup::GpuSessionState,
) -> Value {
    let effective = state.effective_config(configured);
    let restart_required = state.restart_required(configured);
    let devices: Vec<Value> = state
        .devices
        .iter()
        .map(|device| {
            json!({
                "primary_node": device.primary_node.to_string_lossy(),
                "render_node": device.render_node.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "kind": device.kind.as_str(),
                "driver": device.driver,
                "pci_id": device.pci_id,
                "boot_vga": device.boot_vga,
                "connected_displays": device.connected_displays,
            })
        })
        .collect();
    json!({
        "configured_mode": effective.mode.as_str(),
        "active_mode": state.active_mode.as_str(),
        "restart_required": restart_required,
        "render_device": state.active_render_device.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "display_device": state.display_device.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "cross_gpu": state.cross_gpu,
        "offload_apps": effective.offload,
        "devices": devices,
    })
}

pub(crate) fn gpu_request(
    request: &Request,
    server: &WaylandServer,
    policy: &mut DesktopPolicy,
    reload: &mut ReloadSource,
    gpu_state: &mut crate::startup::GpuSessionState,
) -> Reply {
    match request.method.as_str() {
        "gpu.get" => {
            if !request.params.is_empty() {
                return Err(Failure::new("invalid_params", "Method takes empty params"));
            }
            Ok(gpu_status_value(&policy.gpu_config(), gpu_state))
        }
        "gpu.set_mode" => {
            for key in request.params.keys() {
                if !matches!(key.as_str(), "mode" | "persist" | "render_device") {
                    return Err(Failure::new(
                        "invalid_params",
                        format!("Unknown gpu.set_mode parameter {key:?}"),
                    ));
                }
            }
            let mode_str = request
                .params
                .get("mode")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    Failure::new(
                        "invalid_params",
                        "mode must be hybrid, integrated, or discrete",
                    )
                })?;
            let mode = mode_str
                .parse::<afar_core::backend::GpuMode>()
                .map_err(|message| Failure::new("invalid_params", message))?;
            let persist = match request.params.get("persist") {
                None => true,
                Some(value) => value.as_bool().ok_or_else(|| {
                    Failure::new("invalid_params", "persist must be a boolean")
                })?,
            };
            let render_device = match request.params.get("render_device") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(raw)) => {
                    let path = PathBuf::from(raw);
                    if raw.is_empty() || raw.contains('\0') || !path.is_absolute() {
                        return Err(Failure::new(
                            "invalid_params",
                            "render_device must be an absolute path without NUL or null",
                        ));
                    }
                    Some(Some(path))
                }
                Some(_) => {
                    return Err(Failure::new(
                        "invalid_params",
                        "render_device must be an absolute path string or null",
                    ));
                }
            };
            if server.session_locked() {
                return Err(Failure::new("locked", "Session is locked"));
            }
            let current = policy.shortcut_settings().borrow().clone();
            let updated_kdl = current.with_gpu_update(
                mode,
                render_device.as_ref().map(|opt| opt.as_deref()),
            );
            let next_settings = crate::config::Settings::parse(reload.path(), &updated_kdl)
                .map_err(|error| Failure::new("invalid_params", error.to_string()))?;
            if persist {
                reload.save_source(&updated_kdl).map_err(|error| {
                    Failure::new(
                        "internal_error",
                        format!("Cannot persist GPU configuration: {error}"),
                    )
                })?;
            }
            let _ = policy.apply_gpu_settings(next_settings);
            gpu_state.clear_cli_override();
            gpu_state.sync_after_config_change(&policy.gpu_config());
            Ok(gpu_status_value(&policy.gpu_config(), gpu_state))
        }
        _ => Err(Failure::new("unknown_method", "Unknown control method")),
    }
}

fn handle(window: &Window) -> String {
    format!(
        "w{}",
        window.mapping_order().expect("observed window is mapped")
    )
}

fn mode(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Normal => "normal",
        WindowMode::Maximized => "maximized",
        WindowMode::Fullscreen => "fullscreen",
    }
}

fn geometry_record(server: &WaylandServer, window: &Window) -> [(&'static str, Value); 3] {
    let geometry = window.location().zip(window.geometry()).map(|(location, geometry)| json!({"x":location.x,"y":location.y,"width":geometry.size.w,"height":geometry.size.h}));
    let pending = server.window_pending(window.id()).map(|pending|json!({"mode":mode(pending.mode),"size":pending.size.map(|size|json!({"width":size.w,"height":size.h}))}));
    [
        ("geometry", json!(geometry)),
        ("mode", json!(mode(window.mode()))),
        ("pending", json!(pending)),
    ]
}

fn window_record(server: &WaylandServer, window: &Window) -> Value {
    let x11_window_id = window.x11_window_id();
    let parent = window
        .parent()
        .and_then(|id| server.window(id))
        .filter(|window| window.is_mapped())
        .map(handle);
    let mut record = json!({"id":handle(window),"space":format!("s{}", window.space().raw()),"backend":if x11_window_id.is_some(){"xwayland"}else{"wayland"},"x11_window_id":x11_window_id,
        "title":window.title(),"app_id":window.app_id(),"parent":parent,"output":window.output_name(),"minimized":window.is_minimized(),"minimized_requested":window.is_minimized_independently(),"always_on_top":server.window_always_on_top(window.id())});
    record.as_object_mut().unwrap().insert(
        "app_menu".into(),
        window
            .app_menu()
            .map(|menu| json!({"service_name":menu.service_name,"object_path":menu.object_path}))
            .unwrap_or(Value::Null),
    );
    for (key, value) in geometry_record(server, window) {
        record.as_object_mut().unwrap().insert(key.into(), value);
    }
    record
}

pub(crate) fn invalid_configuration(error: crate::config::Error) -> Failure {
    Failure {
        code: "invalid_config".into(),
        message: error.to_string(),
        data: Some(
            json!({"path":error.path.to_string_lossy(),"line":error.line,"column":error.column}),
        ),
    }
}

fn configuration_result(candidate: u64, outcome: &str, revision: u64) -> Value {
    json!({"candidate":candidate.to_string(),"outcome":outcome,"configuration_revision":revision.to_string()})
}

fn set_output_scale(server: &mut WaylandServer, request: Request) -> Reply {
    let invalid = |message| Failure::new("invalid_params", message);
    if request.params.len() != 2 {
        return Err(invalid("Expected only name and scale"));
    }
    let name = request
        .params
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty() && !name.contains('\0'))
        .ok_or_else(|| invalid("Output name must be a nonempty string without NUL"))?;
    let value = request
        .params
        .get("scale")
        .and_then(Value::as_f64)
        .ok_or_else(|| invalid("Scale must be a number"))?;
    let scale = afar_core::wayland::OutputScale::new(value)
        .map_err(|error| Failure::new("invalid_params", error.to_string()))?;
    let scale = server.set_output_scale(name, scale).map_err(|error| {
        use afar_core::wayland::OutputScaleError::*;
        Failure::new(
            match error {
                NotFound => "not_found",
                Locked => "locked",
                Inactive => "inactive",
                Invalid | TooLarge | UnsupportedMode | DynamicMode | DynamicDisable => {
                    "invalid_params"
                }
            },
            error.to_string(),
        )
    })?;
    Ok(json!({"name":name,"scale":scale}))
}

fn parse_rect_fields(
    entry: &Value,
) -> Result<smithay::utils::Rectangle<i32, smithay::utils::Logical>, Failure> {
    fn invalid(msg: impl Into<String>) -> Failure {
        Failure::new("invalid_params", msg)
    }
    let int_field = |name| {
        entry
            .get(name)
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| invalid(format!("{name} must be a 32-bit integer")))
    };
    let x = int_field("x")?;
    let y = int_field("y")?;
    let width = int_field("width")?;
    let height = int_field("height")?;
    if width <= 0 || height <= 0 {
        return Err(invalid("width and height must be positive"));
    }
    Ok(smithay::utils::Rectangle::new(
        (x, y).into(),
        (width, height).into(),
    ))
}

fn parse_window_handle(raw: &str) -> Option<u64> {
    let digits = raw.strip_prefix('w')?;
    if digits.is_empty() || digits.starts_with('0') {
        return None;
    }
    let parsed: u64 = digits.parse().ok()?;
    (parsed > 0).then_some(parsed)
}

fn set_dock_targets(server: &mut WaylandServer, connection: u64, request: Request) -> Reply {
    use afar_core::wayland::{DockAppTarget, DockTargetError, DockWindowTarget};
    let invalid = |message: &str| Failure::new("invalid_params", message);
    for key in request.params.keys() {
        if !matches!(key.as_str(), "output" | "windows" | "apps") {
            return Err(invalid("Expected only output, windows, and apps"));
        }
    }
    let output_name = match request.params.get("output") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.is_empty() && !name.contains('\0') => {
            Some(name.as_str())
        }
        _ => {
            return Err(invalid(
                "output must be a nonempty string without NUL or null",
            ));
        }
    };

    let mut windows = Vec::new();
    if let Some(raw_windows) = request.params.get("windows") {
        let list = raw_windows
            .as_array()
            .ok_or_else(|| invalid("windows must be an array"))?;
        if list.len() > 256 {
            return Err(Failure::new(
                "resource_limit",
                "Connection exceeded the 256 dock target limit",
            ));
        }
        windows.reserve(list.len());
        for item in list {
            let obj = item
                .as_object()
                .ok_or_else(|| invalid("Each windows entry must be an object"))?;
            if obj.len() != 5
                || !["id", "x", "y", "width", "height"]
                    .iter()
                    .all(|k| obj.contains_key(*k))
            {
                return Err(invalid(
                    "Each windows entry requires id, x, y, width, and height",
                ));
            }
            let id_str = obj
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("id must be a window handle string"))?;
            let mapping_order =
                parse_window_handle(id_str).ok_or_else(|| invalid("Invalid window handle"))?;
            let rect = parse_rect_fields(item)?;
            windows.push(DockWindowTarget {
                mapping_order,
                rect,
            });
        }
    }

    let mut apps = Vec::new();
    if let Some(raw_apps) = request.params.get("apps") {
        let list = raw_apps
            .as_array()
            .ok_or_else(|| invalid("apps must be an array"))?;
        if windows.len() + list.len() > 256 {
            return Err(Failure::new(
                "resource_limit",
                "Connection exceeded the 256 dock target limit",
            ));
        }
        apps.reserve(list.len());
        for item in list {
            let obj = item
                .as_object()
                .ok_or_else(|| invalid("Each apps entry must be an object"))?;
            if obj.len() != 5
                || !["app_id", "x", "y", "width", "height"]
                    .iter()
                    .all(|k| obj.contains_key(*k))
            {
                return Err(invalid(
                    "Each apps entry requires app_id, x, y, width, and height",
                ));
            }
            let app_id = obj
                .get("app_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.contains('\0'))
                .ok_or_else(|| invalid("app_id must be 1..=256 bytes without NUL"))?;
            let rect = parse_rect_fields(item)?;
            apps.push(DockAppTarget {
                app_id: app_id.to_owned(),
                rect,
            });
        }
    }

    server
        .set_shell_dock_targets(connection, output_name, windows, apps)
        .map_err(|error| {
            Failure::new(
                match error {
                    DockTargetError::NoOutput => "no_output",
                    DockTargetError::OutputNotFound => "not_found",
                    DockTargetError::ResourceLimit => "resource_limit",
                },
                error.to_string(),
            )
        })?;
    Ok(json!({"applied": true}))
}

fn space_handle(space: afar_core::wayland::SpaceId) -> String {
    format!("s{}", space.raw())
}

fn parse_space_handle(raw: &str) -> Option<u64> {
    let digits = raw.strip_prefix('s')?;
    if digits.is_empty() || digits.starts_with('0') {
        return None;
    }
    let parsed: u64 = digits.parse().ok()?;
    (parsed > 0).then_some(parsed)
}

fn resolve_agent_space(
    server: &WaylandServer,
    raw: &str,
) -> Result<afar_core::wayland::SpaceId, Failure> {
    let raw_id = parse_space_handle(raw)
        .ok_or_else(|| Failure::new("invalid_params", "Invalid space handle"))?;
    server
        .spaces()
        .into_iter()
        .find(|space| space.id.raw() == raw_id && server.is_agent_space(space.id))
        .map(|space| space.id)
        .ok_or_else(|| Failure::new("not_found", "Unknown or non-agent space"))
}

fn agent_view_mode_str(mode: afar_core::wayland::AgentViewMode) -> &'static str {
    use afar_core::wayland::AgentViewMode;
    match mode {
        AgentViewMode::Detached => "detached",
        AgentViewMode::Preview => "preview",
        AgentViewMode::Observe => "observe",
        AgentViewMode::Takeover => "takeover",
    }
}

fn agent_viewport_record(vp: &afar_core::wayland::AgentViewViewport) -> Value {
    json!({
        "x": vp.x,
        "y": vp.y,
        "width": vp.width,
        "height": vp.height,
        "output": vp.output,
        "radius": vp.radius,
    })
}

fn agent_view_rect_record(rect: &afar_core::wayland::AgentViewRect) -> Value {
    json!({
        "x": rect.x,
        "y": rect.y,
        "width": rect.width,
        "height": rect.height,
        "output": rect.output,
    })
}

fn agent_view_record(server: &WaylandServer) -> Value {
    match server.agent_view() {
        Some(view) if view.mode != afar_core::wayland::AgentViewMode::Detached => json!({
            "space": space_handle(view.space),
            "mode": agent_view_mode_str(view.mode),
            "exclusive": view.exclusive,
            "chrome": view.chrome,
            "viewport": view.viewport.as_ref().map(agent_viewport_record),
            "host_window": view.host_window.as_ref().and_then(|id| {
                server
                    .window(id)
                    .and_then(|w| w.mapping_order())
                    .map(|mapping| format!("w{mapping}"))
            }),
            "content_rect": server
                .agent_view_content_rect()
                .as_ref()
                .map(agent_view_rect_record),
        }),
        _ => Value::Null,
    }
}

fn agent_space_record(meta: &afar_core::wayland::AgentSpaceMeta) -> Value {
    use afar_core::wayland::AgentSpaceLifetime;
    json!({
        "id": space_handle(meta.id),
        "name": meta.name,
        "socket": meta.socket.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "width": meta.width,
        "height": meta.height,
        "scale": meta.scale,
        "refresh_millihertz": meta.refresh_millihertz,
        "window_count": meta.window_count,
        "lifetime": match meta.lifetime {
            AgentSpaceLifetime::Manual => "manual",
            AgentSpaceLifetime::OwnerConnection(_) => "owner_connection",
        },
        "idle_timeout_secs": meta.idle_timeout_secs,
        "view_mode": agent_view_mode_str(meta.view_mode),
        "exclusive": meta.exclusive,
    })
}

fn spaces_record(server: &WaylandServer) -> Vec<Value> {
    use afar_core::wayland::SpaceKind;
    server
        .spaces()
        .into_iter()
        .map(|space| {
            json!({
                "id": space_handle(space.id),
                "kind": match space.kind {
                    SpaceKind::Interactive => "interactive",
                    SpaceKind::Agent => "agent",
                },
                "name": space.name,
                "slot": space.slot,
                "active": space.active,
                "window_count": space.window_count,
            })
        })
        .collect()
}

fn parse_pointer_button(value: &Value) -> Result<u32, Failure> {
    match value {
        Value::String(name) => match name.as_str() {
            "left" => Ok(0x110),
            "right" => Ok(0x111),
            "middle" => Ok(0x112),
            _ => Err(Failure::new(
                "invalid_params",
                "Button must be left, right, middle, or a numeric code",
            )),
        },
        Value::Number(num) => num
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| Failure::new("invalid_params", "Button code must fit in u32")),
        _ => Err(Failure::new("invalid_params", "Invalid pointer button")),
    }
}

fn parse_agent_space_param(
    server: &WaylandServer,
    request: &Request,
) -> Result<afar_core::wayland::SpaceId, Failure> {
    let raw = request
        .params
        .get("space")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("invalid_params", "space handle string is required"))?;
    resolve_agent_space(server, raw)
}

fn handle_agent_request(
    server: &mut WaylandServer,
    socket_dir: &Path,
    connection: u64,
    request: Request,
) -> Processed {
    let reply = match request.method.as_str() {
        "agent.create" => agent_create(server, socket_dir, connection, &request),
        "agent.list" => {
            if !request.params.is_empty() {
                Err(Failure::new("invalid_params", "Method takes empty params"))
            } else {
                let spaces: Vec<_> = server
                    .agent_spaces_meta()
                    .iter()
                    .map(agent_space_record)
                    .collect();
                Ok(json!({ "spaces": spaces }))
            }
        }
        "agent.state" => agent_state(server, &request),
        "agent.destroy" => agent_destroy(server, &request),
        "agent.spawn" => {
            return match agent_spawn_params(server, &request) {
                Ok((socket, argv)) => Processed::AgentSpawn { socket, argv },
                Err(error) => Processed::Agent(Err(error)),
            };
        }
        "agent.input" => agent_input(server, &request),
        "agent.screenshot" => {
            return match agent_screenshot_params(server, &request) {
                Ok(shot) => Processed::AgentScreenshot(shot),
                Err(error) => Processed::Agent(Err(error)),
            };
        }
        "agent.wait" => {
            return match agent_wait_params(server, &request) {
                Ok(wait) => Processed::AgentWait(wait),
                Err(error) => Processed::Agent(Err(error)),
            };
        }
        "agent.clipboard.set" => agent_clipboard_set(server, &request),
        "agent.clipboard.get" => match agent_clipboard_get(server, &request) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(pending)) => return Processed::AgentClipboardRead(pending),
            Err(error) => Err(error),
        },
        "agent.view" => agent_view(server, connection, &request),
        "agent.window" => agent_window(server, &request),
        "agent.resize" => agent_resize(server, &request),
        _ => Err(Failure::new("unknown_method", "Unknown control method")),
    };
    Processed::Agent(reply)
}

fn agent_create(
    server: &mut WaylandServer,
    socket_dir: &Path,
    connection: u64,
    request: &Request,
) -> Reply {
    use afar_core::wayland::AgentSpaceLifetime;
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(
            key.as_str(),
            "name"
                | "width"
                | "height"
                | "scale"
                | "refresh_millihertz"
                | "lifetime"
                | "idle_timeout_secs"
        ) {
            return Err(invalid("Unknown parameter for agent.create"));
        }
    }
    let name = request
        .params
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'))
        .ok_or_else(|| invalid("name must be 1..=128 bytes without NUL"))?;
    let width = match request.params.get("width") {
        None => 1280,
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|w| (64..=7680).contains(w))
            .ok_or_else(|| invalid("width must be in 64..=7680"))?,
    };
    let height = match request.params.get("height") {
        None => 720,
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|h| (64..=7680).contains(h))
            .ok_or_else(|| invalid("height must be in 64..=7680"))?,
    };
    let scale = match request.params.get("scale") {
        None => 1.0,
        Some(v) => v
            .as_f64()
            .filter(|s| s.is_finite() && (0.5..=4.0).contains(s))
            .ok_or_else(|| invalid("scale must be in 0.5..=4.0"))?,
    };
    let refresh_millihertz = match request.params.get("refresh_millihertz") {
        None => afar_core::wayland::DEFAULT_AGENT_REFRESH_MILLIHERTZ,
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|r| {
                (afar_core::wayland::MIN_AGENT_REFRESH_MILLIHERTZ
                    ..=afar_core::wayland::MAX_AGENT_REFRESH_MILLIHERTZ)
                    .contains(r)
            })
            .ok_or_else(|| invalid("refresh_millihertz must be an integer in 1000..=1000000"))?,
    };
    let lifetime = match request.params.get("lifetime") {
        None => AgentSpaceLifetime::Manual,
        Some(v) => match v.as_str() {
            Some("manual") => AgentSpaceLifetime::Manual,
            Some("owner_connection") => AgentSpaceLifetime::OwnerConnection(connection),
            _ => return Err(invalid("lifetime must be manual or owner_connection")),
        },
    };
    let idle_timeout_secs = match request.params.get("idle_timeout_secs") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|&s| s >= 1)
                .ok_or_else(|| invalid("idle_timeout_secs must be >= 1"))?,
        ),
    };
    let space = server.create_agent_space_with_refresh(
        name,
        (width, height).into(),
        scale,
        refresh_millihertz,
    );
    server.set_agent_space_lifetime(space, lifetime, idle_timeout_secs);
    let socket = socket_dir.join(format!("agent-{}.sock", space.raw()));
    if let Err(error) = server.bind_agent_space_socket(space, socket.clone()) {
        server.destroy_agent_space(space);
        return Err(Failure::new(
            "internal_error",
            format!("Cannot bind agent space socket: {error}"),
        ));
    }
    let meta = server.agent_space_meta(space).unwrap();
    Ok(agent_space_record(&meta))
}

fn agent_state(server: &WaylandServer, request: &Request) -> Reply {
    if request.params.len() != 1 {
        return Err(Failure::new("invalid_params", "Expected only space"));
    }
    let space = parse_agent_space_param(server, request)?;
    let meta = server
        .agent_space_meta(space)
        .ok_or_else(|| Failure::new("not_found", "Agent space not found"))?;
    let focused_window = server
        .agent_space_keyboard_focus(space)
        .and_then(|id| server.window(id))
        .filter(|window| window.is_mapped())
        .map(handle);
    let windows: Vec<_> = server
        .mapped_windows()
        .filter(|window| window.space() == space)
        .map(|window| window_record(server, window))
        .collect();
    let pointer_loc = server.agent_space_pointer_location(space).unwrap_or_default();
    let popup_grab = server.agent_space_popup_grab_active(space);
    let popups: Vec<_> = server
        .agent_space_popups(space)
        .into_iter()
        .filter_map(|(parent_id, rect, mapped)| {
            let parent_window = server
                .window(&parent_id)
                .filter(|w| w.is_mapped())
                .map(handle)?;
            Some(json!({
                "parent_window": parent_window,
                "geometry": {
                    "x": rect.loc.x,
                    "y": rect.loc.y,
                    "width": rect.size.w,
                    "height": rect.size.h,
                },
                "mapped": mapped,
            }))
        })
        .collect();
    Ok(json!({
        "space": agent_space_record(&meta),
        "focused_window": focused_window,
        "windows": windows,
        "pointer": {
            "x": pointer_loc.x,
            "y": pointer_loc.y,
            "popup_grab": popup_grab,
        },
        "popups": popups,
    }))
}

fn agent_destroy(server: &mut WaylandServer, request: &Request) -> Reply {
    if request.params.len() != 1 {
        return Err(Failure::new("invalid_params", "Expected only space"));
    }
    let space = parse_agent_space_param(server, request)?;
    let destroyed = server.destroy_agent_space(space);
    Ok(json!({ "destroyed": destroyed }))
}

fn agent_spawn_params(
    server: &WaylandServer,
    request: &Request,
) -> Result<(PathBuf, std::sync::Arc<[String]>), Failure> {
    if request.params.len() != 2 {
        return Err(Failure::new("invalid_params", "Expected space and argv"));
    }
    let space = parse_agent_space_param(server, request)?;
    let socket = server
        .agent_space_socket(space)
        .map(Path::to_path_buf)
        .ok_or_else(|| Failure::new("internal_error", "Agent space has no bound socket"))?;
    let raw_argv = request
        .params
        .get("argv")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("invalid_params", "argv must be a string array"))?;
    let mut argv = Vec::with_capacity(raw_argv.len());
    for entry in raw_argv {
        let s = entry
            .as_str()
            .ok_or_else(|| Failure::new("invalid_params", "argv entries must be strings"))?;
        argv.push(s.to_owned());
    }
    afar_control::validate_spawn(&argv).map_err(|msg| Failure::new("invalid_params", msg))?;
    Ok((socket, argv.into()))
}

fn resolve_agent_window_origin(
    server: &WaylandServer,
    space: SpaceId,
    event: &afar_control::serde_json::Map<String, Value>,
) -> Result<Option<smithay::utils::Point<f64, smithay::utils::Logical>>, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    match event.get("window") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id_str)) => {
            let mapping =
                parse_window_handle(id_str).ok_or_else(|| invalid("Invalid window handle"))?;
            let origin = server
                .mapped_windows()
                .find(|w| w.space() == space && w.mapping_order() == Some(mapping))
                .and_then(|w| w.location())
                .map(|loc| loc.to_f64())
                .ok_or_else(|| Failure::new("not_found", "Window not found in space"))?;
            Ok(Some(origin))
        }
        Some(_) => Err(invalid("window must be a window handle or null")),
    }
}

fn execute_agent_input_event(
    server: &mut WaylandServer,
    space: SpaceId,
    event: &afar_control::serde_json::Map<String, Value>,
    time: InputTime,
    allow_batch: bool,
) -> Result<(bool, Option<usize>), Failure> {
    use smithay::{
        backend::input::{AxisSource, ButtonState, KeyState},
        input::keyboard::Keycode,
    };
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    let kind = event
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("event.type must be a string"))?;
    let (applied, completed) = match kind {
        "pointer_motion" => {
            for key in event.keys() {
                if !matches!(key.as_str(), "type" | "x" | "y" | "window") {
                    return Err(invalid("Unknown field in pointer_motion"));
                }
            }
            let x = event
                .get("x")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| invalid("x must be finite"))?;
            let y = event
                .get("y")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| invalid("y must be finite"))?;
            let origin = resolve_agent_window_origin(server, space, event)?.unwrap_or_default();
            (
                server.agent_space_pointer_motion(space, (origin.x + x, origin.y + y).into(), time),
                None,
            )
        }
        "pointer_button" => {
            if event.len() != 3 {
                return Err(invalid("pointer_button expects type, button, and state"));
            }
            let button = event
                .get("button")
                .ok_or_else(|| invalid("button is required"))
                .and_then(parse_pointer_button)?;
            let state = match event.get("state").and_then(Value::as_str) {
                Some("pressed") => ButtonState::Pressed,
                Some("released") => ButtonState::Released,
                _ => return Err(invalid("state must be pressed or released")),
            };
            (
                server.agent_space_pointer_button(space, button, state, time),
                None,
            )
        }
        "pointer_click" => {
            for key in event.keys() {
                if !matches!(key.as_str(), "type" | "x" | "y" | "button" | "count" | "window") {
                    return Err(invalid("Unknown field in pointer_click"));
                }
            }
            let x = event
                .get("x")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| invalid("x must be finite"))?;
            let y = event
                .get("y")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .ok_or_else(|| invalid("y must be finite"))?;
            let button = match event.get("button") {
                None => 0x110,
                Some(v) => parse_pointer_button(v)?,
            };
            let count = match event.get("count") {
                None => 1,
                Some(v) => v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|c| (1..=3).contains(c))
                    .ok_or_else(|| invalid("count must be in 1..=3"))?,
            };
            let origin = resolve_agent_window_origin(server, space, event)?.unwrap_or_default();
            let mut applied =
                server.agent_space_pointer_motion(space, (origin.x + x, origin.y + y).into(), time);
            for click in 0..count {
                let click_time = InputTime::from_micros(
                    time.micros().saturating_add(u64::from(click) * 10_000),
                );
                applied &= server.agent_space_pointer_button(
                    space,
                    button,
                    ButtonState::Pressed,
                    click_time,
                );
                applied &= server.agent_space_pointer_button(
                    space,
                    button,
                    ButtonState::Released,
                    click_time,
                );
            }
            (applied, None)
        }
        "pointer_drag" => {
            for key in event.keys() {
                if !matches!(
                    key.as_str(),
                    "type" | "from_x" | "from_y" | "to_x" | "to_y" | "button" | "steps" | "window"
                ) {
                    return Err(invalid("Unknown field in pointer_drag"));
                }
            }
            let finite = |key: &str| {
                event
                    .get(key)
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| invalid(&format!("{key} must be finite")))
            };
            let from_x = finite("from_x")?;
            let from_y = finite("from_y")?;
            let to_x = finite("to_x")?;
            let to_y = finite("to_y")?;
            let button = match event.get("button") {
                None => 0x110,
                Some(v) => parse_pointer_button(v)?,
            };
            let steps = match event.get("steps") {
                None => 8,
                Some(v) => v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|s| (1..=64).contains(s))
                    .ok_or_else(|| invalid("steps must be in 1..=64"))?,
            };
            let origin = resolve_agent_window_origin(server, space, event)?.unwrap_or_default();
            (
                server.agent_space_pointer_drag(
                    space,
                    (origin.x + from_x, origin.y + from_y).into(),
                    (origin.x + to_x, origin.y + to_y).into(),
                    button,
                    steps,
                    time,
                ),
                None,
            )
        }
        "key" => {
            if event.len() != 3 {
                return Err(invalid("key expects type, keycode, and state"));
            }
            let keycode = event
                .get("keycode")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .and_then(|v| v.checked_add(8))
                .ok_or_else(|| invalid("Invalid evdev keycode"))?;
            let state = match event.get("state").and_then(Value::as_str) {
                Some("pressed") => KeyState::Pressed,
                Some("released") => KeyState::Released,
                _ => return Err(invalid("state must be pressed or released")),
            };
            (
                server.agent_space_keyboard_key(space, Keycode::new(keycode), state, time),
                None,
            )
        }
        "focus_window" => {
            if event.len() != 2 {
                return Err(invalid("focus_window expects type and window"));
            }
            let target = match event.get("window") {
                Some(Value::Null) => None,
                Some(Value::String(id_str)) => {
                    let mapping = parse_window_handle(id_str)
                        .ok_or_else(|| invalid("Invalid window handle"))?;
                    let id = server
                        .mapped_windows()
                        .find(|w| w.space() == space && w.mapping_order() == Some(mapping))
                        .map(|w| w.id().clone())
                        .ok_or_else(|| Failure::new("not_found", "Window not found in space"))?;
                    Some(id)
                }
                _ => return Err(invalid("window must be a handle or null")),
            };
            (server.agent_space_focus_window(space, target.as_ref()), None)
        }
        "text" => {
            if event.len() != 2 {
                return Err(invalid("text expects type and text"));
            }
            let text = event
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
                .ok_or_else(|| {
                    invalid("text must be a non-empty string (<= 4096 bytes) without NUL")
                })?;
            let applied = match server.agent_space_commit_text(space, text, time) {
                Ok(applied) => applied,
                Err(afar_core::wayland::OperationError::BlockedTarget) => {
                    return Err(Failure::new(
                        "no_focused_window",
                        "Agent space has no focused window",
                    ));
                }
                Err(afar_core::wayland::OperationError::Unsupported) => {
                    return Err(Failure::new(
                        "unsupported_operation",
                        "Text contains characters requiring an active text-input-v3 target",
                    ));
                }
                Err(afar_core::wayland::OperationError::Locked) => {
                    return Err(Failure::new("locked", "Session is locked"));
                }
                Err(afar_core::wayland::OperationError::Inactive) => {
                    return Err(Failure::new("inactive", "Input is inactive"));
                }
                Err(afar_core::wayland::OperationError::StaleTarget) => {
                    return Err(Failure::new("not_found", "Agent space not found"));
                }
                Err(
                    error @ (afar_core::wayland::OperationError::NoOutput
                    | afar_core::wayland::OperationError::Busy
                    | afar_core::wayland::OperationError::Failed),
                ) => {
                    return Err(Failure::new("internal_error", error.to_string()));
                }
            };
            (applied, None)
        }
        "key_combo" => {
            if event.len() != 2 {
                return Err(invalid("key_combo expects type and keys"));
            }
            let raw_keys = event
                .get("keys")
                .and_then(Value::as_array)
                .filter(|keys| !keys.is_empty() && keys.len() <= 8)
                .ok_or_else(|| invalid("keys must be an array of 1 to 8 key names"))?;
            let mut codes = Vec::with_capacity(raw_keys.len());
            for entry in raw_keys {
                let name = entry
                    .as_str()
                    .ok_or_else(|| invalid("keys entries must be strings"))?;
                let code = parse_named_evdev_key(name)?;
                if codes.contains(&code) {
                    return Err(invalid("keys must not contain duplicate entries"));
                }
                codes.push(code);
            }
            (server.agent_space_key_combo(space, &codes, time), None)
        }
        "pointer_scroll" => {
            for key in event.keys() {
                if !matches!(
                    key.as_str(),
                    "type" | "x" | "y" | "dx" | "dy" | "source" | "window"
                ) {
                    return Err(invalid("Unknown field in pointer_scroll"));
                }
            }
            let origin = resolve_agent_window_origin(server, space, event)?;
            let pos = match (event.get("x"), event.get("y")) {
                (None, None) => {
                    if origin.is_some() {
                        return Err(invalid(
                            "x and y are required when window is specified in pointer_scroll",
                        ));
                    }
                    None
                }
                (Some(vx), Some(vy)) => {
                    let x = vx
                        .as_f64()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| invalid("x must be finite"))?;
                    let y = vy
                        .as_f64()
                        .filter(|v| v.is_finite())
                        .ok_or_else(|| invalid("y must be finite"))?;
                    let base = origin.unwrap_or_default();
                    Some((base.x + x, base.y + y).into())
                }
                _ => return Err(invalid("x and y must both be present or both omitted")),
            };
            let dx = match event.get("dx") {
                None => 0.0,
                Some(v) => v
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| invalid("dx must be finite"))?,
            };
            let dy = match event.get("dy") {
                None => 0.0,
                Some(v) => v
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| invalid("dy must be finite"))?,
            };
            if dx == 0.0 && dy == 0.0 {
                return Err(invalid("At least one of dx or dy must be non-zero"));
            }
            let source = match event.get("source") {
                None => AxisSource::Wheel,
                Some(v) => match v.as_str() {
                    Some("wheel") => AxisSource::Wheel,
                    Some("finger") => AxisSource::Finger,
                    Some("continuous") => AxisSource::Continuous,
                    _ => return Err(invalid("source must be wheel, finger, or continuous")),
                },
            };
            (
                server.agent_space_pointer_scroll(space, pos, dx, dy, source, time),
                None,
            )
        }
        "batch" => {
            if !allow_batch {
                return Err(invalid("Nested batch events are not supported"));
            }
            for key in event.keys() {
                if !matches!(key.as_str(), "type" | "events" | "stop_on_error") {
                    return Err(invalid("Unknown field in batch"));
                }
            }
            let stop_on_error = match event.get("stop_on_error") {
                None => true,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("stop_on_error must be boolean"))?,
            };
            let raw_events = event
                .get("events")
                .and_then(Value::as_array)
                .filter(|events| !events.is_empty() && events.len() <= 32)
                .ok_or_else(|| invalid("events must be an array of 1 to 32 event objects"))?;
            let mut sub_events = Vec::with_capacity(raw_events.len());
            for entry in raw_events {
                let obj = entry
                    .as_object()
                    .ok_or_else(|| invalid("batch event entries must be objects"))?;
                if obj.get("type").and_then(Value::as_str) == Some("batch") {
                    return Err(invalid("Nested batch events are not supported"));
                }
                sub_events.push(obj);
            }
            let mut completed = 0usize;
            let mut all_applied = true;
            for (idx, sub_event) in sub_events.into_iter().enumerate() {
                let step_time =
                    InputTime::from_micros(time.micros().saturating_add(idx as u64 * 1_000));
                match execute_agent_input_event(server, space, sub_event, step_time, false) {
                    Ok((sub_applied, _)) => {
                        completed += 1;
                        all_applied &= sub_applied;
                    }
                    Err(error) => {
                        if stop_on_error {
                            return Err(error);
                        }
                        all_applied = false;
                    }
                }
            }
            (completed > 0 && all_applied, Some(completed))
        }
        _ => return Err(invalid("Unknown agent.input event.type")),
    };
    Ok((applied, completed))
}

fn agent_input(server: &mut WaylandServer, request: &Request) -> Reply {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    if request.params.len() != 2 {
        return Err(invalid("Expected only space and event"));
    }
    let space = parse_agent_space_param(server, request)?;
    if server.agent_space_input_blocked(space) {
        return Err(Failure::new(
            "takeover_active",
            "Human exclusive takeover is active on this agent space",
        ));
    }
    let event = request
        .params
        .get("event")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("event must be an object"))?;
    let (applied, completed) =
        execute_agent_input_event(server, space, event, InputTime::now(), true)?;
    let focused_window = server
        .agent_space_keyboard_focus(space)
        .and_then(|id| server.window(id))
        .filter(|window| window.is_mapped())
        .map(handle);
    let mut reply = json!({
        "applied": applied,
        "focused_window": focused_window,
    });
    if let Some(count) = completed {
        reply
            .as_object_mut()
            .unwrap()
            .insert("completed".into(), json!(count));
    }
    Ok(reply)
}

fn parse_named_evdev_key(raw: &str) -> Result<u32, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid("Key name must not be empty"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(code_str) = lower.strip_prefix("evdev:") {
        let code: u32 = code_str
            .parse()
            .map_err(|_| invalid("Invalid evdev:<u32> key code"))?;
        code.checked_add(8)
            .ok_or_else(|| invalid("evdev key code overflows XKB offset"))?;
        return Ok(code);
    }
    const LETTERS: [u32; 26] = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17,
        45, 21, 44,
    ];
    let code = match lower.as_str() {
        "ctrl" | "control" | "lctrl" | "leftctrl" | "control_l" => 29,
        "rctrl" | "rightctrl" | "control_r" => 97,
        "shift" | "lshift" | "leftshift" | "shift_l" => 42,
        "rshift" | "rightshift" | "shift_r" => 54,
        "alt" | "lalt" | "leftalt" | "alt_l" => 56,
        "ralt" | "rightalt" | "alt_r" | "altgr" => 100,
        "super" | "meta" | "lsuper" | "leftsuper" | "super_l" => 125,
        "rsuper" | "rightsuper" | "super_r" => 126,
        "esc" | "escape" => 1,
        "enter" | "return" => 28,
        "tab" => 15,
        "space" => 57,
        "backspace" => 14,
        "delete" | "del" => 111,
        "insert" | "ins" => 110,
        "home" => 102,
        "end" => 107,
        "pageup" | "page_up" | "pgup" => 104,
        "pagedown" | "page_down" | "pgdn" => 109,
        "up" => 103,
        "down" => 108,
        "left" => 105,
        "right" => 106,
        "capslock" | "caps_lock" => 58,
        "printscreen" | "print_screen" | "sysrq" => 99,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "-" | "minus" => 12,
        "=" | "equal" => 13,
        "[" | "leftbrace" => 26,
        "]" | "rightbrace" => 27,
        ";" | "semicolon" => 39,
        "'" | "apostrophe" => 40,
        "`" | "grave" => 41,
        "\\" | "backslash" => 43,
        "," | "comma" => 51,
        "." | "dot" | "period" => 52,
        "/" | "slash" => 53,
        s if s.len() == 1 => match s.as_bytes()[0] {
            b @ b'a'..=b'z' => LETTERS[(b - b'a') as usize],
            b @ b'1'..=b'9' => u32::from(b - b'1') + 2,
            b'0' => 11,
            _ => return Err(invalid("Unknown key name in key_combo")),
        },
        _ => return Err(invalid("Unknown key name in key_combo")),
    };
    Ok(code)
}

fn agent_screenshot_params(
    server: &WaylandServer,
    request: &Request,
) -> Result<AgentScreenshotRequest, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(
            key.as_str(),
            "space" | "path" | "advance_frame" | "window" | "region"
        ) {
            return Err(invalid("Unknown parameter for agent.screenshot"));
        }
    }
    let space = parse_agent_space_param(server, request)?;
    let path_str = request
        .params
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| invalid("path must be a nonempty absolute path"))?;
    let advance_frame = match request.params.get("advance_frame") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid("advance_frame must be boolean"))?,
    };
    let clip = match (request.params.get("window"), request.params.get("region")) {
        (Some(_), Some(_)) => return Err(invalid("window and region are mutually exclusive")),
        (Some(window_val), None) => {
            let window_str = window_val
                .as_str()
                .ok_or_else(|| invalid("window must be a window handle"))?;
            let mapping =
                parse_window_handle(window_str).ok_or_else(|| invalid("Invalid window handle"))?;
            let id = server
                .mapped_windows()
                .find(|w| w.space() == space && w.mapping_order() == Some(mapping))
                .map(|w| w.id().clone())
                .ok_or_else(|| Failure::new("not_found", "Window not found in space"))?;
            AgentScreenshotClip::Window(id)
        }
        (None, Some(region_val)) => {
            let region = region_val
                .as_object()
                .ok_or_else(|| invalid("region must be an object"))?;
            for key in region.keys() {
                if !matches!(key.as_str(), "x" | "y" | "width" | "height") {
                    return Err(invalid("Unknown field in agent.screenshot region"));
                }
            }
            let int = |key: &str| {
                region
                    .get(key)
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| invalid(&format!("region.{key} must be an integer")))
            };
            let x = int("x")?;
            let y = int("y")?;
            let width = int("width")?;
            let height = int("height")?;
            if !(1..=7680).contains(&width) || !(1..=7680).contains(&height) {
                return Err(invalid("region width and height must be in 1..=7680"));
            }
            AgentScreenshotClip::Region(smithay::utils::Rectangle::new(
                (x, y).into(),
                (width, height).into(),
            ))
        }
        (None, None) => AgentScreenshotClip::Full,
    };
    Ok(AgentScreenshotRequest {
        space,
        path: PathBuf::from(path_str),
        advance_frame,
        clip,
    })
}

fn agent_wait_params(server: &WaylandServer, request: &Request) -> Result<AgentWaitRequest, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(
            key.as_str(),
            "space" | "condition" | "window" | "app_id" | "title" | "timeout_ms"
        ) {
            return Err(invalid("Unknown parameter for agent.wait"));
        }
    }
    let space = parse_agent_space_param(server, request)?;
    let condition_name = request
        .params
        .get("condition")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("condition must be a string"))?;
    let timeout_ms = match request.params.get("timeout_ms") {
        None => 5000,
        Some(v) => v
            .as_u64()
            .filter(|&ms| (1..=30_000).contains(&ms))
            .ok_or_else(|| invalid("timeout_ms must be in 1..=30000"))?,
    };
    let window = match request.params.get("window") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(
            parse_window_handle(raw).ok_or_else(|| invalid("Invalid window handle"))?,
        ),
        Some(_) => return Err(invalid("window must be a window handle or null")),
    };
    let app_id = match request.params.get("app_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 256 && !s.contains('\0') => {
            Some(s.clone())
        }
        Some(_) => return Err(invalid("app_id must be a non-empty string (<= 256 bytes) without NUL")),
    };
    let title = match request.params.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 512 && !s.contains('\0') => {
            Some(s.clone())
        }
        Some(_) => return Err(invalid("title must be a non-empty string (<= 512 bytes) without NUL")),
    };
    let condition = match condition_name {
        "window_mapped" => AgentWaitCondition::WindowMapped {
            window,
            app_id,
            title,
        },
        "window_closed" => AgentWaitCondition::WindowClosed {
            window,
            app_id,
            title,
        },
        "window_title" => {
            let Some(title) = title else {
                return Err(invalid("title is required when condition is window_title"));
            };
            AgentWaitCondition::WindowTitle {
                window,
                app_id,
                title,
            }
        }
        "frame_commit" => {
            if window.is_some() || app_id.is_some() || title.is_some() {
                return Err(invalid(
                    "window, app_id, and title cannot be used with frame_commit",
                ));
            }
            let before_generation = server.agent_space_commit_generation(space).unwrap_or(0);
            AgentWaitCondition::FrameCommit { before_generation }
        }
        _ => {
            return Err(invalid(
                "condition must be window_mapped, window_closed, window_title, or frame_commit",
            ));
        }
    };
    Ok(AgentWaitRequest {
        space,
        condition,
        timeout: Duration::from_millis(timeout_ms),
    })
}

pub(crate) fn agent_screenshot_reply(
    space: SpaceId,
    path: &Path,
    result: io::Result<AgentScreenshot>,
) -> Reply {
    let shot = result.map_err(|error| {
        let code = match error.kind() {
            io::ErrorKind::NotFound => "not_found",
            io::ErrorKind::PermissionDenied => "locked",
            io::ErrorKind::InvalidInput => "invalid_params",
            _ => "internal_error",
        };
        Failure::new(code, format!("Screenshot failed: {error}"))
    })?;
    Ok(json!({
        "space": space_handle(space),
        "path": path.to_string_lossy(),
        "width": shot.width,
        "height": shot.height,
        "bytes": shot.bytes,
    }))
}

fn parse_clipboard_mime(value: Option<&Value>) -> Result<Option<&str>, Failure> {
    match value {
        None => Ok(None),
        Some(raw) => raw
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && !s.contains('\0')
                    && !s.bytes().any(|b| b.is_ascii_whitespace())
            })
            .map(Some)
            .ok_or_else(|| {
                Failure::new(
                    "invalid_params",
                    "mime must be a non-empty MIME string (<= 128 bytes) without whitespace or NUL",
                )
            }),
    }
}

fn map_agent_operation_error(error: OperationError) -> Failure {
    match error {
        OperationError::Locked => Failure::new("locked", "Session is locked"),
        OperationError::Inactive => Failure::new("inactive", "Input is inactive"),
        OperationError::StaleTarget => Failure::new("not_found", "Agent space not found"),
        OperationError::BlockedTarget => Failure::new("blocked_target", error.to_string()),
        OperationError::Unsupported => Failure::new("unsupported_operation", error.to_string()),
        OperationError::NoOutput | OperationError::Busy | OperationError::Failed => {
            Failure::new("internal_error", error.to_string())
        }
    }
}

fn agent_clipboard_set(server: &mut WaylandServer, request: &Request) -> Reply {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(key.as_str(), "space" | "text" | "mime") {
            return Err(invalid("Unknown parameter for agent.clipboard.set"));
        }
    }
    let space = parse_agent_space_param(server, request)?;
    if server.agent_space_input_blocked(space) {
        return Err(Failure::new(
            "takeover_active",
            "Human exclusive takeover is active on this agent space",
        ));
    }
    let text = request
        .params
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| s.len() <= MAX_AGENT_CLIPBOARD_SET_BYTES && !s.contains('\0'))
        .ok_or_else(|| {
            invalid("text must be a UTF-8 string (<= 49152 bytes) without NUL")
        })?;
    let mime = parse_clipboard_mime(request.params.get("mime"))?
        .unwrap_or("text/plain;charset=utf-8");
    let bytes = server
        .agent_space_set_clipboard(space, mime, text.as_bytes().to_vec())
        .map_err(map_agent_operation_error)?;
    Ok(json!({
        "space": space_handle(space),
        "mime": mime,
        "bytes": bytes,
    }))
}

fn agent_clipboard_get(
    server: &mut WaylandServer,
    request: &Request,
) -> Result<Result<Value, AgentClipboardReadRequest>, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(key.as_str(), "space" | "mime") {
            return Err(invalid("Unknown parameter for agent.clipboard.get"));
        }
    }
    let space = parse_agent_space_param(server, request)?;
    let mime = parse_clipboard_mime(request.params.get("mime"))?;
    match server
        .agent_space_read_clipboard(space, mime)
        .map_err(map_agent_operation_error)?
    {
        AgentClipboardRead::Empty { available_mimes } => Ok(Ok(json!({
            "space": space_handle(space),
            "mime": Value::Null,
            "text": Value::Null,
            "available_mimes": available_mimes,
        }))),
        AgentClipboardRead::Immediate {
            mime,
            bytes,
            available_mimes,
        } => {
            if bytes.len() > MAX_AGENT_CLIPBOARD_GET_BYTES {
                return Err(Failure::new(
                    "resource_limit",
                    "Clipboard selection exceeds 256 KiB read limit",
                ));
            }
            let text = String::from_utf8(bytes).map_err(|_| {
                Failure::new(
                    "unsupported_operation",
                    "Clipboard selection is not valid UTF-8",
                )
            })?;
            Ok(Ok(json!({
                "space": space_handle(space),
                "mime": mime,
                "text": text,
                "available_mimes": available_mimes,
            })))
        }
        AgentClipboardRead::Pending {
            mime,
            read_fd,
            available_mimes,
        } => Ok(Err(AgentClipboardReadRequest {
            space,
            mime,
            read_fd,
            available_mimes,
        })),
    }
}

fn agent_window(server: &mut WaylandServer, request: &Request) -> Reply {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    let space = parse_agent_space_param(server, request)?;
    if server.session_locked() {
        return Err(Failure::new("locked", "Session is locked"));
    }
    if server.agent_space_input_blocked(space) {
        return Err(Failure::new(
            "takeover_active",
            "Human exclusive takeover is active on this agent space",
        ));
    }
    let window_str = request
        .params
        .get("window")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("window handle is required"))?;
    let mapping = parse_window_handle(window_str).ok_or_else(|| invalid("Invalid window handle"))?;
    let id = server
        .mapped_windows()
        .find(|w| w.space() == space && w.mapping_order() == Some(mapping))
        .map(|w| w.id().clone())
        .ok_or_else(|| Failure::new("not_found", "Window not found in space"))?;
    let action_name = request
        .params
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("action is required"))?;
    let action = match action_name {
        "close" => {
            if request.params.len() != 3 {
                return Err(invalid("close expects only space, window, and action"));
            }
            AgentWindowAction::Close
        }
        "move" => {
            for key in request.params.keys() {
                if !matches!(key.as_str(), "space" | "window" | "action" | "x" | "y") {
                    return Err(invalid("Unknown parameter for agent.window move"));
                }
            }
            let x = request
                .params
                .get("x")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| invalid("x must be an integer"))?;
            let y = request
                .params
                .get("y")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| invalid("y must be an integer"))?;
            AgentWindowAction::Move((x, y).into())
        }
        "resize" => {
            for key in request.params.keys() {
                if !matches!(key.as_str(), "space" | "window" | "action" | "width" | "height") {
                    return Err(invalid("Unknown parameter for agent.window resize"));
                }
            }
            let width = request
                .params
                .get("width")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .filter(|w| (1..=7680).contains(w))
                .ok_or_else(|| invalid("width must be in 1..=7680"))?;
            let height = request
                .params
                .get("height")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .filter(|h| (1..=7680).contains(h))
                .ok_or_else(|| invalid("height must be in 1..=7680"))?;
            AgentWindowAction::Resize((width, height).into())
        }
        "set_mode" => {
            for key in request.params.keys() {
                if !matches!(key.as_str(), "space" | "window" | "action" | "mode") {
                    return Err(invalid("Unknown parameter for agent.window set_mode"));
                }
            }
            let mode = match request.params.get("mode").and_then(Value::as_str) {
                Some("normal") => WindowMode::Normal,
                Some("maximized") => WindowMode::Maximized,
                Some("fullscreen") => WindowMode::Fullscreen,
                _ => return Err(invalid("mode must be normal, maximized, or fullscreen")),
            };
            AgentWindowAction::SetMode(mode)
        }
        _ => return Err(invalid("action must be close, move, resize, or set_mode")),
    };
    let applied = server
        .agent_space_window_action(space, &id, action)
        .map_err(map_agent_operation_error)?;
    Ok(json!({
        "space": space_handle(space),
        "window": window_str,
        "applied": applied,
    }))
}

fn agent_resize(server: &mut WaylandServer, request: &Request) -> Reply {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(
            key.as_str(),
            "space" | "width" | "height" | "scale" | "refresh_millihertz"
        ) {
            return Err(invalid("Unknown parameter for agent.resize"));
        }
    }
    let space = parse_agent_space_param(server, request)?;
    let width = request
        .params
        .get("width")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|w| (64..=7680).contains(w))
        .ok_or_else(|| invalid("width must be in 64..=7680"))?;
    let height = request
        .params
        .get("height")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|h| (64..=7680).contains(h))
        .ok_or_else(|| invalid("height must be in 64..=7680"))?;
    let scale = match request.params.get("scale") {
        None => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|s| s.is_finite() && (0.5..=4.0).contains(s))
                .ok_or_else(|| invalid("scale must be in 0.5..=4.0"))?,
        ),
    };
    let refresh_millihertz = match request.params.get("refresh_millihertz") {
        None => None,
        Some(v) => Some(
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .filter(|r| {
                    (afar_core::wayland::MIN_AGENT_REFRESH_MILLIHERTZ
                        ..=afar_core::wayland::MAX_AGENT_REFRESH_MILLIHERTZ)
                        .contains(r)
                })
                .ok_or_else(|| {
                    invalid("refresh_millihertz must be an integer in 1000..=1000000")
                })?,
        ),
    };
    server
        .resize_agent_space(space, (width, height).into(), scale, refresh_millihertz)
        .map_err(map_agent_operation_error)?;
    let meta = server
        .agent_space_meta(space)
        .ok_or_else(|| Failure::new("not_found", "Agent space not found"))?;
    Ok(agent_space_record(&meta))
}

pub(crate) fn window_screenshot_params(
    server: &WaylandServer,
    request: &Request,
) -> Result<WindowScreenshotRequest, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(key.as_str(), "target" | "path") {
            return Err(invalid("Unknown parameter for window.screenshot"));
        }
    }
    let target = match request.params.get("target") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if raw == "focused" => None,
        Some(Value::String(raw)) => Some(
            parse_window_handle(raw)
                .ok_or_else(|| invalid("Target must be focused or a canonical window handle"))?,
        ),
        Some(_) => {
            return Err(invalid(
                "Target must be focused or a canonical window handle",
            ));
        }
    };
    let path = match request.params.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw))
            if !raw.is_empty() && !raw.contains('\0') && Path::new(raw).is_absolute() =>
        {
            Some(PathBuf::from(raw))
        }
        Some(_) => return Err(invalid("path must be a nonempty absolute path")),
    };
    if server.session_locked() {
        return Err(Failure::new("locked", "Session is locked"));
    }
    let window = if let Some(mapping) = target {
        server
            .mapped_windows()
            .find(|window| window.mapping_order() == Some(mapping))
            .ok_or_else(|| Failure::new("stale_target", "Window handle is no longer mapped"))?
    } else {
        let id = server.keyboard_focus().ok_or_else(|| {
            Failure::new("no_focused_window", "No managed window has keyboard focus")
        })?;
        server
            .window(id)
            .filter(|window| window.is_mapped())
            .ok_or_else(|| Failure::new("stale_target", "Focused window is no longer mapped"))?
    };
    if window.is_minimized()
        || window
            .geometry()
            .is_none_or(|geo| geo.size.w <= 0 || geo.size.h <= 0)
    {
        return Err(Failure::new(
            "blocked_target",
            "Window cannot be captured in its current state",
        ));
    }
    Ok(WindowScreenshotRequest {
        window: window.id().clone(),
        handle: handle(window),
        path,
    })
}

pub(crate) fn window_screenshot_reply(
    handle: &str,
    result: io::Result<crate::screenshot::SavedScreenshot>,
) -> Reply {
    let saved = result.map_err(|error| {
        let code = match error.kind() {
            io::ErrorKind::NotFound => "stale_target",
            io::ErrorKind::PermissionDenied => "locked",
            io::ErrorKind::InvalidInput => "invalid_params",
            _ => "internal_error",
        };
        Failure::new(code, format!("Window screenshot failed: {error}"))
    })?;
    Ok(json!({
        "window": handle,
        "path": saved.path.to_string_lossy(),
        "width": saved.width,
        "height": saved.height,
        "bytes": saved.bytes,
    }))
}

fn parse_agent_view_viewport(
    raw: &afar_control::serde_json::Map<String, Value>,
) -> Result<afar_core::wayland::AgentViewViewport, Failure> {
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in raw.keys() {
        if !matches!(
            key.as_str(),
            "x" | "y" | "width" | "height" | "output" | "radius"
        ) {
            return Err(invalid("Unknown field in agent.view viewport"));
        }
    }
    let num = |key: &str| -> Result<f64, Failure> {
        let v = raw
            .get(key)
            .and_then(Value::as_f64)
            .ok_or_else(|| invalid(&format!("viewport.{key} must be a finite number")))?;
        if !v.is_finite() {
            return Err(invalid(&format!("viewport.{key} must be finite")));
        }
        Ok(v)
    };
    let x = num("x")?;
    let y = num("y")?;
    let width = num("width")?;
    let height = num("height")?;
    if width < 64.0 || height < 64.0 {
        return Err(invalid("viewport width and height must be >= 64"));
    }
    let output = match raw.get("output") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.is_empty() && !name.contains('\0') => {
            Some(name.clone())
        }
        Some(_) => return Err(invalid("viewport.output must be a non-empty string or null")),
    };
    let radius = match raw.get("radius") {
        None => 0,
        Some(v) => {
            let r = v
                .as_i64()
                .ok_or_else(|| invalid("viewport.radius must be an integer"))?;
            if !(0..=32).contains(&r) {
                return Err(invalid("viewport.radius must be in 0..=32"));
            }
            r as i32
        }
    };
    Ok(afar_core::wayland::AgentViewViewport {
        x,
        y,
        width,
        height,
        output,
        radius,
    })
}

fn agent_view(server: &mut WaylandServer, connection: u64, request: &Request) -> Reply {
    use afar_core::wayland::{AgentViewMode, AgentViewOptions};
    let invalid = |msg: &str| Failure::new("invalid_params", msg);
    for key in request.params.keys() {
        if !matches!(
            key.as_str(),
            "space" | "mode" | "exclusive" | "viewport" | "chrome" | "host_window"
        ) {
            return Err(invalid("Unknown parameter for agent.view"));
        }
    }
    let mode = match request.params.get("mode").and_then(Value::as_str) {
        Some("detached") => AgentViewMode::Detached,
        Some("preview") => AgentViewMode::Preview,
        Some("observe") => AgentViewMode::Observe,
        Some("takeover") => AgentViewMode::Takeover,
        _ => return Err(invalid("mode must be detached, preview, observe, or takeover")),
    };
    let space = match request.params.get("space") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(resolve_agent_space(server, raw)?),
        Some(_) => return Err(invalid("space must be a handle or null")),
    };
    if mode != AgentViewMode::Detached && space.is_none() {
        return Err(invalid("space is required for non-detached modes"));
    }
    let exclusive = match request.params.get("exclusive") {
        None => true,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid("exclusive must be a boolean"))?,
    };
    let chrome = match request.params.get("chrome") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| invalid("chrome must be a boolean"))?,
        ),
    };
    let viewport = match request.params.get("viewport") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(parse_agent_view_viewport(map)?),
        Some(_) => return Err(invalid("viewport must be an object or null")),
    };
    let host_window = match request.params.get("host_window") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let mapping =
                parse_window_handle(raw).ok_or_else(|| invalid("Invalid host_window handle"))?;
            let id = server
                .mapped_windows()
                .find(|w| !server.is_agent_space(w.space()) && w.mapping_order() == Some(mapping))
                .map(|w| w.id().clone())
                .ok_or_else(|| Failure::new("not_found", "Host window not found"))?;
            Some(id)
        }
        Some(_) => return Err(invalid("host_window must be a window handle string or null")),
    };
    if host_window.is_some() && viewport.as_ref().is_some_and(|vp| vp.output.is_some()) {
        return Err(invalid(
            "viewport.output cannot be combined with host_window",
        ));
    }
    if mode == AgentViewMode::Detached
        && (viewport.is_some() || host_window.is_some() || chrome.is_some())
    {
        return Err(invalid(
            "viewport, host_window, and chrome cannot be set when detaching",
        ));
    }
    let hosted_by_client = viewport.is_some() || host_window.is_some() || chrome == Some(false);
    let view = server
        .set_agent_view_options(AgentViewOptions {
            space,
            mode,
            exclusive,
            chrome,
            viewport,
            host_window,
            host_connection: hosted_by_client.then_some(connection),
        })
        .map_err(|error| {
            Failure::new(
                match error {
                    afar_core::wayland::OperationError::Locked => "locked",
                    afar_core::wayland::OperationError::StaleTarget => "not_found",
                    afar_core::wayland::OperationError::Unsupported => "invalid_params",
                    _ => "internal_error",
                },
                error.to_string(),
            )
        })?;
    Ok(match view {
        Some(view) => json!({
            "space": space_handle(view.space),
            "mode": agent_view_mode_str(view.mode),
            "exclusive": view.exclusive,
            "chrome": view.chrome,
            "viewport": view.viewport.as_ref().map(agent_viewport_record),
            "host_window": view.host_window.as_ref().and_then(|id| {
                server
                    .window(id)
                    .and_then(|w| w.mapping_order())
                    .map(|mapping| format!("w{mapping}"))
            }),
            "content_rect": server
                .agent_view_content_rect()
                .as_ref()
                .map(agent_view_rect_record),
        }),
        None => json!({
            "space": Value::Null,
            "mode": "detached",
            "exclusive": false,
            "chrome": true,
            "viewport": Value::Null,
            "host_window": Value::Null,
            "content_rect": Value::Null,
        }),
    })
}

#[cfg(test)]
mod gpu_tests {
    use super::*;
    use afar_core::backend::{GpuDeviceInfo, GpuKind, GpuMode};

    fn make_request(method: &str, params: Value) -> Request {
        Request {
            id: "1".into(),
            method: method.into(),
            params: params.as_object().unwrap().clone(),
        }
    }

    fn dual_gpu_state() -> crate::startup::GpuSessionState {
        let mut state = crate::startup::GpuSessionState::new(
            &crate::config::GpuConfig::default(),
            crate::startup::GpuOverride::default(),
        );
        state.active_mode = GpuMode::Hybrid;
        state.active_render_device = Some(PathBuf::from("/dev/dri/renderD128"));
        state.display_device = Some(PathBuf::from("/dev/dri/card1"));
        state.cross_gpu = false;
        state.devices = vec![
            GpuDeviceInfo {
                primary_node: PathBuf::from("/dev/dri/card0"),
                render_node: Some(PathBuf::from("/dev/dri/renderD129")),
                kind: GpuKind::Discrete,
                driver: Some("nvidia".into()),
                pci_id: Some("0000:01:00.0".into()),
                boot_vga: false,
                connected_displays: 0,
            },
            GpuDeviceInfo {
                primary_node: PathBuf::from("/dev/dri/card1"),
                render_node: Some(PathBuf::from("/dev/dri/renderD128")),
                kind: GpuKind::Integrated,
                driver: Some("amdgpu".into()),
                pci_id: Some("0000:c5:00.0".into()),
                boot_vga: true,
                connected_displays: 1,
            },
        ];
        state
    }

    #[test]
    fn gpu_get_and_set_mode_report_restart_required_persist_kdl_and_validate_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.kdl");
        std::fs::write(
            &config_path,
            r#"
            gpu {
                mode "hybrid"
                offload "blender" "steam"
            }
            "#,
        )
        .unwrap();
        let mut selection =
            crate::config::FileSelection::resolve(Some(config_path.clone())).unwrap();
        selection.watch = false;
        let settings = selection.load().unwrap().unwrap();
        let mut reload = ReloadSource::new(selection).unwrap();
        let mut server = WaylandServer::new().unwrap();
        let mut policy = DesktopPolicy::new(&mut server, settings).unwrap();
        let mut gpu_state = dual_gpu_state();

        // gpu.get reports current hybrid state cleanly.
        let initial = gpu_request(
            &make_request("gpu.get", json!({})),
            &server,
            &mut policy,
            &mut reload,
            &mut gpu_state,
        )
        .unwrap();
        assert_eq!(initial["configured_mode"], "hybrid");
        assert_eq!(initial["active_mode"], "hybrid");
        assert_eq!(initial["restart_required"], false);
        assert_eq!(initial["render_device"], "/dev/dri/renderD128");
        assert_eq!(initial["display_device"], "/dev/dri/card1");
        assert_eq!(initial["cross_gpu"], false);
        assert_eq!(initial["offload_apps"], json!(["blender", "steam"]));
        assert_eq!(initial["devices"].as_array().unwrap().len(), 2);

        // Switching hybrid -> integrated applies immediately without restart and persists KDL.
        let integrated = gpu_request(
            &make_request("gpu.set_mode", json!({"mode": "integrated", "persist": true})),
            &server,
            &mut policy,
            &mut reload,
            &mut gpu_state,
        )
        .unwrap();
        assert_eq!(integrated["configured_mode"], "integrated");
        assert_eq!(integrated["active_mode"], "integrated");
        assert_eq!(integrated["restart_required"], false);
        assert_eq!(integrated["offload_apps"], json!(["blender", "steam"]));
        let saved = std::fs::read_to_string(&config_path).unwrap();
        assert!(saved.contains("integrated") && saved.contains("blender"));

        // Switching integrated -> discrete marks restart_required while keeping active_mode intact.
        let discrete = gpu_request(
            &make_request("gpu.set_mode", json!({"mode": "discrete", "persist": true})),
            &server,
            &mut policy,
            &mut reload,
            &mut gpu_state,
        )
        .unwrap();
        assert_eq!(discrete["configured_mode"], "discrete");
        assert_eq!(discrete["active_mode"], "integrated");
        assert_eq!(discrete["restart_required"], true);

        // Switching back to hybrid clears restart_required immediately.
        let back = gpu_request(
            &make_request(
                "gpu.set_mode",
                json!({"mode": "hybrid", "persist": false, "render_device": null}),
            ),
            &server,
            &mut policy,
            &mut reload,
            &mut gpu_state,
        )
        .unwrap();
        assert_eq!(back["configured_mode"], "hybrid");
        assert_eq!(back["active_mode"], "hybrid");
        assert_eq!(back["restart_required"], false);

        // Validation errors reject bad parameters without mutating state.
        for bad in [
            make_request("gpu.get", json!({"extra": 1})),
            make_request("gpu.set_mode", json!({"mode": "turbo"})),
            make_request("gpu.set_mode", json!({"mode": "hybrid", "unknown": true})),
            make_request(
                "gpu.set_mode",
                json!({"mode": "hybrid", "render_device": "relative/path"}),
            ),
            make_request("gpu.set_mode", json!({"mode": "hybrid", "persist": "yes"})),
        ] {
            assert_eq!(
                gpu_request(&bad, &server, &mut policy, &mut reload, &mut gpu_state)
                    .unwrap_err()
                    .code,
                "invalid_params"
            );
        }
    }
}
