use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, BufReader},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use afar_protocols::xdg_session_management::server::{
    xdg_session_manager_v1::{self as manager, XdgSessionManagerV1},
    xdg_session_v1::{self as session, XdgSessionV1},
    xdg_toplevel_session_v1::{self as toplevel, XdgToplevelSessionV1},
};
use serde::{Deserialize, Serialize};
use smithay::{
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel,
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, WEnum,
            backend::ClientId,
        },
    },
    utils::{Logical, Rectangle, Size},
};

use super::{ClientState, Resource, State, WaylandServer, WindowId, window::WindowRole};

const MAX_SESSIONS: usize = 128;
const MAX_TOPLEVELS: usize = 64;

#[derive(Clone, Deserialize, Serialize)]
pub struct SavedWindowPlacement {
    output: String,
    offset: (i32, i32),
    size: (i32, i32),
    override_layout: bool,
}

impl SavedWindowPlacement {
    pub fn geometry(&self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        Rectangle::new(
            (
                area.loc.x.saturating_add(self.offset.0),
                area.loc.y.saturating_add(self.offset.1),
            )
                .into(),
            self.size.into(),
        )
    }

    pub fn overrides_layout(&self) -> bool {
        self.override_layout
    }
}

#[derive(Default, Deserialize, Serialize)]
struct SessionRecord {
    last_used: u64,
    windows: BTreeMap<String, Option<SavedWindowPlacement>>,
}

type Records = BTreeMap<String, SessionRecord>;

struct Storage {
    path: PathBuf,
    _lock: File,
}

#[derive(Default)]
pub(super) struct Sessions {
    storage: Option<Storage>,
    records: Records,
    owners: HashMap<String, XdgSessionV1>,
    tracked: HashMap<WindowId, Tracked>,
}

struct Tracked {
    session: String,
    name: String,
    handle: XdgToplevelSessionV1,
    restore: Option<SavedWindowPlacement>,
}

impl Sessions {
    fn make_room(&mut self) -> bool {
        if self.records.len() < MAX_SESSIONS {
            return true;
        }
        let oldest = self
            .records
            .iter()
            .filter(|(token, _)| !self.owners.contains_key(*token))
            .min_by_key(|(_, record)| record.last_used)
            .map(|(token, _)| token.clone());
        if let Some(token) = oldest {
            self.records.remove(&token);
            true
        } else {
            false
        }
    }

    fn touch(&mut self, token: &str) {
        let next = self
            .records
            .values()
            .map(|record| record.last_used)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.records.get_mut(token).unwrap().last_used = next;
    }
}

impl WaylandServer {
    pub fn enable_session_management(&mut self, directory: &Path) -> io::Result<()> {
        if self.state.window_sessions.storage.is_some() {
            return Ok(());
        }
        fs::create_dir_all(directory)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(directory.join("window-sessions.lock"))?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
        let path = directory.join("window-sessions.json");
        let records = match File::open(&path) {
            Ok(file) => serde_json::from_reader(BufReader::new(file))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        self.state.window_sessions.storage = Some(Storage { path, _lock: lock });
        self.state.window_sessions.records = records;
        self.display
            .handle()
            .create_global::<State, XdgSessionManagerV1, _>(1, ());
        Ok(())
    }

    pub(super) fn session_window_placement(
        &self,
        window: &WindowId,
    ) -> Option<&SavedWindowPlacement> {
        self.state
            .window_sessions
            .tracked
            .get(window)?
            .restore
            .as_ref()
    }

    pub fn finish_session_window_placement(&mut self, id: &WindowId) {
        if let Some(window) = self.state.window_sessions.tracked.get_mut(id) {
            window.restore = None;
        }
    }
}

impl State {
    pub(super) fn remember_session_window(&mut self, id: &WindowId) {
        let Some(tracked) = self.window_sessions.tracked.get(id) else {
            return;
        };
        let Some(window) = self.window(id).filter(|window| window.is_mapped()) else {
            return;
        };
        let Some(output) = window
            .output_identity()
            .and_then(|id| self.outputs.get(&id))
        else {
            return;
        };
        let placement = if window.tiled_geometry().is_some() || window.parent().is_some() {
            None
        } else {
            let Some(geometry) = window.floating_geometry() else {
                return;
            };
            let origin = output.work_area.loc;
            Some(SavedWindowPlacement {
                output: output.output.name(),
                offset: (
                    geometry.loc.x.saturating_sub(origin.x),
                    geometry.loc.y.saturating_sub(origin.y),
                ),
                size: geometry.size.into(),
                override_layout: window.has_floating_override(),
            })
        };
        self.window_sessions
            .records
            .get_mut(&tracked.session)
            .unwrap()
            .windows
            .insert(tracked.name.clone(), placement);
    }

    pub(super) fn forget_tracked_session_window(&mut self, id: &WindowId) {
        self.remember_session_window(id);
        self.window_sessions.tracked.remove(id);
    }

    pub(super) fn save_window_sessions(&mut self) -> io::Result<()> {
        let ids: Vec<_> = self.window_sessions.tracked.keys().cloned().collect();
        for id in ids {
            self.remember_session_window(&id);
        }
        let Some(storage) = &self.window_sessions.storage else {
            return Ok(());
        };
        let temporary = tempfile::NamedTempFile::new_in(storage.path.parent().unwrap())?;
        serde_json::to_writer(temporary.as_file(), &self.window_sessions.records)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&storage.path)?;
        Ok(())
    }

    pub(super) fn restored_window_output(&self, id: &WindowId) -> Option<smithay::output::Output> {
        let name = &self
            .window_sessions
            .tracked
            .get(id)?
            .restore
            .as_ref()?
            .output;
        self.outputs
            .iter()
            .find(|output| output.output.name() == *name)
            .map(|output| output.output.clone())
    }

    pub(super) fn configure_restored_session_window(
        &self,
        id: &WindowId,
    ) -> Option<Size<i32, Logical>> {
        let tracked = self.window_sessions.tracked.get(id)?;
        let restored = tracked.restore.as_ref()?;
        if tracked.handle.is_alive() && self.window(id)?.mapping_order == 0 {
            tracked.handle.restored();
        }
        let size: Size<i32, Logical> = restored.size.into();
        Some(self.window(id)?.size_constraints().constrain(size))
    }

    fn end_window_session(&mut self, token: &str) {
        let ids: Vec<_> = self
            .window_sessions
            .tracked
            .iter()
            .filter(|(_, tracked)| tracked.session == token)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.forget_tracked_session_window(&id);
        }
        self.window_sessions.owners.remove(token);
        self.window_sessions.touch(token);
    }
}

impl GlobalDispatch<XdgSessionManagerV1, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_native(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<XdgSessionManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<XdgSessionManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgSessionManagerV1,
        request: manager::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::GetSession {
            id,
            reason,
            session_id,
        } = request
        else {
            return;
        };
        if let WEnum::Unknown(_) = reason {
            init.post_error(id, manager::Error::InvalidReason, "Unknown session reason");
            return;
        }
        let previous = session_id.filter(|token| state.window_sessions.records.contains_key(token));
        if let Some(token) = previous {
            if let Some(owner) = state.window_sessions.owners.get(&token) {
                if owner.id().same_client_as(&resource.id()) {
                    init.post_error(
                        id,
                        manager::Error::InUse,
                        "Session already belongs to this client",
                    );
                    return;
                }
                owner.replaced();
                state.end_window_session(&token);
            }
            let session = init.init(id, token.clone());
            session.restored();
            state.window_sessions.touch(&token);
            state.window_sessions.owners.insert(token, session);
            return;
        }
        let mut random = [0; 16];
        if getrandom::fill(&mut random).is_err() || !state.window_sessions.make_room() {
            init.init(id, String::new());
            super::post_no_memory(
                display,
                client.id(),
                "Cannot allocate an application session".into(),
            );
            return;
        }
        let token = format!("{:032x}", u128::from_ne_bytes(random));
        let session = init.init(id, token.clone());
        session.created(token.clone());
        state
            .window_sessions
            .records
            .insert(token.clone(), SessionRecord::default());
        state.window_sessions.touch(&token);
        state.window_sessions.owners.insert(token, session);
    }
}

impl Dispatch<XdgSessionV1, String> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgSessionV1,
        request: session::Request,
        token: &String,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let active = state.window_sessions.owners.get(token) == Some(resource);
        let restoring = matches!(request, session::Request::RestoreToplevel { .. });
        match request {
            session::Request::AddToplevel { id, toplevel, name }
            | session::Request::RestoreToplevel { id, toplevel, name } => {
                if !active {
                    init.init(id, None);
                    return;
                }
                state.track_session_window(
                    client.id(),
                    resource,
                    display,
                    init,
                    token,
                    id,
                    toplevel,
                    name,
                    restoring,
                );
            }
            session::Request::RemoveToplevel { name } if active => {
                state
                    .window_sessions
                    .tracked
                    .retain(|_, tracked| tracked.session != *token || tracked.name != name);
                state
                    .window_sessions
                    .records
                    .get_mut(token)
                    .unwrap()
                    .windows
                    .remove(&name);
            }
            session::Request::Remove if active => {
                state.end_window_session(token);
                state.window_sessions.records.remove(token);
            }
            _ => (),
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &XdgSessionV1, token: &String) {
        if state.window_sessions.owners.get(token) == Some(resource) {
            state.end_window_session(token);
        }
    }
}

impl State {
    #[allow(clippy::too_many_arguments)]
    fn track_session_window(
        &mut self,
        client: ClientId,
        resource: &XdgSessionV1,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
        token: &str,
        handle: New<XdgToplevelSessionV1>,
        toplevel: XdgToplevel,
        name: String,
        restore: bool,
    ) {
        let role = WindowRole::Native(toplevel.id());
        let window = self.windows.values().find(|window| window.id.role == role);
        let id = window.map(|window| window.id().clone());
        let handle = init.init(handle, id.clone());
        let Some(id) = id else {
            return;
        };
        if self.window_sessions.tracked.contains_key(&id) {
            resource.post_error(
                session::Error::AlreadyAdded,
                "Toplevel already has a session",
            );
            return;
        }
        if restore
            && window.is_some_and(|window| {
                window.mapping_order != 0 || window.native().unwrap().is_initial_configure_sent()
            })
        {
            resource.post_error(
                session::Error::AlreadyMapped,
                "Restore the toplevel before its first surface commit",
            );
            return;
        }
        let records = &mut self.window_sessions.records.get_mut(token).unwrap().windows;
        if (!restore && records.contains_key(&name))
            || self
                .window_sessions
                .tracked
                .values()
                .any(|tracked| tracked.session == token && tracked.name == name)
        {
            resource.post_error(
                session::Error::NameInUse,
                "Session toplevel name already exists",
            );
            return;
        }
        if records.len() >= MAX_TOPLEVELS && !records.contains_key(&name) {
            super::post_no_memory(
                display,
                client,
                "Too many toplevels in an application session".into(),
            );
            return;
        }
        let restored = records.entry(name.clone()).or_insert(None).clone();
        self.window_sessions.tracked.insert(
            id,
            Tracked {
                session: token.to_owned(),
                name,
                handle,
                restore: restored,
            },
        );
    }
}

impl Dispatch<XdgToplevelSessionV1, Option<WindowId>> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &XdgToplevelSessionV1,
        request: toplevel::Request,
        id: &Option<WindowId>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let toplevel::Request::Rename { name } = request else {
            return;
        };
        let Some(tracked) = id
            .as_ref()
            .and_then(|id| state.window_sessions.tracked.get_mut(id))
            .filter(|tracked| tracked.handle == *resource)
        else {
            return;
        };
        let records = &mut state
            .window_sessions
            .records
            .get_mut(&tracked.session)
            .unwrap()
            .windows;
        if records.contains_key(&name) {
            state.window_sessions.owners[&tracked.session].post_error(
                session::Error::NameInUse,
                "Session toplevel name already exists",
            );
            return;
        }
        let record = records.remove(&tracked.name).unwrap();
        records.insert(name.clone(), record);
        tracked.name = name;
    }
}
