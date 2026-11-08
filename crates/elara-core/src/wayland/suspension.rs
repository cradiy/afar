use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;

use super::{Resource, State, WaylandServer, Window};

impl WaylandServer {
    /// Report whether the backend can render, independently of seat input focus
    /// and output power requests. Resume before requesting a new client frame.
    pub fn set_rendering_active(&mut self, active: bool) {
        if self.state.rendering_active == active {
            return;
        }
        self.state.rendering_active = active;
        self.state.refresh_window_suspensions();
        self.state.refresh_output_captures();
        self.state.output_update = true;
    }
}

impl State {
    pub(super) fn refresh_window_suspensions(&self) {
        for window in self.windows.values() {
            self.refresh_window_suspension(window);
        }
    }

    pub(super) fn refresh_window_suspension(&self, window: &Window) {
        let Some(native) = window.native().filter(|native| {
            native.xdg_toplevel().version() >= 6
                && native.xdg_toplevel().is_alive()
                && native.wl_surface().is_alive()
        }) else {
            return;
        };
        let suspended = window.is_minimized()
            || self.session_lock.active()
            || self.output.is_none()
            || !self.rendering_active
            || !self.output_power.enabled();
        let changed = native.with_pending_state(|state| {
            if suspended {
                state.states.set(xdg_toplevel::State::Suspended)
            } else {
                state.states.unset(xdg_toplevel::State::Suspended)
            }
        });
        // Before the initial empty commit, only prepare the state. Unmapping
        // resets xdg state, so each fresh handshake prepares it again.
        if changed && native.is_initial_configure_sent() {
            native.send_pending_configure();
        }
    }
}
