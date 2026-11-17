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

use super::{InputActivity, OutputConfiguration, Resource, State, WaylandServer, WlSurface};

#[derive(Default)]
pub(super) struct Lock {
    manager: Option<SessionLockManagerState>,
    session: Option<Session>,
}

struct Session {
    owner: ExtSessionLockV1,
    confirmation: Option<SessionLocker>,
    surface: Option<(WeakOutput, LockSurface)>,
    shown: Option<super::ObjectId>,
}

/// A protected scene admitted for one lock and one output configuration. Only
/// the display backend may confirm it after actual presentation.
#[derive(Debug)]
pub(crate) struct LockFrame {
    owner: ExtSessionLockV1,
    output: Output,
    configuration: OutputConfiguration,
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
        if self.state.input_activity != InputActivity::Closed && self.state.confirm_lock_owner() {
            self.state.refresh_session_lock();
            true
        } else {
            false
        }
    }

    pub(crate) fn capture_lock_frame(&self) -> Option<LockFrame> {
        let session = self.state.session_lock.session.as_ref()?;
        session.confirmation.as_ref()?;
        let output = self.state.outputs.focused()?;
        Some(LockFrame {
            owner: session.owner.clone(),
            output: output.output.clone(),
            configuration: output.configuration,
        })
    }

    pub(crate) fn present_lock_frame(&mut self, frame: LockFrame) {
        let Some(session) = &mut self.state.session_lock.session else {
            return;
        };
        if session.owner != frame.owner
            || !session.owner.is_alive()
            || !self.state.outputs.focused().is_some_and(|output| {
                output.output == frame.output && output.configuration == frame.configuration
            })
        {
            return;
        }
        if self.state.confirm_session_lock() {
            self.state.refresh_session_lock();
        }
    }

    /// The native owner has cleared scanout and disabled rendering admission.
    /// Cached protocol power state alone must never authorize confirmation.
    pub(crate) fn confirm_cleared_output_lock(&mut self, identity: &WeakOutput) {
        if self
            .state
            .outputs
            .focused()
            .is_some_and(|output| output.output == *identity)
            && self.state.confirm_session_lock()
        {
            self.state.refresh_session_lock();
        }
    }
}

impl State {
    fn confirm_session_lock(&mut self) -> bool {
        if self.input_activity != InputActivity::Enabled || self.outputs.is_empty() {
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

    pub(super) fn lock_surface(&self) -> Option<&LockSurface> {
        let session = self.session_lock.session.as_ref()?;
        if session.confirmation.is_some() || !session.owner.is_alive() {
            return None;
        }
        let (output, surface) = session.surface.as_ref()?;
        if self
            .outputs
            .focused()
            .is_none_or(|current| &current.output != output)
            || !surface.alive()
            || !surface.with_committed_state(|state| state.is_some())
            || !with_renderer_surface_state(surface.wl_surface(), |state| state.buffer().is_some())
                .unwrap_or(false)
        {
            return None;
        }
        Some(surface)
    }

    pub(super) fn lock_surface_origin(&self, surface: &WlSurface) -> Option<Point<f64, Logical>> {
        (self.lock_surface()?.wl_surface() == surface).then(|| {
            self.outputs
                .focused()
                .unwrap()
                .configuration
                .location
                .to_f64()
        })
    }

    pub(super) fn configure_lock_surface(&mut self) {
        if let Some(session) = &mut self.session_lock.session
            && let Some((output, surface)) = &session.surface
            && let Some(current) = self.outputs.focused()
        {
            if *output != current.output {
                session.surface = None;
            } else {
                let size = current.configuration.bounds().size.to_i32_ceil::<i32>();
                surface.with_pending_state(|state| {
                    state.size = Some((size.w as u32, size.h as u32).into())
                });
                surface.send_configure();
            }
        }
        self.refresh_session_lock();
        if let Some(surface) = self
            .lock_surface()
            .map(|surface| surface.wl_surface().clone())
        {
            self.refresh_output_tree(&surface);
        }
    }

    pub(super) fn refresh_session_lock(&mut self) {
        if !self.session_lock.active() {
            return;
        }
        if let Some(session) = &mut self.session_lock.session
            && !session.owner.is_alive()
        {
            session.confirmation = None;
            session.surface = None;
        }
        let shown = self.lock_surface().map(|surface| surface.wl_surface().id());
        let session = self.session_lock.session.as_mut().unwrap();
        if session.shown != shown {
            let previous = std::mem::replace(&mut session.shown, shown.clone());
            if let Some(previous) = previous {
                self.clear_output_tree(&previous);
            }
            if let Some(surface) = shown.and_then(|id| self.surfaces.get(&id).cloned()) {
                self.refresh_output_tree(&surface);
            }
            self.output_update = true;
        }
        let target = (self.input_activity == InputActivity::Enabled)
            .then(|| {
                self.lock_surface()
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
        self.dismiss_all_popups();
        self.bell.clear();
        self.session_lock.session = Some(Session {
            owner: confirmation.ext_session_lock().clone(),
            confirmation: Some(confirmation),
            surface: None,
            shown: None,
        });
        self.refresh_window_suspensions();
        self.refresh_output_captures();
        self.sync_input_method_grab();
        self.output_update = true;
    }

    fn unlock(&mut self) {
        self.cancel_input();
        self.session_lock.session = None;
        self.refresh_window_suspensions();
        self.refresh_output_captures();
        self.output_update = true;
        self.placement_update = true;
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let Some(session) = &mut self.session_lock.session else {
            return;
        };
        let Some(current) = self.outputs.focused() else {
            return;
        };
        if session.owner != *surface.ext_session_lock()
            || Output::from_resource(&output).as_ref() != Some(&current.output)
        {
            return;
        }
        let size = current.configuration.bounds().size.to_i32_ceil::<i32>();
        surface
            .with_pending_state(|state| state.size = Some((size.w as u32, size.h as u32).into()));
        session.surface = Some((current.output.downgrade(), surface));
    }
}
