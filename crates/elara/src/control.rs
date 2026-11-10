use std::{
    io,
    path::{Path, PathBuf},
};

use calloop::{LoopHandle, RegistrationToken};
use elara_control::{
    ACTIONS, Backend, Endpoint, Failure, Hello, Invocation, Publisher, Reply, Request, Responder,
    Source, Value, json,
};
use elara_core::wayland::{OperationOutcome, WaylandServer, Window, WindowMode};

use crate::{config::reload::ReloadSource, policy::FloatingPolicy};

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
                let elara_control::Incoming {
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
}

pub(crate) struct Observations {
    revision: u64,
    initialized: bool,
    windows: std::collections::HashMap<elara_core::wayland::WindowId, (u64, Value)>,
    order: Vec<u64>,
    focused: Option<u64>,
    output: Value,
    active: bool,
    locked: bool,
    configuration: Value,
    configuration_key: Option<(u64, Option<(u64, bool)>)>,
    publisher: Publisher,
    candidate: Option<(u64, Option<u64>)>,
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
            output: Value::Null,
            active: false,
            locked: false,
            configuration: Value::Null,
            configuration_key: None,
            publisher,
            candidate: None,
            finished: Vec::new(),
        }
    }

    pub fn sync(
        &mut self,
        server: &mut WaylandServer,
        policy: &FloatingPolicy,
        reload: &ReloadSource,
    ) -> io::Result<()> {
        server.observe_desktop(|server, changes| {
            let emit = self.publisher.has_subscribers();
            let mut events = Vec::new();
            let mut changed = false;
            let mut order_changed = changes.order;
            for (id, kind) in &changes.windows {
                if let Some(window) = server.window(id).filter(|window| window.is_mapped()) {
                    let mapping = window.mapping_order().unwrap();
                    if let Some((old_mapping, record)) = self.windows.get_mut(id) {
                        if *old_mapping != mapping {
                            order_changed = true;
                            if emit { events.push(json!({"type":"window.remove","id":format!("w{old_mapping}")})); }
                        }
                        let mut record_changed = false;
                        if *kind == elara_core::wayland::WindowChange::Full || *old_mapping != mapping {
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
                let mut unplaced: Vec<_> = server.windows().filter(|window| window.is_mapped() && window.location().is_none()).collect();
                unplaced.sort_unstable_by_key(|window| window.mapping_order());
                let order: Vec<_> = unplaced.into_iter().chain(server.stacked_windows().rev()).map(|window| window.mapping_order().unwrap()).collect();
                if self.order != order {
                    changed = true;
                    self.order = order;
                    if emit { events.push(json!({"type":"order.changed","windows":self.order.iter().map(|mapping|format!("w{mapping}")).collect::<Vec<_>>()})); }
                }
            }
            if changes.output {
                let output = server.output_configuration().map(|output| json!({
                    "name":server.output_name().expect("configured output has an identity"),
                    "x":output.location.x,"y":output.location.y,"pixel_width":output.size.w,"pixel_height":output.size.h,"scale":output.scale
                })).unwrap_or(Value::Null);
                if self.output != output {
                    changed = true;
                    self.output = output;
                    if emit { events.push(json!({"type":"output.changed","output":self.output})); }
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
        })
    }

    pub fn configuration_requested(&mut self, candidate: u64, policy: &FloatingPolicy) {
        self.finish_deferred_configuration(policy);
        if let Some((old, _)) = self.candidate {
            self.configuration_finished(old, "superseded", Value::Null);
        }
        self.candidate = Some((candidate, None));
    }

    pub fn configuration_event(
        &mut self,
        event: crate::config::reload::Event,
        server: &mut WaylandServer,
        policy: &mut FloatingPolicy,
    ) -> io::Result<()> {
        use crate::config::reload::Event;
        match event {
            Event::Requested(candidate) => {
                self.configuration_requested(candidate, policy);
                policy.discard_pending_configuration();
            }
            Event::Prepared(candidate, Ok(Some(settings))) => {
                let applied = policy.offer_configuration(server, settings)?;
                if policy.configuration_deferred() {
                    self.candidate = Some((candidate, Some(policy.configuration_revision())));
                } else {
                    self.configuration_finished(
                        candidate,
                        if applied { "applied" } else { "unchanged" },
                        Value::Null,
                    );
                }
            }
            Event::Prepared(candidate, Ok(None)) => {
                self.configuration_finished(candidate, "unchanged", Value::Null)
            }
            Event::Prepared(candidate, Err(error)) => {
                log::warn!("Configuration reload rejected: {error}");
                self.configuration_finished(
                    candidate,
                    "rejected",
                    json!(invalid_configuration(error)),
                );
            }
            Event::WatchFailed(error) => log::warn!(
                "Automatic configuration watching stopped: {error}; SIGHUP still requests reload"
            ),
            Event::WorkerStopped(error) => return Err(error),
        }
        Ok(())
    }

    fn finish_deferred_configuration(&mut self, policy: &FloatingPolicy) {
        if let Some((candidate, Some(before))) = self.candidate
            && !policy.configuration_deferred()
        {
            self.configuration_finished(
                candidate,
                if policy.configuration_revision() != before {
                    "applied"
                } else {
                    "unchanged"
                },
                Value::Null,
            );
        }
    }

    pub fn configuration_finished(&mut self, candidate: u64, outcome: &str, error: Value) {
        self.finished.push(json!({"type":"configuration.finished","candidate":candidate.to_string(),"outcome":outcome,"error":error}));
        self.candidate = None;
    }

    pub fn begin(
        &mut self,
        request: Request,
        server: &mut WaylandServer,
        policy: &mut FloatingPolicy,
        reload: &ReloadSource,
    ) -> Result<Processed, Failure> {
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
            Some(invocation) => Processed::Mutation(policy.execute_control(server, invocation)),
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
            "focused_window":self.focused.map(|mapping|format!("w{mapping}")),"output":self.output,
            "active":self.active,"locked":self.locked,"configuration":self.configuration})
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
        WindowMode::Floating => "normal",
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
    let parent = window
        .parent()
        .and_then(|id| server.window(id))
        .filter(|window| window.is_mapped())
        .map(handle);
    let mut record = json!({"id":handle(window),"backend":if window.x11_window_id().is_some(){"xwayland"}else{"wayland"},
        "title":window.title(),"app_id":window.app_id(),"parent":parent,"minimized":window.is_minimized(),"minimized_requested":window.is_minimized_independently()});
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
