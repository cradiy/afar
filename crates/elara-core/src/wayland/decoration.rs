//! xdg-decoration v1 requests undecorated content from cooperating clients.
//! The compositor supplies no titlebar; window operations use desktop bindings.

use smithay::{
    reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    wayland::shell::xdg::{ToplevelSurface, decoration::XdgDecorationHandler},
};

use super::{Resource, State};

fn configure(surface: &ToplevelSurface) {
    surface.with_pending_state(|state| state.decoration_mode = Some(Mode::ServerSide));
    if surface.is_initial_configure_sent() {
        surface.send_pending_configure();
    }
    log::info!(target: "elara::window", "Decoration negotiation surface={:?} selected=server_side titlebar=false", surface.wl_surface().id());
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, surface: ToplevelSurface) {
        configure(&surface);
    }

    fn request_mode(&mut self, surface: ToplevelSurface, _: Mode) {
        configure(&surface);
    }

    fn unset_mode(&mut self, surface: ToplevelSurface) {
        configure(&surface);
    }
}
