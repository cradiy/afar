use smithay::{
    reexports::wayland_server::DisplayHandle,
    wayland::foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
};

use super::{ClientState, ObjectId, State};

pub(super) struct Toplevels {
    list: ForeignToplevelListState,
    generation: u64,
}

impl Toplevels {
    pub fn new(display: &DisplayHandle) -> std::io::Result<Self> {
        let mut generation = [0; 8];
        getrandom::fill(&mut generation).map_err(std::io::Error::other)?;
        Ok(Self {
            list: ForeignToplevelListState::new_with_filter::<State>(
                display,
                ClientState::is_unrestricted,
            ),
            generation: u64::from_ne_bytes(generation),
        })
    }
}

impl State {
    pub(super) fn refresh_foreign_toplevel(&mut self, surface: &ObjectId) {
        self.observe_surface(surface, super::WindowChange::Full);
        self.refresh_managed_mapping(surface);
        let Some(window) = self.windows.get_mut(surface) else {
            return;
        };
        if !window.mapped {
            if let Some(handle) = window.foreign.take() {
                self.foreign_toplevels.list.remove_toplevel(&handle);
            }
            return;
        }
        // X11 properties can contain NUL bytes, which cannot be encoded in a
        // Wayland string. Preserve the rest of the title instead of truncating it.
        let title = window.title().unwrap_or_default().replace('\0', "\u{fffd}");
        let app_id = window
            .app_id()
            .unwrap_or_default()
            .replace('\0', "\u{fffd}");
        if let Some(handle) = &window.foreign {
            if handle.title() != title || handle.app_id() != app_id {
                handle.send_title(&title);
                handle.send_app_id(&app_id);
                handle.send_done();
            }
        } else {
            let identifier = format!(
                "{:016x}{:016x}",
                self.foreign_toplevels.generation, window.mapping_order
            );
            window.foreign = Some(
                self.foreign_toplevels
                    .list
                    .new_toplevel_with_identifier::<State>(title, app_id, identifier),
            );
        }
    }

    pub(super) fn retire_foreign_toplevel(&mut self, surface: &ObjectId) {
        self.retire_managed_toplevel(surface);
        if let Some(handle) = self
            .windows
            .get_mut(surface)
            .and_then(|window| window.foreign.take())
        {
            self.foreign_toplevels.list.remove_toplevel(&handle);
        }
    }
}

impl ForeignToplevelListHandler for State {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevels.list
    }
}
