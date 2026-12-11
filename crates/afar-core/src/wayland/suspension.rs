use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::{
    desktop::utils::bbox_from_surface_tree,
    utils::{Logical, Rectangle},
};

use super::{Resource, State, WaylandServer, Window, WlSurface, scene::SceneOwner};

impl WaylandServer {
    /// Report whether the backend can render, independently of seat input focus
    /// and output power requests. Resume before requesting a new client frame.
    pub fn set_rendering_active(&mut self, active: bool) {
        if self.state.rendering_active == active {
            return;
        }
        self.state.rendering_active = active;
        if !active {
            for output in self.state.outputs.iter_mut() {
                output.invalidate_frames();
            }
            self.state.invalidate_lock_frames();
            self.state.suspend_gamma();
            self.state.finish_motion();
        } else {
            self.state.resume_gamma();
        }
        self.state.refresh_window_suspensions();
        self.state.refresh_output_captures();
        self.state.output_update = true;
    }
}

impl State {
    pub(super) fn refresh_surface_suspension(&self, surface: &WlSurface) {
        if let Some(SceneOwner::Window(id)) = self.surface_owner(surface) {
            self.refresh_window_suspension(&self.windows[&id.surface]);
        }
    }

    pub(super) fn refresh_window_suspensions(&self) {
        for window in self.windows.values() {
            self.refresh_window_suspension(window);
        }
        self.refresh_dmabuf_scanout_feedback();
    }

    pub(super) fn refresh_window_suspension(&self, window: &Window) {
        let Some(native) = window.native() else {
            return;
        };
        let changed = self.prepare_toplevel_suspension(
            native,
            window.is_minimized()
                || !self.window_space_rendered(window)
                || self.tab_hidden(window)
                || self.scrolling_window_offscreen(window),
        );
        // Before the initial empty commit, only prepare the state. Unmapping
        // resets xdg state, so each fresh handshake prepares it again.
        if changed && native.is_initial_configure_sent() {
            native.send_pending_configure();
        }
    }

    pub(super) fn scrolling_window_offscreen(&self, window: &Window) -> bool {
        if !window.is_mapped()
            || window.location().is_none()
            || window.scrolling_origin().is_none()
            || window.is_changing_mode()
            || self.focused_window() == Some(window.id())
            || self.scene_popups(window.surface_id()).next().is_some()
        {
            return false;
        }
        let Some(output) = self.window_output(window) else {
            return false;
        };
        let bounds = output.configuration.bounds();
        let geometry = window.geometry().unwrap();
        let tree = bbox_from_surface_tree(window.surface(), (0, 0)).to_f64();
        let current = Rectangle::<f64, Logical>::new(
            window.surface_origin() + tree.loc.upscale(window.content_scale()),
            tree.size.upscale(window.content_scale()),
        );
        // Resume on accepted placement, before waiting for the client's next
        // buffer. Keep drawing while the outgoing animated tree is still visible.
        let slot = window.tiled_geometry().unwrap().size;
        let target = Rectangle::new(
            window.location().unwrap().to_f64(),
            (
                f64::from(slot.w.max(geometry.size.w)),
                f64::from(slot.h.max(geometry.size.h)),
            )
                .into(),
        );
        !current.overlaps(bounds) && !target.overlaps(bounds)
    }

    pub(super) fn prepare_toplevel_suspension(
        &self,
        native: &ToplevelSurface,
        hidden: bool,
    ) -> bool {
        if native.xdg_toplevel().version() < 6
            || !native.xdg_toplevel().is_alive()
            || !native.wl_surface().is_alive()
        {
            return false;
        }
        let suspended = hidden
            || self.session_lock.active()
            || self.outputs.is_empty()
            || !self.rendering_active
            || !self.output_power_enabled();
        native.with_pending_state(|state| {
            if suspended {
                state.states.set(xdg_toplevel::State::Suspended)
            } else {
                state.states.unset(xdg_toplevel::State::Suspended)
            }
        })
    }
}
