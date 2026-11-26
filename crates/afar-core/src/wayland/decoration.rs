//! Floating toplevels use client decorations. Tiled toplevels use desktop
//! bindings and compositor styling without a titlebar.

use smithay::{
    reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    wayland::shell::xdg::{ToplevelState, ToplevelSurface, decoration::XdgDecorationHandler},
};

use super::{Resource, State};

fn mode(tiled: bool) -> Mode {
    if tiled {
        Mode::ServerSide
    } else {
        Mode::ClientSide
    }
}

pub(super) fn update_mode(state: &mut ToplevelState, tiled: bool) -> bool {
    let desired = mode(tiled);
    if state
        .decoration_mode
        .is_some_and(|current| current != desired)
    {
        state.decoration_mode = Some(desired);
        true
    } else {
        false
    }
}

impl State {
    fn configure_decoration(&self, surface: &ToplevelSurface) {
        let Some(window) = self
            .windows
            .get(&surface.wl_surface().id())
            .filter(|window| window.native() == Some(surface))
        else {
            return;
        };
        let tiled = window.tiled.is_some();
        surface.with_pending_state(|state| state.decoration_mode = Some(mode(tiled)));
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
