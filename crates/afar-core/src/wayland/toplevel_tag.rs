use std::sync::Arc;

use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel,
    wayland::{
        compositor::with_states,
        shell::xdg::XdgShellSurfaceUserData,
        xdg_toplevel_tag::{XdgToplevelTagHandler, XdgToplevelTagSurfaceData},
    },
};

use super::{Resource, State, Window, WindowChange};

impl Window {
    /// Client-supplied, untranslated window tag. It is neither unique nor an
    /// authentication identity. X11 windows have no native toplevel tag.
    pub fn tag(&self) -> Option<Arc<str>> {
        self.native()?;
        with_states(self.surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelTagSurfaceData>()
                .and_then(|data| data.tag())
        })
    }

    /// Localized description supplied independently of the window's title.
    pub fn description(&self) -> Option<Arc<str>> {
        self.native()?;
        with_states(self.surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelTagSurfaceData>()
                .and_then(|data| data.description())
        })
    }
}

impl State {
    fn observe_toplevel_tag(&mut self, toplevel: XdgToplevel) {
        let data = toplevel.data::<XdgShellSurfaceUserData>().unwrap();
        self.observe_surface(&data.wl_surface().id(), WindowChange::Full);
    }
}

impl XdgToplevelTagHandler for State {
    fn set_tag(&mut self, toplevel: XdgToplevel, _tag: String) {
        self.observe_toplevel_tag(toplevel);
    }
    fn set_description(&mut self, toplevel: XdgToplevel, _description: String) {
        self.observe_toplevel_tag(toplevel);
    }
}
