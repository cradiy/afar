//! Decoration negotiation follows the selected desktop layout:
//! - Tiled/scrolling layouts suppress client decorations (`Mode::ServerSide`) and
//!   render windows borderless (`EffectiveDecoration::Borderless`).
//! - Floating layout respects client-side decorations first and falls back to
//!   Afar server-side titlebars when a window does not opt into CSD.

use std::collections::HashMap;

use smithay::{
    reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    wayland::shell::xdg::{ToplevelSurface, decoration::XdgDecorationHandler},
    xwayland::xwm::WmWindowType,
};

use super::{ObjectId, Resource, State, WaylandServer, Window, WindowMode};

/// Final decoration provider resolved for one managed window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveDecoration {
    /// No titlebar (scrolling/master-stack layouts, fullscreen, or special X11 windows).
    #[default]
    Borderless,
    /// Client draws its own titlebar (or requested CSD / un-decorated X11 window).
    ClientSide,
    /// Afar draws a server-side titlebar above client content.
    ServerSideTitlebar,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct DecorationState {
    pub has_protocol_object: bool,
    pub client_requested: Option<Mode>,
    pub effective: EffectiveDecoration,
}

impl Window {
    pub fn effective_decoration(&self) -> EffectiveDecoration {
        self.decoration.effective
    }
}

impl WaylandServer {
    /// Enable Floating CSD-first + SSD-fallback decorations when `true`, or
    /// borderless tiled decorations (with client CSD suppressed) when `false`.
    pub fn set_client_window_decorations(&mut self, enabled: bool) {
        if self.state.client_window_decorations == enabled {
            return;
        }
        self.state.client_window_decorations = enabled;
        self.state.refresh_all_decorations();
    }

    /// Override decoration behavior for specific `app_id` / WM_CLASS values in
    /// the Floating layout (`true` = force SSD titlebar, `false` = force CSD).
    pub fn set_titlebar_overrides(&mut self, overrides: HashMap<String, bool>) {
        if self.state.titlebar_overrides == overrides {
            return;
        }
        self.state.titlebar_overrides = overrides;
        self.state.refresh_all_decorations();
    }

    /// Enable or disable compositor-drawn fallback titlebars in the Floating layout.
    pub fn set_titlebars_enabled(&mut self, enabled: bool) {
        if self.state.titlebars_enabled == enabled {
            return;
        }
        self.state.titlebars_enabled = enabled;
        self.state.refresh_all_decorations();
    }
}

impl State {
    fn resolve_decoration(
        &self,
        window: &Window,
        mode: WindowMode,
    ) -> (Option<Mode>, EffectiveDecoration) {
        if let Some(x11) = window.x11()
            && (x11.is_override_redirect()
                || !matches!(
                    x11.window_type(),
                    None | Some(WmWindowType::Normal | WmWindowType::Dialog | WmWindowType::Utility)
                ))
        {
            return (None, EffectiveDecoration::Borderless);
        }

        if !self.client_window_decorations {
            let protocol_mode = (window.native().is_some() && window.decoration.has_protocol_object)
                .then_some(Mode::ServerSide);
            return (protocol_mode, EffectiveDecoration::Borderless);
        }

        let app_override = window
            .app_id()
            .and_then(|id| self.titlebar_overrides.get(&id).copied());

        let (protocol_mode, base_effective) = match app_override {
            Some(true) => {
                if self.titlebars_enabled {
                    (
                        window
                            .decoration
                            .has_protocol_object
                            .then_some(Mode::ServerSide),
                        EffectiveDecoration::ServerSideTitlebar,
                    )
                } else {
                    (
                        window
                            .decoration
                            .has_protocol_object
                            .then_some(Mode::ClientSide),
                        EffectiveDecoration::ClientSide,
                    )
                }
            }
            Some(false) => (
                window
                    .decoration
                    .has_protocol_object
                    .then_some(Mode::ClientSide),
                EffectiveDecoration::ClientSide,
            ),
            None => {
                if window.native().is_some() {
                    if !window.decoration.has_protocol_object {
                        (None, EffectiveDecoration::ClientSide)
                    } else if window.decoration.client_requested == Some(Mode::ClientSide) {
                        (Some(Mode::ClientSide), EffectiveDecoration::ClientSide)
                    } else if self.titlebars_enabled {
                        (
                            Some(Mode::ServerSide),
                            EffectiveDecoration::ServerSideTitlebar,
                        )
                    } else {
                        (Some(Mode::ClientSide), EffectiveDecoration::ClientSide)
                    }
                } else if let Some(x11) = window.x11() {
                    // Smithay's `X11Surface::is_decorated()` returns `true` when
                    // `_MOTIF_WM_HINTS` disables WM decorations (client-side decorated).
                    if x11.is_decorated() || !self.titlebars_enabled {
                        (None, EffectiveDecoration::ClientSide)
                    } else {
                        (None, EffectiveDecoration::ServerSideTitlebar)
                    }
                } else {
                    (None, EffectiveDecoration::Borderless)
                }
            }
        };

        let effective = if mode == WindowMode::Fullscreen {
            EffectiveDecoration::Borderless
        } else {
            base_effective
        };
        (protocol_mode, effective)
    }

    pub(super) fn refresh_window_decoration(
        &mut self,
        surface_id: &ObjectId,
        send_configure: bool,
    ) -> bool {
        let Some(window) = self.windows.get(surface_id) else {
            return false;
        };
        let (desired_mode, desired_effective) = self.resolve_decoration(window, window.mode());
        let window = self.windows.get_mut(surface_id).unwrap();
        let effective_changed = window.decoration.effective != desired_effective;
        window.decoration.effective = desired_effective;

        let mut protocol_changed = false;
        if let Some(native) = window.native().cloned()
            && window.decoration.has_protocol_object
            && let Some(mode) = desired_mode
        {
            protocol_changed = native.with_pending_state(|state| {
                if state.decoration_mode == Some(mode) {
                    false
                } else {
                    state.decoration_mode = Some(mode);
                    true
                }
            });
            if protocol_changed && send_configure && native.is_initial_configure_sent() {
                native.send_pending_configure();
            }
        }

        if effective_changed || protocol_changed {
            self.output_update = true;
            true
        } else {
            false
        }
    }

    pub(super) fn refresh_all_decorations(&mut self) {
        let ids: Vec<ObjectId> = self.windows.keys().cloned().collect();
        for id in ids {
            self.refresh_window_decoration(&id, true);
        }
        self.output_update = true;
    }

    fn update_xdg_decoration_request(
        &mut self,
        surface: &ToplevelSurface,
        client_requested: Option<Mode>,
    ) {
        let id = surface.wl_surface().id();
        let Some(window) = self
            .windows
            .get_mut(&id)
            .filter(|window| window.native() == Some(surface))
        else {
            return;
        };
        window.decoration.has_protocol_object = true;
        window.decoration.client_requested = client_requested;
        self.refresh_window_decoration(&id, true);
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, surface: ToplevelSurface) {
        self.update_xdg_decoration_request(&surface, None);
    }

    fn request_mode(&mut self, surface: ToplevelSurface, mode: Mode) {
        self.update_xdg_decoration_request(&surface, Some(mode));
    }

    fn unset_mode(&mut self, surface: ToplevelSurface) {
        self.update_xdg_decoration_request(&surface, None);
    }
}
