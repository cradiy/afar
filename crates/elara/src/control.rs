use std::{
    io,
    path::{Path, PathBuf},
};

use calloop::{LoopHandle, RegistrationToken};
use elara_control::{Backend, Endpoint, Failure, Hello, Source, Value, json};
use elara_core::wayland::{WaylandServer, Window, WindowMode};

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
        mut snapshot: impl FnMut(&mut S) -> Value + 'static,
    ) -> io::Result<RegistrationToken> {
        let session = self.endpoint.session().to_owned();
        let source = Source::new(self.endpoint)?;
        let mut observations = Observations::default();
        handle
            .insert_source(source, move |request, _, state| {
                match request.method.as_str() {
                    "hello" | "state.get" if !request.params.is_empty() => {
                        Err(Failure::new("invalid_params", "Method takes empty params"))
                    }
                    "hello" => Ok(json!(Hello {
                        protocol: 1,
                        session: session.clone(),
                        backend,
                        actions: Vec::new()
                    })),
                    "state.get" => Ok(observations.publish(snapshot(state))),
                    _ => Err(Failure::new("unknown_method", "Unknown control method")),
                }
            })
            .map_err(|error| error.error.into())
    }
}

#[derive(Default)]
pub(crate) struct Observations {
    revision: u64,
    last: Option<Value>,
}

impl Observations {
    pub fn publish(&mut self, mut state: Value) -> Value {
        // With no subscriptions yet, explicit queries are the publication boundary.
        // Input/frame processing neither copies nor serializes desktop snapshots.
        if self.last.as_ref() != Some(&state) {
            self.revision = self
                .revision
                .checked_add(1)
                .expect("state revision exhausted");
            self.last = Some(state.clone());
        }
        state
            .as_object_mut()
            .unwrap()
            .insert("revision".into(), json!(self.revision.to_string()));
        state
    }
}

fn handle(window: &Window) -> String {
    format!(
        "w{}",
        window.mapping_order().expect("snapshot window is mapped")
    )
}

fn mode(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Floating => "normal",
        WindowMode::Maximized => "maximized",
        WindowMode::Fullscreen => "fullscreen",
    }
}

pub(crate) fn snapshot(
    server: &WaylandServer,
    policy: &FloatingPolicy,
    reload: &ReloadSource,
) -> Value {
    // Unplaced mapped windows have no scene order yet. Keep their mapping order
    // behind placed windows until policy admission gives them a scene position.
    let mut unplaced: Vec<_> = server
        .windows()
        .filter(|window| window.is_mapped() && window.location().is_none())
        .collect();
    unplaced.sort_unstable_by_key(|window| window.mapping_order());
    let windows: Vec<_> = unplaced
        .into_iter()
        .chain(server.stacked_windows().rev())
        .map(|window| {
            let parent = window
                .parent()
                .and_then(|id| server.window(id))
                .filter(|window| window.is_mapped())
                .map(handle);
            let geometry = window
                .location()
                .zip(window.geometry())
                .map(|(location, geometry)| {
                    json!({
                        "x": location.x, "y": location.y,
                        "width": geometry.size.w, "height": geometry.size.h
                    })
                });
            let pending = server.window_pending(window.id()).map(|pending| {
                json!({
                    "mode": mode(pending.mode),
                    "size": pending.size.map(|size| json!({"width":size.w,"height":size.h}))
                })
            });
            json!({
                "id":handle(window),
                "backend":if window.x11_window_id().is_some() { "xwayland" } else { "wayland" },
                "title":window.title(), "app_id":window.app_id(), "parent":parent,
                "geometry":geometry, "mode":mode(window.mode()),
                "minimized":window.is_minimized(),
                "minimized_requested":window.is_minimized_independently(),
                "pending":pending
            })
        })
        .collect();
    let output = server.output_configuration().map(|output| {
        json!({
            "name":server.output_name().expect("configured output has an identity"),
            "x":output.location.x,"y":output.location.y,
            "pixel_width":output.size.w,"pixel_height":output.size.h,"scale":output.scale
        })
    });
    let phase = if reload.preparing() {
        Some("preparing")
    } else if policy.configuration_deferred() {
        Some("deferred")
    } else {
        None
    };
    json!({
        "windows":windows,
        "focused_window":server.keyboard_focus().and_then(|id| server.window(id))
            .filter(|window| window.is_mapped()).map(handle),
        "output":output, "active":server.input_active(), "locked":server.session_locked(),
        "configuration":{
            "path":reload.path().to_string_lossy(),
            "revision":policy.configuration_revision().to_string(),
            "pending":phase.map(|phase| json!({"candidate":reload.generation().to_string(),"phase":phase}))
        }
    })
}
