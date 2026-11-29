use smithay::{
    backend::{input::InputTime, renderer::utils::with_renderer_surface_state},
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::protocol::wl_output::WlOutput,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};

use super::{
    InputActivity, ObjectId, OutputConfiguration, Resource, State, WaylandServer, WlSurface,
};

#[derive(Default)]
pub(super) struct Lock {
    manager: Option<SessionLockManagerState>,
    session: Option<Session>,
    retiring: Vec<(WeakOutput, OutputConfiguration)>,
}

struct Session {
    owner: ExtSessionLockV1,
    confirmation: Option<SessionLocker>,
    outputs: Vec<LockedOutput>,
}

struct LockedOutput {
    identity: WeakOutput,
    configuration: OutputConfiguration,
    generation: u64,
    protected: bool,
    surface: Option<LockSurface>,
    shown: Option<ObjectId>,
}

impl LockedOutput {
    fn invalidate(&mut self) {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("lock generation exhausted");
        self.protected = false;
    }

    fn visible_surface(&self, ready: bool) -> Option<&LockSurface> {
        let surface = self.surface.as_ref()?;
        (ready
            && surface.alive()
            && surface.with_committed_state(|state| state.is_some())
            && with_renderer_surface_state(surface.wl_surface(), |state| state.buffer().is_some())
                .unwrap_or(false))
        .then_some(surface)
    }
}

/// A protected scene admitted for one lock, output instance and protection generation.
/// Only the display backend may confirm it after actual presentation.
#[derive(Debug)]
pub(crate) struct LockFrame {
    owner: ExtSessionLockV1,
    output: WeakOutput,
    configuration: OutputConfiguration,
    generation: u64,
}

impl Lock {
    pub(super) fn active(&self) -> bool {
        self.session.is_some()
    }
}

impl WaylandServer {
    /// Publish standard ext_session_lock_manager_v1 v1 only on a backend that
    /// carries protected scene ownership through actual display completion.
    pub fn enable_session_lock(&mut self) {
        assert!(self.state.session_lock.manager.is_none());
        self.state.session_lock.manager = Some(SessionLockManagerState::new::<State, _>(
            &self.display.handle(),
            super::ClientState::is_unrestricted,
        ));
    }

    /// Ordinary desktop access is blocked while confirmation is pending and
    /// after a lock client exits, until its owning lock explicitly unlocks.
    pub fn session_locked(&self) -> bool {
        self.state.session_lock.active()
    }

    /// Confirm only after the backend proves that all scanout outputs are gone.
    /// An empty logical output list alone does not establish this guarantee.
    pub fn confirm_headless_session_lock(&mut self) -> bool {
        assert!(
            self.state.outputs.is_empty(),
            "headless confirmation requires no published output"
        );
        if self.state.input_activity != InputActivity::Closed {
            self.state.session_lock.retiring.clear();
            if let Some(session) = &mut self.state.session_lock.session {
                session.outputs.clear();
            }
            if self.state.confirm_lock_owner() {
                self.state.refresh_session_lock();
                return true;
            }
        }
        false
    }

    pub(crate) fn capture_lock_frame(&self, identity: &WeakOutput) -> Option<LockFrame> {
        if self.state.input_activity != InputActivity::Enabled || !self.state.rendering_active {
            return None;
        }
        let session = self.state.session_lock.session.as_ref()?;
        if !session.owner.is_alive() {
            return None;
        }
        let output = self.state.outputs.get(identity)?;
        let locked = session
            .outputs
            .iter()
            .find(|locked| locked.identity == *identity)?;
        if locked.protected {
            return None;
        }
        Some(LockFrame {
            owner: session.owner.clone(),
            output: identity.clone(),
            configuration: output.configuration,
            generation: locked.generation,
        })
    }

    pub(crate) fn present_lock_frame(&mut self, frame: LockFrame) {
        if self.state.input_activity != InputActivity::Enabled || !self.state.rendering_active {
            return;
        }
        let Some(session) = &mut self.state.session_lock.session else {
            return;
        };
        if session.owner != frame.owner
            || !session.owner.is_alive()
            || !self
                .state
                .outputs
                .get(&frame.output)
                .is_some_and(|output| output.configuration == frame.configuration)
        {
            return;
        }
        let Some(output) = session
            .outputs
            .iter_mut()
            .find(|output| output.identity == frame.output)
        else {
            return;
        };
        if output.generation != frame.generation {
            return;
        }
        output.protected = true;
        if self.state.confirm_session_lock() {
            self.state.refresh_session_lock();
        }
    }

    /// The native owner has cleared this output and disabled its rendering admission.
    /// Cached protocol power state alone must never authorize confirmation.
    pub(crate) fn confirm_cleared_output_lock(&mut self, identity: &WeakOutput) {
        if self.state.input_activity != InputActivity::Enabled
            || self.state.outputs.get(identity).is_none()
        {
            return;
        }
        if let Some(session) = &mut self.state.session_lock.session
            && let Some(output) = session
                .outputs
                .iter_mut()
                .find(|output| output.identity == *identity)
        {
            output.protected = true;
        }
        if self.state.confirm_session_lock() {
            self.state.refresh_session_lock();
        }
    }

    /// The backend has retired this output's scanout, rather than merely its global.
    /// Retired, unprotected heads keep the pending lock blocked until this proof arrives.
    pub fn confirm_removed_output_lock(&mut self, identity: &WeakOutput) {
        if self.state.outputs.get(identity).is_some() {
            return;
        }
        self.state
            .session_lock
            .retiring
            .retain(|(output, _)| output != identity);
        self.state.forget_lock_output(identity);
        if self.state.confirm_session_lock() {
            self.state.refresh_session_lock();
        }
    }
}

impl State {
    pub(super) fn lock_surface_output(&self, surface: &LockSurface) -> Option<&WeakOutput> {
        self.session_lock
            .session
            .as_ref()?
            .outputs
            .iter()
            .find_map(|output| {
                (output
                    .surface
                    .as_ref()
                    .is_some_and(|current| current.wl_surface() == surface.wl_surface()))
                .then_some(&output.identity)
            })
    }

    pub(super) fn retire_lock_output(
        &mut self,
        identity: WeakOutput,
        configuration: OutputConfiguration,
    ) {
        if self.session_lock.manager.is_some() {
            self.session_lock.retiring.push((identity, configuration));
        }
    }

    fn confirm_session_lock(&mut self) -> bool {
        if self.input_activity != InputActivity::Enabled || self.outputs.is_empty() {
            return false;
        }
        let Some(session) = &self.session_lock.session else {
            return false;
        };
        if session.outputs.iter().any(|output| !output.protected) {
            return false;
        }
        if !self.outputs.iter().all(|current| {
            session.outputs.iter().any(|output| {
                output.identity == current.output
                    && output.configuration == current.configuration
                    && output.protected
            })
        }) {
            return false;
        }
        self.confirm_lock_owner()
    }

    fn confirm_lock_owner(&mut self) -> bool {
        let Some(session) = &mut self.session_lock.session else {
            return false;
        };
        if !session.owner.is_alive() {
            return false;
        }
        let Some(confirmation) = session.confirmation.take() else {
            return false;
        };
        confirmation.lock();
        self.output_update = true;
        true
    }

    pub(super) fn invalidate_lock_frames(&mut self) {
        if let Some(session) = &mut self.session_lock.session {
            for output in &mut session.outputs {
                output.invalidate();
            }
        }
    }

    /// Continuous replacement requires a fresh protected frame for the new instance.
    /// Its pending entry is installed before another event can confirm the lock.
    pub(super) fn forget_lock_output(&mut self, identity: &WeakOutput) {
        let shown = self.session_lock.session.as_mut().and_then(|session| {
            let index = session
                .outputs
                .iter()
                .position(|output| output.identity == *identity)?;
            session.outputs.remove(index).shown
        });
        if let Some(shown) = shown {
            self.clear_output_tree(&shown);
        }
    }

    pub(super) fn lock_surfaces(
        &self,
    ) -> impl Iterator<Item = (&LockSurface, Point<f64, Logical>)> {
        self.session_lock.session.iter().flat_map(move |session| {
            let ready = session.confirmation.is_none() && session.owner.is_alive();
            session.outputs.iter().filter_map(move |locked| {
                let output = self.outputs.get(&locked.identity)?;
                Some((
                    locked.visible_surface(ready)?,
                    output.configuration.location.to_f64(),
                ))
            })
        })
    }

    pub(super) fn lock_surface(&self, root: &WlSurface) -> Option<&LockSurface> {
        self.lock_surfaces()
            .find_map(|(surface, _)| (surface.wl_surface() == root).then_some(surface))
    }

    fn focused_lock_surface(&self) -> Option<&LockSurface> {
        let output = self.outputs.focused()?;
        let session = self.session_lock.session.as_ref()?;
        let locked = session
            .outputs
            .iter()
            .find(|locked| locked.identity == output.output)?;
        locked.visible_surface(session.confirmation.is_none() && session.owner.is_alive())
    }

    pub(super) fn lock_surface_origin(&self, root: &WlSurface) -> Option<Point<f64, Logical>> {
        self.lock_surfaces()
            .find_map(|(surface, origin)| (surface.wl_surface() == root).then_some(origin))
    }

    pub(super) fn configure_lock_surface(&mut self) {
        if let Some(session) = &mut self.session_lock.session {
            for locked in &mut session.outputs {
                match self.outputs.get(&locked.identity) {
                    None => locked.surface = None,
                    Some(output) => {
                        if locked.configuration != output.configuration {
                            locked.configuration = output.configuration;
                            locked.invalidate();
                        }
                        if let Some(surface) = &locked.surface {
                            let size = output.configuration.bounds().size.to_i32_ceil::<i32>();
                            surface.with_pending_state(|state| {
                                state.size = Some((size.w as u32, size.h as u32).into())
                            });
                            surface.send_configure();
                        }
                    }
                }
            }
            for output in self.outputs.iter() {
                if !session
                    .outputs
                    .iter()
                    .any(|locked| locked.identity == output.output)
                {
                    session.outputs.push(LockedOutput {
                        identity: output.output.downgrade(),
                        configuration: output.configuration,
                        generation: 0,
                        protected: false,
                        surface: None,
                        shown: None,
                    });
                }
            }
        }
        self.refresh_session_lock();
    }

    pub(super) fn refresh_session_lock(&mut self) {
        let Some(session) = &mut self.session_lock.session else {
            return;
        };
        if !session.owner.is_alive() {
            session.confirmation = None;
            for output in &mut session.outputs {
                output.surface = None;
            }
        }
        let ready = session.confirmation.is_none() && session.owner.is_alive();
        let mut changes = Vec::new();
        for output in &mut session.outputs {
            let shown = self
                .outputs
                .get(&output.identity)
                .and_then(|_| output.visible_surface(ready))
                .map(|surface| surface.wl_surface().id());
            if output.shown != shown {
                let previous = std::mem::replace(&mut output.shown, shown.clone());
                changes.push((previous, shown));
            }
        }
        if !changes.is_empty() {
            self.output_update = true;
        }
        for (previous, shown) in changes {
            if let Some(previous) = previous {
                self.clear_output_tree(&previous);
            }
            if let Some(surface) = shown.and_then(|id| self.surfaces.get(&id).cloned()) {
                self.refresh_output_tree(&surface);
            }
        }
        let target = (self.input_activity == InputActivity::Enabled)
            .then(|| {
                self.focused_lock_surface()
                    .map(|surface| surface.wl_surface().clone())
            })
            .flatten();
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != target {
            self.cancel_keyboard();
            self.sync_input_method_grab();
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
        self.refresh_pointer(InputTime::now());
    }
}

impl SessionLockHandler for State {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        self.session_lock.manager.as_mut().unwrap()
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.session_lock.active() || self.input_activity == InputActivity::Closed {
            return;
        }
        self.cancel_input();
        self.screenshot.clear_pending();
        self.dismiss_all_popups();
        self.bell.clear();
        self.session_lock.session = Some(Session {
            owner: confirmation.ext_session_lock().clone(),
            confirmation: Some(confirmation),
            outputs: self
                .session_lock
                .retiring
                .iter()
                .map(|(identity, configuration)| LockedOutput {
                    identity: identity.clone(),
                    configuration: *configuration,
                    generation: 0,
                    protected: false,
                    surface: None,
                    shown: None,
                })
                .collect(),
        });
        self.configure_lock_surface();
        self.refresh_window_suspensions();
        self.refresh_output_captures();
        self.sync_input_method_grab();
        self.output_update = true;
    }

    fn unlock(&mut self) {
        self.cancel_input();
        if let Some(session) = self.session_lock.session.take() {
            for output in session.outputs {
                if let Some(shown) = output.shown {
                    self.clear_output_tree(&shown);
                }
            }
        }
        self.refresh_window_suspensions();
        self.refresh_output_captures();
        self.output_update = true;
        self.placement_update = true;
    }

    fn new_surface(&mut self, surface: LockSurface, resource: WlOutput) {
        let Some(output) = Output::from_resource(&resource) else {
            return;
        };
        let Some(current) = self.outputs.get(&output.downgrade()) else {
            return;
        };
        let Some(session) = &mut self.session_lock.session else {
            return;
        };
        if session.owner != *surface.ext_session_lock() {
            return;
        }
        let locked = session
            .outputs
            .iter_mut()
            .find(|locked| locked.identity == output)
            .expect("published outputs participate in session locking");
        let size = current.configuration.bounds().size.to_i32_ceil::<i32>();
        surface
            .with_pending_state(|state| state.size = Some((size.w as u32, size.h as u32).into()));
        locked.surface = Some(surface);
    }
}
