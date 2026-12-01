//! Decoration negotiation follows the selected desktop layout:
//! - Tiled/scrolling layouts suppress client decorations (`Mode::ServerSide`) and
//!   render windows borderless (`EffectiveDecoration::Borderless`).
//! - Floating layout respects client-side decorations first and falls back to
//!   Afar server-side titlebars when a window does not opt into CSD.

use smithay::{
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
        wayland_protocols_misc::server_decoration::server::{
            org_kde_kwin_server_decoration::{Mode as KdeMode, OrgKdeKwinServerDecoration},
            org_kde_kwin_server_decoration_manager::Mode as KdeDefaultMode,
        },
        wayland_server::WEnum,
    },
    wayland::{
        compositor::with_states,
        shell::{
            kde::decoration::{KdeDecorationHandler, KdeDecorationState},
            xdg::{ToplevelSurface, XdgToplevelSurfaceData, decoration::XdgDecorationHandler},
        },
    },
    xwayland::xwm::WmWindowType,
};

use super::{ObjectId, Resource, State, WaylandServer, Window, WindowMode};

/// Match a pattern containing `*` wildcards against `text`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] && p[pi] != b'*' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Ordered rule controlling whether Floating layout forces or suppresses SSD titlebars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitlebarRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub enabled: bool,
}

impl TitlebarRule {
    pub fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        if let Some(pattern) = self.app_id.as_deref()
            && !app_id.is_some_and(|value| glob_match(pattern, value))
        {
            return false;
        }
        if let Some(pattern) = self.title.as_deref()
            && !title.is_some_and(|value| glob_match(pattern, value))
        {
            return false;
        }
        true
    }
}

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

#[derive(Debug, Clone)]
pub(super) struct KdeSurfaceDecoration {
    resource: OrgKdeKwinServerDecoration,
    client_requested: Option<KdeMode>,
    last_sent: Option<KdeMode>,
}

fn kde_mode_for_effective(effective: EffectiveDecoration) -> KdeMode {
    match effective {
        EffectiveDecoration::ServerSideTitlebar | EffectiveDecoration::Borderless => KdeMode::Server,
        EffectiveDecoration::ClientSide => KdeMode::Client,
    }
}

impl Window {
    pub fn effective_decoration(&self) -> EffectiveDecoration {
        self.decoration.effective
    }

    pub(super) fn refresh_decoration_effective_for_mode(&mut self, mode: WindowMode) {
        if mode == WindowMode::Fullscreen {
            self.decoration.effective = EffectiveDecoration::Borderless;
        } else if self.titlebar_height > 0 {
            self.decoration.effective = EffectiveDecoration::ServerSideTitlebar;
        }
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
        let default_mode = self.state.kde_default_mode();
        self.state.kde_decorations.set_default_mode(default_mode);
        self.state.refresh_all_decorations();
    }

    /// Override decoration behavior for matching windows in the Floating layout
    /// (`true` = force SSD titlebar, `false` = force CSD); later rules take precedence.
    pub fn set_titlebar_overrides(&mut self, overrides: Vec<TitlebarRule>) {
        if self.state.titlebar_overrides == overrides {
            return;
        }
        self.state.titlebar_overrides = overrides;
        self.state.refresh_all_decorations();
    }

    /// Enable or disable compositor-drawn fallback titlebars in the Floating layout.
    pub fn set_titlebars_enabled(&mut self, enabled: bool) {
        if self.state.titlebar_style.enabled == enabled {
            return;
        }
        self.state.titlebar_style.enabled = enabled;
        self.state.titlebar_style_revision = self.state.titlebar_style_revision.wrapping_add(1);
        let default_mode = self.state.kde_default_mode();
        self.state.kde_decorations.set_default_mode(default_mode);
        self.state.refresh_all_decorations();
    }
}

impl State {
    fn kde_default_mode(&self) -> KdeDefaultMode {
        if !self.client_window_decorations || self.titlebar_style.enabled {
            KdeDefaultMode::Server
        } else {
            KdeDefaultMode::Client
        }
    }

    pub(super) fn retire_kde_decoration(&mut self, surface_id: &ObjectId) {
        self.kde_surface_decorations.remove(surface_id);
    }

    fn resolve_decoration(
        &self,
        window: &Window,
        mode: WindowMode,
    ) -> (Option<Mode>, Option<KdeMode>, EffectiveDecoration) {
        if let Some(x11) = window.x11()
            && (x11.is_override_redirect()
                || !matches!(
                    x11.window_type(),
                    None | Some(WmWindowType::Normal | WmWindowType::Dialog | WmWindowType::Utility)
                ))
        {
            return (None, None, EffectiveDecoration::Borderless);
        }

        let kde_entry = window
            .native()
            .and_then(|_| self.kde_surface_decorations.get(&window.id.surface));

        if !self.client_window_decorations {
            let protocol_mode = (window.native().is_some() && window.decoration.has_protocol_object)
                .then_some(Mode::ServerSide);
            let kde_mode = kde_entry.map(|_| KdeMode::Server);
            return (protocol_mode, kde_mode, EffectiveDecoration::Borderless);
        }

        let app_id = window.app_id();
        let title = window.title();
        let app_override = self
            .titlebar_overrides
            .iter()
            .rev()
            .find(|rule| rule.matches(app_id.as_deref(), title.as_deref()))
            .map(|rule| rule.enabled);

        let (protocol_mode, kde_mode, base_effective) = match app_override {
            Some(true) => {
                let effective = if self.titlebar_style.enabled {
                    EffectiveDecoration::ServerSideTitlebar
                } else {
                    EffectiveDecoration::ClientSide
                };
                let protocol_mode = window.decoration.has_protocol_object.then_some(
                    if self.titlebar_style.enabled {
                        Mode::ServerSide
                    } else {
                        Mode::ClientSide
                    },
                );
                let kde_mode = kde_entry.map(|_| kde_mode_for_effective(effective));
                (protocol_mode, kde_mode, effective)
            }
            Some(false) => (
                window
                    .decoration
                    .has_protocol_object
                    .then_some(Mode::ClientSide),
                kde_entry.map(|_| KdeMode::Client),
                EffectiveDecoration::ClientSide,
            ),
            None => {
                if window.native().is_some() {
                    if !window.decoration.has_protocol_object {
                        if let Some(kde) = kde_entry {
                            let (kde_mode, effective) = match kde.client_requested {
                                Some(KdeMode::None) => {
                                    (KdeMode::None, EffectiveDecoration::Borderless)
                                }
                                Some(KdeMode::Client) => {
                                    (KdeMode::Client, EffectiveDecoration::ClientSide)
                                }
                                None | Some(KdeMode::Server) | Some(_) => {
                                    if self.titlebar_style.enabled {
                                        (KdeMode::Server, EffectiveDecoration::ServerSideTitlebar)
                                    } else {
                                        (KdeMode::Client, EffectiveDecoration::ClientSide)
                                    }
                                }
                            };
                            (None, Some(kde_mode), effective)
                        } else {
                            (None, None, EffectiveDecoration::ClientSide)
                        }
                    } else if window.decoration.client_requested == Some(Mode::ClientSide) {
                        (
                            Some(Mode::ClientSide),
                            kde_entry.map(|_| KdeMode::Client),
                            EffectiveDecoration::ClientSide,
                        )
                    } else if self.titlebar_style.enabled {
                        (
                            Some(Mode::ServerSide),
                            kde_entry.map(|_| KdeMode::Server),
                            EffectiveDecoration::ServerSideTitlebar,
                        )
                    } else {
                        (
                            Some(Mode::ClientSide),
                            kde_entry.map(|_| KdeMode::Client),
                            EffectiveDecoration::ClientSide,
                        )
                    }
                } else if let Some(x11) = window.x11() {
                    // Smithay's `X11Surface::is_decorated()` returns `true` when
                    // `_MOTIF_WM_HINTS` disables WM decorations (client-side decorated).
                    if x11.is_decorated() || !self.titlebar_style.enabled {
                        (None, None, EffectiveDecoration::ClientSide)
                    } else {
                        (None, None, EffectiveDecoration::ServerSideTitlebar)
                    }
                } else {
                    (None, None, EffectiveDecoration::Borderless)
                }
            }
        };

        let effective = if mode == WindowMode::Fullscreen {
            EffectiveDecoration::Borderless
        } else {
            base_effective
        };
        (protocol_mode, kde_mode, effective)
    }

    pub(super) fn resolved_titlebar_height(&self, window: &Window, mode: WindowMode) -> i32 {
        if matches!(
            self.resolve_decoration(window, mode).2,
            EffectiveDecoration::ServerSideTitlebar
        ) {
            self.titlebar_style.height.max(1)
        } else {
            0
        }
    }

    pub(super) fn refresh_window_decoration(
        &mut self,
        surface_id: &ObjectId,
        send_configure: bool,
    ) -> bool {
        self.refresh_window_decoration_with_force(surface_id, send_configure, false)
    }

    fn refresh_window_decoration_with_force(
        &mut self,
        surface_id: &ObjectId,
        send_configure: bool,
        force_configure: bool,
    ) -> bool {
        let Some(window) = self.windows.get(surface_id) else {
            return false;
        };
        let (desired_mode, desired_kde_mode, desired_effective) =
            self.resolve_decoration(window, window.mode());
        let desired_height = if desired_effective == EffectiveDecoration::ServerSideTitlebar {
            self.titlebar_style.height.max(1)
        } else {
            0
        };
        let old_height = window.titlebar_height;
        let old_outer_size = window.geometry().map(|g| g.size);
        let mapped_and_placed = window.mapped && window.location.is_some();
        let mode_applied = window.mode();
        let is_floating_normal =
            mode_applied == WindowMode::Normal && window.tiled.is_none() && window.owner_resize.is_none();

        let window = self.windows.get_mut(surface_id).unwrap();
        let effective_changed = window.decoration.effective != desired_effective;
        let height_changed = old_height != desired_height;
        window.decoration.effective = desired_effective;
        window.titlebar_height = desired_height;

        let mut protocol_changed = false;
        let mut native_needs_configure = false;
        if let Some(native) = window.native().cloned() {
            if window.decoration.has_protocol_object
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
                native_needs_configure |= protocol_changed;
            }
            if height_changed {
                native_needs_configure |= self.prepare_toplevel_bounds(&native);
            }
        }
        if let Some(desired_kde) = desired_kde_mode
            && let Some(entry) = self.kde_surface_decorations.get_mut(surface_id)
            && entry.last_sent != Some(desired_kde)
        {
            entry.resource.mode(desired_kde);
            entry.last_sent = Some(desired_kde);
            protocol_changed = true;
        }

        if height_changed && mapped_and_placed {
            let id = self.windows[surface_id].id.clone();
            self.refresh_root_popups(surface_id);
            self.refresh_input_popup();
            if mode_applied == WindowMode::Maximized {
                if self.windows[surface_id].x11().is_some() {
                    self.apply_x11_mode(surface_id, None);
                } else {
                    self.force_reconfigure_mode(surface_id);
                    native_needs_configure = false;
                }
            } else if is_floating_normal && let Some(outer_size) = old_outer_size {
                let constrained_outer = self.windows[surface_id]
                    .size_constraints()
                    .constrain(outer_size);
                let content_size = Window::content_size_for_outer(constrained_outer, desired_height);
                if let Some(native) = self.windows[surface_id].native().cloned() {
                    let size_changed = native.with_pending_state(|state| {
                        if state.size == Some(content_size) {
                            false
                        } else {
                            state.size = Some(content_size);
                            true
                        }
                    });
                    native_needs_configure |= size_changed;
                } else if let Some(x11) = self.windows[surface_id].x11().cloned() {
                    let mut rect = x11.last_configure();
                    let content_loc = self.windows[surface_id]
                        .content_geometry()
                        .map_or((0, 0).into(), |g| g.loc);
                    rect.loc = self.windows[surface_id].location.unwrap()
                        + smithay::utils::Point::from((0, desired_height))
                        - content_loc;
                    rect.size = content_size;
                    self.xwm_result(x11.configure(rect));
                }
                if self.windows[surface_id].mode.normal_size.is_some() {
                    self.windows.get_mut(surface_id).unwrap().mode.normal_size =
                        Some(constrained_outer);
                }
                let _ = id;
            } else if self.windows[surface_id].x11().is_some() {
                self.placed_x11(&id);
            }
            self.placement_update = true;
        }

        if send_configure
            && let Some(native) = self.windows[surface_id].native()
            && native.is_initial_configure_sent()
        {
            if force_configure {
                native.send_configure();
            } else if native_needs_configure {
                native.send_pending_configure();
            }
        }

        if effective_changed || height_changed || protocol_changed {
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
        // Every xdg_toplevel_decoration_v1 mode request / bind expects a matching
        // configure reply even if the resolved decoration mode stays unchanged.
        with_states(surface.wl_surface(), |states| {
            if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() {
                data.lock().unwrap().initial_decoration_configure_sent = false;
            }
        });
        self.refresh_window_decoration_with_force(&id, true, true);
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

impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decorations
    }

    fn new_decoration(&mut self, surface: &super::WlSurface, decoration: &OrgKdeKwinServerDecoration) {
        let surface_id = surface.id();
        self.kde_surface_decorations.insert(
            surface_id.clone(),
            KdeSurfaceDecoration {
                resource: decoration.clone(),
                client_requested: None,
                last_sent: None,
            },
        );
        if self.windows.contains_key(&surface_id) {
            self.refresh_window_decoration(&surface_id, true);
        } else {
            let mode = match self.kde_default_mode() {
                KdeDefaultMode::Server => KdeMode::Server,
                KdeDefaultMode::Client => KdeMode::Client,
                KdeDefaultMode::None => KdeMode::None,
                _ => KdeMode::Server,
            };
            decoration.mode(mode);
            if let Some(entry) = self.kde_surface_decorations.get_mut(&surface_id) {
                entry.last_sent = Some(mode);
            }
        }
    }

    fn request_mode(
        &mut self,
        surface: &super::WlSurface,
        decoration: &OrgKdeKwinServerDecoration,
        mode: WEnum<KdeMode>,
    ) {
        let WEnum::Value(requested) = mode else {
            return;
        };
        let surface_id = surface.id();
        let (request_changed, prev_sent) = {
            let Some(entry) = self
                .kde_surface_decorations
                .get_mut(&surface_id)
                .filter(|entry| entry.resource == *decoration)
            else {
                return;
            };
            let changed = entry.client_requested != Some(requested);
            entry.client_requested = Some(requested);
            (changed, entry.last_sent)
        };
        if self.windows.contains_key(&surface_id) {
            self.refresh_window_decoration(&surface_id, true);
            if request_changed
                && let Some(entry) = self
                    .kde_surface_decorations
                    .get_mut(&surface_id)
                    .filter(|entry| entry.resource == *decoration)
                && let Some(effective) = entry.last_sent
                && prev_sent == Some(effective)
                && effective != requested
            {
                decoration.mode(effective);
            }
            return;
        }
        let effective = if !self.client_window_decorations {
            KdeMode::Server
        } else {
            match requested {
                KdeMode::None => KdeMode::None,
                KdeMode::Client => KdeMode::Client,
                KdeMode::Server | _ => {
                    if self.titlebar_style.enabled {
                        KdeMode::Server
                    } else {
                        KdeMode::Client
                    }
                }
            }
        };
        let Some(entry) = self
            .kde_surface_decorations
            .get_mut(&surface_id)
            .filter(|entry| entry.resource == *decoration)
        else {
            return;
        };
        if entry.last_sent != Some(effective) || (request_changed && effective != requested) {
            decoration.mode(effective);
            entry.last_sent = Some(effective);
        }
    }

    fn release(&mut self, decoration: &OrgKdeKwinServerDecoration, surface: &super::WlSurface) {
        let surface_id = surface.id();
        let removed = self
            .kde_surface_decorations
            .get(&surface_id)
            .is_some_and(|entry| entry.resource == *decoration);
        if removed {
            self.kde_surface_decorations.remove(&surface_id);
            if self.windows.contains_key(&surface_id) {
                self.refresh_window_decoration(&surface_id, true);
            }
        }
    }
}
