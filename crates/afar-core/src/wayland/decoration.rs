//! Decoration negotiation follows the selected desktop layout.

use smithay::{
    reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    wayland::shell::xdg::{ToplevelSurface, decoration::XdgDecorationHandler},
};

use super::{Resource, State, WaylandServer};

fn mode(client_decorations: bool) -> Mode {
    if client_decorations {
        Mode::ClientSide
    } else {
        Mode::ServerSide
    }
}

impl WaylandServer {
    /// Select client-side titlebars and suppress the compositor's focus ring
    /// for the floating desktop as a whole.
    pub fn set_client_window_decorations(&mut self, enabled: bool) {
        if self.state.client_window_decorations == enabled {
            return;
        }
        self.state.client_window_decorations = enabled;
        let desired = mode(enabled);
        for native in self
            .state
            .windows
            .values()
            .filter_map(super::Window::native)
        {
            let changed = native.with_pending_state(|state| {
                let Some(current) = &mut state.decoration_mode else {
                    return false;
                };
                if *current == desired {
                    return false;
                }
                *current = desired;
                true
            });
            if changed && native.is_initial_configure_sent() {
                native.send_pending_configure();
            }
        }
        self.state.output_update = true;
    }
}

impl State {
    fn configure_decoration(&self, surface: &ToplevelSurface) {
        if !self
            .windows
            .get(&surface.wl_surface().id())
            .is_some_and(|window| window.native() == Some(surface))
        {
            return;
        }
        let desired = mode(self.client_window_decorations);
        surface.with_pending_state(|state| state.decoration_mode = Some(desired));
        if surface.is_initial_configure_sent() {
            surface.send_pending_configure();
        }
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, surface: ToplevelSurface) {
        self.configure_decoration(&surface);
    }

    fn request_mode(&mut self, surface: ToplevelSurface, _: Mode) {
        self.configure_decoration(&surface);
    }

    fn unset_mode(&mut self, surface: ToplevelSurface) {
        self.configure_decoration(&surface);
    }
}
