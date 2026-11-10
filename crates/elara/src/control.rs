use std::{
    io,
    path::{Path, PathBuf},
};

use calloop::{LoopHandle, RegistrationToken};
use elara_control::{
    ACTIONS, Backend, Endpoint, Failure, Hello, Invocation, Reply, Request, Source, Value, json,
};
use elara_core::wayland::{OperationOutcome, WaylandServer, Window, WindowMode};

use crate::{config::reload::ReloadSource, policy::FloatingPolicy};

pub(crate) struct Startup {
    endpoint: Endpoint,
}

impl Startup {
    pub fn bind(explicit: Option<PathBuf>) -> io::Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        Ok(Self {
            endpoint: Endpoint::bind(runtime.as_deref(), explicit.as_deref())?,
        })
    }

    pub fn path(&self) -> &Path {
        self.endpoint.path()
    }

    pub fn register<S: 'static>(
        self,
        handle: &LoopHandle<'static, S>,
        backend: Backend,
        mut request_handler: impl FnMut(Request, &mut S) -> Reply + 'static,
    ) -> io::Result<RegistrationToken> {
        let session = self.endpoint.session().to_owned();
        let source = Source::new(self.endpoint)?;
        handle
            .insert_source(source, move |request, _, state| {
                match request.method.as_str() {
                    "hello" if !request.params.is_empty() => {
                        Err(Failure::new("invalid_params", "Method takes empty params"))
                    }
                    "hello" => Ok(json!(Hello {
                        protocol: 1,
                        session: session.clone(),
                        backend,
                        actions: ACTIONS.iter().map(|action| (*action).into()).collect()
                    })),
                    _ => request_handler(request, state),
                }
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
}

impl Observations {
    pub fn new(server: &mut WaylandServer) -> Self {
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
        }
    }

    pub fn sync(
        &mut self,
        server: &mut WaylandServer,
        policy: &FloatingPolicy,
        reload: &ReloadSource,
    ) {
        server.observe_desktop(|server, changes| {
            let mut changed = false;
            let mut order_changed = changes.order;
            for (id, kind) in &changes.windows {
                if let Some(window) = server.window(id).filter(|window| window.is_mapped()) {
                    let mapping = window.mapping_order().unwrap();
                    if let Some((old_mapping, record)) = self.windows.get_mut(id) {
                        order_changed |= *old_mapping != mapping;
                        if *kind == elara_core::wayland::WindowChange::Full || *old_mapping != mapping {
                            let current = window_record(server, window);
                            changed |= *record != current;
                            *record = current;
                            *old_mapping = mapping;
                        } else {
                            for (key, value) in geometry_record(server, window) {
                                let object = record.as_object_mut().unwrap();
                                if object.get(key) != Some(&value) { object.insert(key.into(), value); changed = true; }
                            }
                        }
                    } else {
                        self.windows.insert(id.clone(), (mapping, window_record(server, window)));
                        changed = true;
                        order_changed = true;
                    }
                } else if self.windows.remove(id).is_some() { changed = true; order_changed = true; }
            }
            if order_changed {
                let mut unplaced: Vec<_> = server.windows().filter(|window| window.is_mapped() && window.location().is_none()).collect();
                unplaced.sort_unstable_by_key(|window| window.mapping_order());
                let order: Vec<_> = unplaced.into_iter().chain(server.stacked_windows().rev()).map(|window| window.mapping_order().unwrap()).collect();
                changed |= self.order != order;
                self.order = order;
            }
            if changes.output {
                let output = server.output_configuration().map(|output| json!({
                    "name":server.output_name().expect("configured output has an identity"),
                    "x":output.location.x,"y":output.location.y,"pixel_width":output.size.w,"pixel_height":output.size.h,"scale":output.scale
                })).unwrap_or(Value::Null);
                changed |= self.output != output;
                self.output = output;
            }
            let focused = server.keyboard_focus().and_then(|id| server.window(id)).and_then(Window::mapping_order);
            changed |= self.focused != focused || self.active != server.input_active() || self.locked != server.session_locked();
            self.focused = focused;
            self.active = server.input_active();
            self.locked = server.session_locked();
            let pending = if reload.preparing() { Some((reload.generation(), true)) }
                else if policy.configuration_deferred() { Some((reload.generation(), false)) } else { None };
            let key = (policy.configuration_revision(), pending);
            if self.configuration_key != Some(key) {
                self.configuration_key = Some(key);
                self.configuration = json!({"path":reload.path().to_string_lossy(),"revision":key.0.to_string(),
                    "pending":pending.map(|(candidate, preparing)| json!({"candidate":candidate.to_string(),"phase":if preparing {"preparing"} else {"deferred"}}))});
                changed = true;
            }
            if self.initialized && changed { self.revision = self.revision.checked_add(1).expect("state revision exhausted"); }
            self.initialized = true;
        });
    }

    pub fn begin(
        &mut self,
        request: Request,
        server: &mut WaylandServer,
        policy: &mut FloatingPolicy,
        reload: &ReloadSource,
    ) -> Result<Processed, Failure> {
        let invocation = match request.method.as_str() {
            "state.get" => {
                if !request.params.is_empty() {
                    return Err(Failure::new(
                        "invalid_params",
                        "state.get takes empty params",
                    ));
                }
                None
            }
            "command.execute" => Some(Invocation::parse(request.params)?),
            _ => return Err(Failure::new("unknown_method", "Unknown control method")),
        };
        self.sync(server, policy, reload);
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
