use afar_core::wayland::{
    CompositorGestureEvent, ConfiguredOutput, InitialConfigure, KeyboardWindowOperation,
    LayoutError, LayoutView, OperationError, OperationOutcome, OutputLayoutId, SpaceId, SpaceKind,
    SwipeAxis, WaylandServer, Window, WindowId, WindowMode, WindowMove, WindowOperation,
    WindowPlacement,
};
use smithay::{
    backend::input::InputTime,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, Rectangle, Size},
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io,
    os::fd::BorrowedFd,
    rc::Rc,
};

use crate::config::{Pointer, Settings};

use crate::commands::{self, Command, Shortcut, Shortcuts};

mod control;
mod edge_scroll;
pub(crate) use control::ControlEffect;
mod layout;
mod navigation;
mod overview;
mod rules;
mod snap;
mod switching;

#[cfg(test)]
mod tests;

#[derive(Debug, Default)]
struct SwipeTrack {
    started_in_overview: bool,
    horizontal_steps: i32,
    vertical_active: bool,
}

pub(super) struct DesktopPolicy {
    last_mapping: u64,
    initial_rules: rules::InitialRules,
    shortcuts: Shortcuts,
    edge_scroll: edge_scroll::EdgeScroll,
    bounds: HashMap<OutputLayoutId, Rectangle<i32, Logical>>,
    recovery: Vec<WindowId>,
    switching: switching::Switching,
    overview: overview::Overview,
    gesture_swipe: Option<SwipeTrack>,
    snap: snap::Snap,
    settings: Rc<RefCell<Settings>>,
    pending_settings: Option<Settings>,
    default_keymap: smithay::input::keyboard::KeymapFile,
    keyboard_owner_busy: bool,
    configuration_revision: u64,
    configuration_rejection: RefCell<Option<afar_core::wayland::OutputScaleError>>,
    layout_pending: bool,
    layout: layout::Arrangement,
    tile_drop: Option<WindowMove>,
    spawns: std::collections::VecDeque<std::sync::Arc<[String]>>,
    last_hover_window: Option<WindowId>,
    quit_requested: bool,
}

impl DesktopPolicy {
    pub fn cursor_config(&self) -> crate::config::Cursor {
        self.settings.borrow().cursor.clone()
    }

    pub fn gpu_config(&self) -> crate::config::GpuConfig {
        self.settings.borrow().gpu.clone()
    }

    pub fn apply_gpu_settings(&mut self, next: Settings) -> bool {
        let changed = *self.settings.borrow() != next;
        *self.settings.borrow_mut() = next;
        if changed {
            self.configuration_revision = self
                .configuration_revision
                .checked_add(1)
                .expect("configuration revision exhausted");
        }
        changed
    }

    pub fn input_configuration(&self) -> std::sync::Arc<afar_core::backend::InputConfiguration> {
        self.settings.borrow().input.clone()
    }

    pub fn shortcut_settings(&self) -> Rc<RefCell<Settings>> {
        self.settings.clone()
    }

    pub fn runtime_shortcuts(&self) -> Rc<RefCell<crate::global_shortcuts::Registry>> {
        self.shortcuts.globals.clone()
    }

    pub fn shortcut_request(
        &self,
        request: afar_control::Request,
        responder: afar_control::Responder,
    ) -> io::Result<()> {
        self.shortcuts
            .globals
            .borrow_mut()
            .request(request, responder, &self.settings.borrow())
    }

    pub fn publish_shortcuts(
        &self,
        server: &WaylandServer,
        publisher: &afar_control::Publisher,
    ) -> io::Result<()> {
        self.shortcuts
            .globals
            .borrow_mut()
            .flush(server, &self.settings.borrow(), publisher)
    }

    pub fn publish_window_switcher(
        &mut self,
        server: &mut WaylandServer,
        publisher: &afar_control::Publisher,
    ) -> io::Result<bool> {
        self.switching.publish(server, publisher)
    }

    pub fn switcher_request(
        &mut self,
        server: &mut WaylandServer,
        publisher: &afar_control::Publisher,
        connection: u64,
        request: afar_control::Request,
    ) -> afar_control::Reply {
        self.switching
            .request(server, &self.shortcuts, publisher, connection, request)
    }
    pub fn new(server: &mut WaylandServer, settings: Settings) -> io::Result<Self> {
        let default_keymap = server.physical_keyboard_keymap();
        server.configure_keyboard(
            settings
                .keyboard
                .keymap
                .clone()
                .unwrap_or_else(|| default_keymap.clone()),
            settings.keyboard.repeat_rate,
            settings.keyboard.repeat_delay,
        );
        server.set_animations(settings.animations);
        server.set_appearance(settings.appearance);
        server.set_shadow(settings.shadow);
        server.set_magnetic_snap_distance(settings.pointer.snap_distance);
        server.set_touchpad_gestures(settings.gestures);
        server.set_hide_cursor_when_typing(settings.cursor.hide_when_typing);
        server.set_input_configuration(settings.input.clone());
        server.set_titlebar_style(settings.titlebar.clone());
        server.set_titlebar_overrides(titlebar_overrides(&settings));
        server.set_block_out_rules(block_out_rules(&settings));
        server.set_opacity_rules(opacity_rules(&settings));
        server.set_focus_color_rules(focus_color_rules(&settings));
        server.set_client_window_decorations(
            settings.layout.selected == crate::config::LayoutKind::Floating,
        );
        server.set_client_maximize_requests(
            settings.layout.selected == crate::config::LayoutKind::Floating,
        );
        server.set_floating_above_tiled(
            settings.layout.selected != crate::config::LayoutKind::Floating,
        );
        let settings = Rc::new(RefCell::new(settings));
        let pointer_settings = settings.clone();
        server.enable_virtual_pointer(move |server, button, time| {
            let settings = pointer_settings.borrow();
            pointer_press(server, button, time, &settings.pointer, settings.layout)
        });
        let mut layout = layout::Arrangement::default();
        layout.set_tabbed_rules(tabbed_rules(&settings.borrow()));
        let policy = Self {
            last_mapping: 0,
            initial_rules: rules::InitialRules::default(),
            shortcuts: Shortcuts::install(server, settings.clone())?,
            edge_scroll: edge_scroll::EdgeScroll::new()?,
            bounds: HashMap::new(),
            recovery: Vec::new(),
            switching: switching::Switching::default(),
            overview: overview::Overview::default(),
            gesture_swipe: None,
            snap: snap::Snap::default(),
            settings,
            pending_settings: None,
            default_keymap,
            keyboard_owner_busy: false,
            configuration_revision: 1,
            configuration_rejection: RefCell::new(None),
            layout_pending: false,
            layout,
            tile_drop: None,
            spawns: Default::default(),
            last_hover_window: None,
            quit_requested: false,
        };
        policy
            .configure_outputs(server)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Ok(policy)
    }

    pub fn configured_output(&self, name: &str) -> ConfiguredOutput {
        self.settings.borrow().configured_output(name)
    }

    pub fn configure_outputs(
        &self,
        server: &mut WaylandServer,
    ) -> Result<bool, afar_core::wayland::OutputScaleError> {
        server.configure_outputs(&self.settings.borrow().configured_outputs(server))
    }

    pub fn configure_outputs_on_attach(
        &self,
        server: &mut WaylandServer,
    ) -> Result<bool, afar_core::wayland::OutputScaleError> {
        let mut outputs = self.settings.borrow().configured_outputs(server);
        match server.configure_outputs(&outputs) {
            Err(afar_core::wayland::OutputScaleError::UnsupportedMode) => {
                for (name, entry) in &mut outputs {
                    if entry.mode.is_some() {
                        let single = [(name.clone(), *entry)].into();
                        if matches!(
                            server.validate_configured_outputs(&single),
                            Err(afar_core::wayland::OutputScaleError::UnsupportedMode)
                        ) {
                            log::warn!(
                                "Configured mode unavailable on {name}; keeping active connector mode"
                            );
                            entry.mode = None;
                        }
                    }
                }
                server.configure_outputs(&outputs)
            }
            other => other,
        }
    }

    pub fn take_configuration_rejection(&self) -> Option<afar_core::wayland::OutputScaleError> {
        self.configuration_rejection.borrow_mut().take()
    }

    pub fn configuration_revision(&self) -> u64 {
        self.configuration_revision
    }

    pub fn configuration_deferred(&self) -> bool {
        self.pending_settings.is_some()
    }

    pub fn discard_pending_configuration(&mut self) {
        self.pending_settings = None;
        self.configuration_rejection.borrow_mut().take();
    }

    pub fn offer_configuration(
        &mut self,
        server: &mut WaylandServer,
        settings: Settings,
    ) -> io::Result<bool> {
        self.configuration_rejection.borrow_mut().take();
        self.pending_settings = Some(settings);
        self.apply_configuration(server)
    }

    pub fn sync_screenshot(&self, server: &WaylandServer) {
        self.shortcuts.set_screenshot(server.screenshot_active());
    }

    pub(super) fn trigger_screenshot_region(&mut self, server: &mut WaylandServer) -> bool {
        let mut changed = false;
        if self.overview.is_active() {
            changed |= self.overview.close(server, &self.shortcuts);
        }
        if self.switching.is_active() {
            changed |= self.switching.cancel(server, &self.shortcuts);
        }
        if self.snap.picker_active() || self.snap.assist_active() {
            changed |= self.snap.cancel_overlays(server, &self.shortcuts);
        }
        if server.begin_screenshot_selection() {
            changed = true;
            self.sync_screenshot(server);
        }
        changed
    }

    pub(super) fn trigger_screenshot_screen(&mut self, server: &mut WaylandServer) -> bool {
        let mut changed = false;
        if self.overview.is_active() {
            changed |= self.overview.close(server, &self.shortcuts);
        }
        if self.switching.is_active() {
            changed |= self.switching.cancel(server, &self.shortcuts);
        }
        if self.snap.picker_active() || self.snap.assist_active() {
            changed |= self.snap.cancel_overlays(server, &self.shortcuts);
        }
        changed |= server.request_screen_screenshot(None);
        self.sync_screenshot(server);
        changed
    }

    pub(super) fn trigger_screenshot_window(
        &mut self,
        server: &mut WaylandServer,
        target: Option<&WindowId>,
    ) -> bool {
        let mut changed = false;
        if self.overview.is_active() {
            changed |= self.overview.close(server, &self.shortcuts);
        }
        if self.switching.is_active() {
            changed |= self.switching.cancel(server, &self.shortcuts);
        }
        if self.snap.picker_active() || self.snap.assist_active() {
            changed |= self.snap.cancel_overlays(server, &self.shortcuts);
        }
        changed |= server.request_window_screenshot(target);
        self.sync_screenshot(server);
        changed
    }

    pub fn set_keyboard_owner_busy(&mut self, busy: bool) {
        self.keyboard_owner_busy = busy;
    }

    fn apply_configuration(&mut self, server: &mut WaylandServer) -> io::Result<bool> {
        if self.pending_settings.is_none()
            || !server.input_active()
            || server.session_locked()
            || server.keyboard_handoff_pending()
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.screenshot_active()
            || server.touch_grabbed()
            || self.switching.is_active()
            || self.overview.is_active()
            || self.gesture_swipe.is_some()
        {
            return Ok(false);
        }
        if self.pending_settings.as_ref().unwrap().keyboard != self.settings.borrow().keyboard
            && (self.keyboard_owner_busy || !server.keyboard_configuration_ready())
        {
            return Ok(false);
        }
        let settings = self.pending_settings.take().unwrap();
        if settings == *self.settings.borrow() {
            self.settings.borrow_mut().update_source(&settings);
            return Ok(false);
        }
        let outputs = settings.configured_outputs(server);
        if let Err(error) = server.validate_configured_outputs(&outputs) {
            let message = format!("Output configuration rejected: {error}");
            log::warn!("{message}");
            *self.configuration_rejection.borrow_mut() = Some(error);
            return Ok(false);
        }
        // A completed pointer grab still has one drop decision belonging to
        // its original settings before the replacement can affect new gestures.
        self.finish_pointer_move(server);
        let tabbed = tabbed_rules(&settings);
        let previous_tabbed = tabbed_rules(&self.settings.borrow());
        if settings.layout != self.settings.borrow().layout {
            let progress = self.layout.configure(server, settings.layout);
            if progress != layout::Progress::Applied {
                self.pending_settings = Some(settings);
                return Ok(false);
            }
            for window in server
                .mapped_windows()
                .filter(|window| window.location().is_some())
            {
                if !self.recovery.contains(window.id()) {
                    self.recovery.push(window.id().clone());
                }
            }
        }
        server
            .configure_outputs(&outputs)
            .expect("output configuration was validated against the unchanged outputs");
        self.shortcuts.reconfigure(server)?;
        server.configure_keyboard(
            settings
                .keyboard
                .keymap
                .clone()
                .unwrap_or_else(|| self.default_keymap.clone()),
            settings.keyboard.repeat_rate,
            settings.keyboard.repeat_delay,
        );
        server.set_animations(settings.animations);
        server.set_appearance(settings.appearance);
        server.set_shadow(settings.shadow);
        server.set_magnetic_snap_distance(settings.pointer.snap_distance);
        server.set_touchpad_gestures(settings.gestures);
        server.set_hide_cursor_when_typing(settings.cursor.hide_when_typing);
        server.set_input_configuration(settings.input.clone());
        server.set_titlebar_style(settings.titlebar.clone());
        server.set_titlebar_overrides(titlebar_overrides(&settings));
        server.set_block_out_rules(block_out_rules(&settings));
        server.set_opacity_rules(opacity_rules(&settings));
        server.set_focus_color_rules(focus_color_rules(&settings));
        server.set_client_window_decorations(
            settings.layout.selected == crate::config::LayoutKind::Floating,
        );
        server.set_client_maximize_requests(
            settings.layout.selected == crate::config::LayoutKind::Floating,
        );
        server.set_floating_above_tiled(
            settings.layout.selected != crate::config::LayoutKind::Floating,
        );
        let portal_appearance = settings.effective_portal_appearance();
        *self.settings.borrow_mut() = settings;
        if let Some(channel) = &self.shortcuts.globals.borrow().portal_appearance {
            *channel.current.lock().unwrap() = portal_appearance;
            let _ = channel.wake.try_send(());
        }
        if tabbed != previous_tabbed {
            self.layout.set_tabbed_rules(tabbed);
            self.reconcile_layout(server);
        }
        self.configuration_revision = self
            .configuration_revision
            .checked_add(1)
            .expect("configuration revision exhausted");
        log::info!("Configuration reloaded");
        Ok(true)
    }

    pub fn pointer_press(&self, server: &mut WaylandServer, button: u32, time: InputTime) -> bool {
        let settings = self.settings.borrow();
        pointer_press(server, button, time, &settings.pointer, settings.layout)
    }

    pub fn pointer_motion(&mut self, server: &mut WaylandServer) {
        if !self.settings.borrow().pointer.focus_follows_mouse {
            self.last_hover_window = None;
            return;
        }
        if server.session_locked()
            || !server.input_active()
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.screenshot_active()
            || self.switching.is_active()
            || self.overview.is_active()
            || self.snap.picker_active()
            || self.snap.assist_active()
        {
            return;
        }
        let hovered = if !server.has_snap_dividers() {
            server.pointer_focus_window().cloned()
        } else {
            server
                .cursor_position()
                .and_then(|pos| server.window_under(pos))
                .map(|hit| hit.window)
        };
        if hovered == self.last_hover_window {
            return;
        }
        self.last_hover_window = hovered.clone();
        let Some(id) = hovered else {
            return;
        };
        if server.keyboard_focus() == Some(&id)
            || server
                .window(&id)
                .is_some_and(afar_core::wayland::Window::is_minimized)
        {
            return;
        }
        if server.focus_window_without_raising(&id) {
            self.recover_windows(server);
        }
    }

    pub fn edge_scroll_fd(&self) -> BorrowedFd<'_> {
        self.edge_scroll.fd()
    }

    pub fn repeat_fd(&self) -> BorrowedFd<'_> {
        self.shortcuts.repeat_fd()
    }

    pub fn sync_portal_session_lock(&self, locked: bool) {
        if let Some(channel) = &self.shortcuts.globals.borrow().portal_session_locked {
            channel.set_locked(locked);
        }
    }

    fn configure_pending_windows(&self, server: &mut WaylandServer) {
        let pending = server.pending_initial_configure_windows();
        if pending.is_empty() {
            return;
        }
        if server.outputs().len() == 0 {
            for id in pending {
                server.complete_initial_configure(&id, InitialConfigure::default());
            }
            return;
        }
        let settings = self.settings.borrow();
        let layout = settings.layout;
        let spaces = server.spaces();
        let mut pending_tiled: HashMap<(Option<SpaceId>, OutputLayoutId), usize> = HashMap::new();
        for id in pending {
            let proposal = (|| {
                let window = server.window(&id)?;
                if window.is_changing_mode() || server.is_agent_space(window.space()) {
                    return Some(InitialConfigure::default());
                }
                let rule = window
                    .parent()
                    .is_none()
                    .then(|| {
                        let app_id = window.app_id();
                        let title = window.title();
                        settings.matching_window_rule(app_id.as_deref(), title.as_deref())
                    })
                    .flatten();
                if rule
                    .as_ref()
                    .is_some_and(|rule| rule.open_fullscreen == Some(true) || rule.open_maximized == Some(true))
                {
                    return Some(InitialConfigure::default());
                }
                let cursor_output = server.cursor_position().and_then(|pos| {
                    server
                        .outputs()
                        .find_map(|(output, config)| config.bounds().contains(pos).then(|| output.downgrade()))
                });
                let target_output = rule
                    .as_ref()
                    .and_then(|rule| rule.open_on_output.as_deref())
                    .and_then(|name| server.output_by_name(name))
                    .or_else(|| {
                        rule.as_ref()
                            .is_some_and(|rule| rule.open_at_cursor == Some(true))
                            .then_some(cursor_output)
                            .flatten()
                    })
                    .or_else(|| {
                        window
                            .parent()
                            .and_then(|parent| server.window(parent))
                            .and_then(Window::output_identity)
                    })
                    .or_else(|| server.output_identity())?;
                let target_space = match rule.as_ref().and_then(|rule| rule.open_on_space) {
                    Some(slot) => spaces
                        .iter()
                        .find(|space| space.kind == SpaceKind::Interactive && space.slot == Some(slot))
                        .map(|space| space.id),
                    None => Some(window.space()),
                };
                let open_floating = rule.as_ref().and_then(|rule| {
                    if rule.sticky == Some(true)
                        || rule.open_at_cursor == Some(true)
                        || rule.scratchpad.as_ref().is_some_and(Option::is_some)
                    {
                        Some(true)
                    } else {
                        rule.open_floating
                    }
                });
                let auto_float = window.parent().is_none()
                    && open_floating != Some(false)
                    && (window.size_constraints().is_fixed_size() || window.prefers_floating());
                if layout.selected == crate::config::LayoutKind::Floating
                    || window.parent().is_some()
                    || open_floating == Some(true)
                    || auto_float
                {
                    let size = if open_floating == Some(true)
                        && let Some(configured) = rule.as_ref().and_then(|rule| rule.floating_size)
                        && let Some(work_area) = server
                            .layout_view()
                            .for_output(&target_output)
                            .and_then(|view| view.work_area())
                    {
                        let clamped = Size::from((
                            configured.w.min(work_area.size.w),
                            configured.h.min(work_area.size.h),
                        ));
                        Some(window.size_constraints().constrain(clamped))
                    } else {
                        None
                    };
                    return Some(InitialConfigure { size, tiled: false });
                }
                let output_id = server.output_layout_id(&target_output)?;
                let extra_pending = pending_tiled
                    .get(&(target_space, output_id.clone()))
                    .copied()
                    .unwrap_or(0);
                let column_width = rule.as_ref().and_then(|rule| rule.column_width);
                if let Some(size) = self.layout.initial_configure_size(
                    server,
                    layout,
                    window,
                    target_space,
                    &target_output,
                    column_width,
                    extra_pending,
                ) {
                    *pending_tiled
                        .entry((target_space, output_id))
                        .or_insert(0) += 1;
                    Some(InitialConfigure {
                        size: Some(size),
                        tiled: true,
                    })
                } else {
                    Some(InitialConfigure::default())
                }
            })()
            .unwrap_or_default();
            server.complete_initial_configure(&id, proposal);
        }
    }

    pub fn reconcile_windows(&mut self, server: &mut WaylandServer, active: bool) {
        self.shortcuts
            .globals
            .borrow_mut()
            .sync_wayland(server, &self.settings.borrow());
        self.configure_pending_windows(server);
        self.sync_portal_session_lock(server.session_locked());
        self.switching.reconcile(server, &self.shortcuts);
        self.snap.refresh(
            server,
            &self.shortcuts,
            self.switching.recent_order(),
            self.switching.is_active() || self.overview.is_active(),
        );
        self.initial_rules.observe(server, &self.settings.borrow());
        if server.outputs().len() == 0 {
            self.bounds.clear();
            self.recovery.clear();
            return;
        }
        self.finish_pointer_move(server);
        self.layout
            .update_drop_preview(server, self.settings.borrow().layout, true);
        let active_space = server.active_space();
        let mut next_mapping = self.last_mapping;
        let mut focus = Vec::new();
        let mut initialized = Vec::new();
        let mut widths = Vec::new();
        let mut restored = Vec::new();
        let mut initial_spaces = Vec::new();
        let mut initial_outputs = Vec::new();
        let mut initial_actions = Vec::new();
        let mut newly_placed = Vec::new();
        let cursor = server.cursor_position();
        let output_bounds: Vec<_> = server
            .outputs()
            .map(|(output, config)| (output.downgrade(), config.bounds()))
            .collect();
        let cursor_output = cursor.and_then(|pos| {
            output_bounds
                .iter()
                .find_map(|(output, bounds)| bounds.contains(pos).then(|| output.clone()))
        });
        if !server.session_locked() {
            let pre_moves: Vec<_> = {
                let view = server.layout_view();
                view.windows()
                    .filter_map(|window| {
                        let rule = self.initial_rules.placement(window)?;
                        if rule.open_at_cursor != Some(true)
                            || view.session_window_placement(window.id()).is_some()
                        {
                            return None;
                        }
                        let target = if let Some(name) = rule.open_on_output.as_deref() {
                            server.output_by_name(name)?
                        } else {
                            cursor_output.clone()?
                        };
                        (window.output_identity().as_ref() != Some(&target))
                            .then(|| (window.id().clone(), target))
                    })
                    .collect()
            };
            for (id, target) in pre_moves {
                let _ = server.move_window_to_output(&id, &target);
            }
        }
        let result = server.arrange_windows(|view| {
            let mut placements = Vec::new();
            let mut staged = HashMap::new();
            for window in view.windows().filter(|window| {
                window.mapping_order().unwrap() > self.last_mapping
                    || window.location().is_none()
                    || self.initial_rules.placement(window).is_some()
            }) {
                let Some(bounds) = window_work_area(view, window) else {
                    continue;
                };
                let is_new = window.mapping_order().unwrap() > self.last_mapping
                    || window.location().is_none();
                if window.location().is_none() {
                    newly_placed.push(window.id().clone());
                }
                next_mapping = next_mapping.max(window.mapping_order().unwrap());
                let initial = self.initial_rules.placement(window);
                if let Some(rule) = initial.as_ref() {
                    initialized.push(window.mapping().unwrap());
                    if rule.always_on_top.is_some()
                        || rule.sticky.is_some()
                        || rule.scratchpad.as_ref().is_some_and(Option::is_some)
                        || rule.open_maximized == Some(true)
                        || rule.open_fullscreen == Some(true)
                    {
                        initial_actions.push((
                            window.id().clone(),
                            rule.always_on_top,
                            rule.sticky,
                            rule.scratchpad.clone().flatten(),
                            rule.open_maximized,
                            rule.open_fullscreen,
                        ));
                    }
                    if self.settings.borrow().layout.selected
                        == crate::config::LayoutKind::Scrolling
                        && let Some(width) = rule.column_width
                    {
                        widths.push((window.mapping().unwrap(), width));
                    }
                }
                let restore = view.session_window_placement(window.id());
                if restore.is_none()
                    && let Some(slot) = initial.as_ref().and_then(|rule| rule.open_on_space)
                {
                    initial_spaces.push((window.id().clone(), slot));
                }
                if restore.is_none()
                    && let Some(output_name) = initial
                        .as_ref()
                        .and_then(|rule| rule.open_on_output.clone())
                {
                    initial_outputs.push((window.id().clone(), output_name));
                }
                let saved = restore.filter(|placement| {
                    window.parent().is_none()
                        && (placement.overrides_layout()
                            || self.settings.borrow().layout.selected
                                == crate::config::LayoutKind::Floating)
                });
                let open_floating = initial.as_ref().and_then(|rule| {
                    if rule.sticky == Some(true)
                        || rule.open_at_cursor == Some(true)
                        || rule.scratchpad.as_ref().is_some_and(Option::is_some)
                    {
                        Some(true)
                    } else {
                        rule.open_floating
                    }
                });
                let auto_float = window.location().is_none()
                    && window.parent().is_none()
                    && open_floating != Some(false)
                    && (window.size_constraints().is_fixed_size() || window.prefers_floating());
                if let Some(placement) = saved {
                    let mut geometry = placement.geometry(bounds);
                    geometry.size = window.size_constraints().constrain(geometry.size);
                    let requested = (i64::from(geometry.loc.x), i64::from(geometry.loc.y)).into();
                    geometry.loc = reachable_position(bounds, geometry.size, requested);
                    staged.insert(window.id(), geometry.loc);
                    let target = window.mapping().unwrap();
                    placements.push(if placement.overrides_layout() {
                        WindowPlacement::FloatingOverride {
                            target,
                            geometry: Some(geometry),
                        }
                    } else {
                        WindowPlacement::Floating {
                            target,
                            location: geometry.loc,
                            size: Some(geometry.size),
                        }
                    });
                } else if open_floating == Some(true) || auto_float {
                    let cursor_anchor = (initial.as_ref().and_then(|rule| rule.open_at_cursor)
                        == Some(true))
                    .then_some(cursor)
                    .flatten()
                    .filter(|pos| {
                        window.output_identity().is_some_and(|identity| {
                            output_bounds
                                .iter()
                                .any(|(output, rect)| *output == identity && rect.contains(*pos))
                        })
                    });
                    let geometry = control::floating_geometry(
                        window,
                        bounds,
                        initial.as_ref().and_then(|rule| rule.floating_size),
                        cursor_anchor,
                    );
                    staged.insert(
                        window.id(),
                        window.location_for_placement(geometry.loc).unwrap(),
                    );
                    placements.push(WindowPlacement::FloatingOverride {
                        target: window.mapping().unwrap(),
                        geometry: Some(geometry),
                    });
                } else if open_floating == Some(false) && !is_new && window.has_floating_override()
                {
                    placements.push(WindowPlacement::FloatingOverride {
                        target: window.mapping().unwrap(),
                        geometry: None,
                    });
                } else if window.location().is_none() {
                    let size = window.geometry().unwrap().size;
                    let requested = if let Some(loc) = window.x11_requested_location() {
                        (i64::from(loc.x), i64::from(loc.y)).into()
                    } else {
                        let reference = window
                            .parent()
                            .and_then(|parent| view.window(parent))
                            .and_then(|parent| {
                                let location = parent
                                    .location()
                                    .or_else(|| staged.get(parent.id()).copied())?;
                                Some(Rectangle::new(location, parent.geometry()?.size))
                            })
                            .unwrap_or(bounds);
                        (
                            i64::from(reference.loc.x)
                                + (i64::from(reference.size.w) - i64::from(size.w)).div_euclid(2),
                            i64::from(reference.loc.y)
                                + (i64::from(reference.size.h) - i64::from(size.h)).div_euclid(2),
                        )
                            .into()
                    };
                    let location = reachable_position(bounds, size, requested);
                    staged.insert(
                        window.id(),
                        window.location_for_placement(location).unwrap(),
                    );
                    placements.push(WindowPlacement::Floating {
                        target: window.mapping().unwrap(),
                        location,
                        size: None,
                    });
                }
                if active
                    && !window.is_minimized()
                    && (is_new
                        || initial.as_ref().and_then(|rule| rule.focus_on_open) == Some(true))
                    && self.initial_rules.allows_focus(window)
                {
                    focus.push((
                        window.id().clone(),
                        self.initial_rules.explicit_focus_on_open(window),
                    ));
                }
                if restore.is_some() {
                    restored.push(window.id().clone());
                }
            }
            placements
        });
        if !accepted_layout(result) {
            return;
        }
        for id in restored {
            server.finish_session_window_placement(&id);
        }
        let agent_unplaced: Vec<_> = server
            .mapped_windows()
            .filter(|window| window.location().is_none() && server.is_agent_space(window.space()))
            .map(|window| (window.id().clone(), window.space()))
            .collect();
        for (id, space) in agent_unplaced {
            if let Some(config) = server.agent_space_configuration(space) {
                let area: Size<i32, Logical> = config.bounds().size.to_i32_round();
                let win_size: Size<i32, Logical> = server
                    .window(&id)
                    .and_then(|w| w.geometry())
                    .map_or(Size::from((64, 64)), |g| g.size);
                let clamp_loc = |requested: Point<i32, Logical>| {
                    Point::from((
                        requested.x.clamp(0, (area.w - win_size.w).max(0)),
                        requested.y.clamp(0, (area.h - win_size.h).max(0)),
                    ))
                };
                let parent_centered = server
                    .window(&id)
                    .and_then(|w| w.parent().cloned())
                    .and_then(|parent_id| server.window(&parent_id))
                    .filter(|parent| parent.is_mapped() && parent.space() == space)
                    .and_then(|parent| parent.location().zip(parent.geometry()))
                    .map(|(p_loc, p_geom)| {
                        clamp_loc(
                            p_loc
                                + Point::from((
                                    (p_geom.size.w - win_size.w) / 2,
                                    (p_geom.size.h - win_size.h) / 2,
                                )),
                        )
                    });
                let loc = parent_centered.unwrap_or_else(|| {
                    let count = server
                        .mapped_windows()
                        .filter(|window| window.space() == space && window.location().is_some())
                        .count() as i32;
                    let step = (count % 6) * 24;
                    clamp_loc(Point::from((step, step)))
                });
                if server.place_window(&id, loc) {
                    server.agent_space_focus_window(space, Some(&id));
                }
            }
        }
        for (id, slot) in initial_spaces {
            if let Some(dest) = server.ensure_interactive_space(slot)
                && server.window(&id).is_some_and(|w| w.space() != dest)
            {
                let _ = server.move_window_to_space(&id, dest);
            }
        }
        for (id, output_name) in initial_outputs {
            if let Some(target) = server.output_by_name(&output_name) {
                let _ = server.move_window_to_output(&id, &target);
            }
        }
        self.initial_rules.placed(&initialized);
        self.layout.initialize_widths(server, &widths);
        if !self.reconcile_layout(server) {
            return;
        }
        for id in &newly_placed {
            server.settle_initial_position_motion(id);
        }
        self.last_mapping = next_mapping;
        for (id, always_on_top, sticky, scratchpad, open_maximized, open_fullscreen) in
            initial_actions
        {
            if let Some(enabled) = always_on_top {
                let _ = server
                    .execute_window_operation(&id, WindowOperation::SetAlwaysOnTop(Some(enabled)));
            }
            if let Some(enabled) = sticky {
                let _ =
                    server.execute_window_operation(&id, WindowOperation::SetSticky(Some(enabled)));
            }
            if let Some(name) = scratchpad {
                let _ = server.set_window_scratchpad(&id, Some(&name));
            }
            if server
                .window(&id)
                .is_some_and(|w| w.mode() == afar_core::wayland::WindowMode::Normal)
            {
                if open_fullscreen == Some(true) {
                    commands::execute(
                        server,
                        Command::Mode(id, afar_core::wayland::WindowModeAction::SetFullscreen(true)),
                    );
                } else if open_maximized == Some(true) {
                    commands::execute(
                        server,
                        Command::Mode(id, afar_core::wayland::WindowModeAction::SetMaximized(true)),
                    );
                }
            }
        }
        for (id, explicit_focus) in focus {
            let same_space = server.window(&id).is_some_and(|window| {
                window.space() == active_space && !server.window_scratchpad_hidden(&id)
            });
            if same_space || explicit_focus == Some(true) {
                commands::execute(server, Command::Focus(id));
            }
        }
        if server.active_space() != active_space {
            let _ = self.reconcile_layout(server);
        }
        let view = server.layout_view();
        self.bounds.retain(|id, _| {
            server.outputs().any(|(output, _)| {
                server.output_layout_id(&output.downgrade()).as_ref() == Some(id)
            })
        });
        let mut changed_outputs = HashSet::new();
        for (output, _) in server.outputs() {
            let identity = output.downgrade();
            let area = view.for_output(&identity).unwrap().work_area().unwrap();
            let id = server.output_layout_id(&identity).unwrap();
            if self.bounds.insert(id, area) != Some(area) {
                changed_outputs.insert(identity);
            }
        }
        self.recovery.retain(|id| {
            server
                .window(id)
                .is_some_and(|window| window.is_mapped() && window.location().is_some())
        });
        for window in server.mapped_windows().filter(|window| {
            window.location().is_some()
                && window
                    .output_identity()
                    .is_some_and(|output| changed_outputs.contains(&output))
        }) {
            if !self.recovery.contains(window.id()) {
                self.recovery.push(window.id().clone());
            }
        }
        for window in server.mapped_windows().filter(|window| {
            window.has_floating_override()
                && window.parent().is_none()
                && window.location().is_some()
        }) {
            if !self.recovery.contains(window.id()) {
                self.recovery.push(window.id().clone());
            }
        }
        self.recover_windows(server);
        if active && !server.has_keyboard_focus() {
            let active_space = server.active_space();
            let candidates: Vec<_> = server
                .stacked_windows()
                .filter(|window| {
                    window.space() == active_space
                        && !window.is_minimized()
                        && !server.window_scratchpad_hidden(window.id())
                        && self.initial_rules.allows_focus(window)
                })
                .map(|window| window.id().clone())
                .collect();
            for id in candidates {
                commands::execute(server, Command::Focus(id));
                if server.keyboard_focus().is_some() {
                    break;
                }
            }
        }
        if active && let Some(target) = server.take_activation_request() {
            commands::execute(server, Command::Focus(target));
        }
        for meta in server.agent_spaces_meta() {
            if let Some(target) = server.take_agent_activation_request(meta.id) {
                server.agent_space_focus_window(meta.id, Some(&target));
            }
        }
        self.reveal_focus(server);
        self.switching.refresh(server, &self.shortcuts);
        self.overview
            .reconcile(server, &self.shortcuts, self.switching.recent_order());
        self.overview.refresh(server, &self.shortcuts);
        self.snap.refresh(
            server,
            &self.shortcuts,
            self.switching.recent_order(),
            self.switching.is_active() || self.overview.is_active(),
        );
    }

    pub fn recover_windows(&mut self, server: &mut WaylandServer) {
        self.finish_pointer_move(server);
        if self.layout_pending {
            self.reconcile_layout(server);
        }
        if let Some((target, _)) = server.keyboard_window_interaction()
            && !self.recovery.contains(target)
        {
            self.recovery.push(target.clone());
        }
        if server.pointer_grabbed() || server.touch_grabbed() {
            return;
        }
        self.normalize_keyboard_move(server);
        if self.recovery.is_empty() || server.window_interacting() {
            return;
        }
        let mut completed = HashSet::new();
        let result = server.arrange_windows(|view| {
            let mut placements = Vec::new();
            for id in &self.recovery {
                let Some(window) = view.window(id).filter(|window| window.location().is_some())
                else {
                    completed.insert(id.clone());
                    continue;
                };
                if self.settings.borrow().layout.selected == crate::config::LayoutKind::Scrolling
                    && window.parent().is_some()
                {
                    let mut parent = window.parent().and_then(|id| view.window(id));
                    while let Some(ancestor) = parent
                        && ancestor.parent().is_some()
                    {
                        parent = ancestor.parent().and_then(|id| view.window(id));
                    }
                    if parent.is_some_and(|parent| parent.tiled_geometry().is_some()) {
                        completed.insert(id.clone());
                        continue;
                    }
                }
                if window.is_minimized()
                    || window.tiled_geometry().is_some()
                    || window.mode() != WindowMode::Normal
                    || window.is_resizing()
                    || window.is_changing_mode()
                {
                    continue;
                }
                let Some(bounds) = window_work_area(view, window) else {
                    continue;
                };
                let current = window.location().unwrap();
                let requested = window.floating_recovery_location().unwrap();
                let position = reachable_position(
                    bounds,
                    window.geometry().unwrap().size,
                    (i64::from(requested.x), i64::from(requested.y)).into(),
                );
                if position != current {
                    log::info!(target: "afar::layout", "Floating position recovery target={id:?} requested={requested:?} committed_size={:?} current={current:?} corrected={position:?}", window.geometry().unwrap().size);
                    placements.push(WindowPlacement::RecoverFloating {
                        target: window.mapping().unwrap(),
                        location: position,
                    });
                }
                completed.insert(id.clone());
            }
            placements
        });
        if accepted_layout(result) {
            self.recovery.retain(|id| !completed.contains(id));
        }
    }

    fn reconcile_layout(&mut self, server: &mut WaylandServer) -> bool {
        let selected = self.settings.borrow().layout;
        if selected.selected == crate::config::LayoutKind::Floating && !self.layout_pending {
            return true;
        }
        let progress = self.layout.apply(server, selected);
        self.layout_pending = progress != layout::Progress::Applied;
        if progress != layout::Progress::Input {
            for window in server
                .mapped_windows()
                .filter(|window| window.is_constraint_floating())
            {
                if !self.recovery.contains(window.id()) {
                    self.recovery.push(window.id().clone());
                }
            }
        }
        progress != layout::Progress::Input
    }

    fn finish_pointer_move(&mut self, server: &mut WaylandServer) -> bool {
        let pointer = self.settings.borrow().pointer.clone();
        let completed = if let Some(drop) = server.take_window_move_drop() {
            let window = server.window(&drop.window).unwrap();
            if window.tiled_geometry().is_some() {
                self.tile_drop = Some(drop);
            } else if !self.snap.drop(
                server,
                &drop,
                &pointer,
                &self.shortcuts,
                self.switching.recent_order(),
            ) {
                self.maximize_floating_drop(server, drop);
            }
            true
        } else {
            self.snap.track_drag(server, &self.shortcuts, &pointer)
        };
        let Some(drop) = self.tile_drop.take() else {
            return completed;
        };
        let mapping = drop.mapping();
        let Some(window) = server.window(mapping.id()).filter(|window| {
            window.mapping().as_ref() == Some(&mapping)
                && window.tiled_geometry().is_some()
                && !window.is_minimized()
        }) else {
            return completed;
        };
        // A release can precede the client's acknowledged restore buffer.
        if window.is_changing_mode() {
            self.tile_drop = Some(drop);
            return completed;
        }
        if window.mode() != WindowMode::Normal
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.screenshot_active()
            || server.touch_grabbed()
        {
            return completed;
        }
        let output = window.output_identity();
        let delta = drop.location - drop.start;
        if delta.x.abs().max(delta.y.abs()) >= 8. {
            let selected = self.settings.borrow().layout;
            if selected.selected == crate::config::LayoutKind::Scrolling {
                let result = self.layout.drop_window(server, selected, &drop);
                log::info!(target: "afar::layout", "Scrolling drop target={mapping:?} result={result:?}");
            } else {
                let target = server
                    .mapped_windows()
                    .find(|window| {
                        window.id() != &drop.window
                            && window.output_identity() == output
                            && !window.is_minimized()
                            && window.mode() == WindowMode::Normal
                            && !window.is_changing_mode()
                            && window
                                .tiled_geometry()
                                .is_some_and(|slot| slot.to_f64().contains(drop.location))
                    })
                    .map(|window| window.id().clone());
                if let Some(target) = target {
                    self.layout
                        .swap(server, self.settings.borrow().layout, &drop.window, &target);
                }
            }
        }
        self.layout_pending = true;
        true
    }

    fn maximize_floating_drop(&mut self, server: &mut WaylandServer, drop: WindowMove) {
        if !self.settings.borrow().pointer.top_edge_maximize
            || server.pointer_grabbed()
            || server.screenshot_active()
            || server.touch_grabbed()
            || server.window_interacting()
        {
            return;
        }
        let Some(output) = server
            .window(&drop.window)
            .and_then(Window::output_identity)
        else {
            return;
        };
        let Some(bounds) = server.outputs().find_map(|(identity, configuration)| {
            (identity == &output).then(|| configuration.bounds())
        }) else {
            return;
        };
        let delta = drop.location - drop.start;
        if !bounds.contains(drop.location)
            || drop.location.y
                >= bounds.loc.y + f64::from(self.settings.borrow().pointer.edge_threshold)
            || delta.x.abs().max(delta.y.abs()) < 8.
        {
            return;
        }
        if commands::execute(
            server,
            Command::Mode(
                drop.window.clone(),
                afar_core::wayland::WindowModeAction::SetMaximized(true),
            ),
        ) && !self.recovery.contains(&drop.window)
        {
            self.recovery.push(drop.window);
        }
    }

    fn normalize_keyboard_move(&self, server: &mut WaylandServer) {
        let Some((target, KeyboardWindowOperation::Move)) = server.keyboard_window_interaction()
        else {
            return;
        };
        let window = server.window(target).unwrap();
        if window.mode() != WindowMode::Normal || window.is_changing_mode() {
            return;
        }
        let Some(bounds) = window_work_area(&server.layout_view(), window) else {
            return;
        };
        let current = window.location().unwrap();
        let position = reachable_position(
            bounds,
            window.geometry().unwrap().size,
            (i64::from(current.x), i64::from(current.y)).into(),
        );
        if position != current {
            commands::execute(
                server,
                Command::KeyboardInteractionStep {
                    target: target.clone(),
                    delta: movement_delta(current, position),
                },
            );
        }
    }

    fn reveal_focus(&mut self, server: &mut WaylandServer) -> bool {
        if self.settings.borrow().layout.selected != crate::config::LayoutKind::Scrolling
            || server.output_work_area().is_none()
            || !self.layout.focus_changed(server)
        {
            return false;
        }
        self.reconcile_layout(server)
    }

    fn update_layout_resize(&mut self, server: &mut WaylandServer) -> bool {
        let changed = self
            .layout
            .update_resize(server, self.settings.borrow().layout);
        self.layout_pending |= changed;
        changed
    }

    pub fn take_quit_requested(&mut self) -> bool {
        std::mem::take(&mut self.quit_requested)
    }

    pub fn dispatch_shortcuts(&mut self, server: &mut WaylandServer) -> io::Result<bool> {
        self.sync_portal_session_lock(server.session_locked());
        let mut changed = self.finish_pointer_move(server);
        self.sync_screenshot(server);
        changed |= self.snap.refresh(
            server,
            &self.shortcuts,
            self.switching.recent_order(),
            self.switching.is_active() || self.overview.is_active(),
        );
        changed |= self
            .snap
            .press(server, &self.shortcuts, self.switching.recent_order());
        changed |= self.switching.refresh(server, &self.shortcuts);
        changed |= self.overview.refresh(server, &self.shortcuts);
        changed |= self.dispatch_gestures(server);
        changed |= self.update_layout_resize(server);
        changed |= self.apply_configuration(server)?;
        self.shortcuts
            .globals
            .borrow_mut()
            .sync_wayland(server, &self.settings.borrow());
        let focus_before = server.keyboard_focus().cloned();
        let output_before = server.output_identity();
        let overlay_before = self.switching.is_active() || self.overview.is_active();
        let mut shortcut_ran = false;
        while let Some(invocation) = self.shortcuts.next(server)? {
            let (operation, target) = match invocation {
                commands::Invocation::Global { binding, key } => {
                    self.shortcuts
                        .globals
                        .borrow_mut()
                        .activate(binding, key, server);
                    continue;
                }
                invocation => {
                    shortcut_ran = true;
                    match invocation {
                        commands::Invocation::Global { .. } => unreachable!(),
                commands::Invocation::Spawn {
                    argv,
                    allow_when_locked,
                } => {
                    match Self::prepare_spawn(server, argv, false, allow_when_locked) {
                        Ok(argv) if self.spawns.len() < crate::launch::REQUEST_LIMIT => {
                            self.spawns.push_back(argv)
                        }
                        Ok(_) => log::warn!("Application launch queue is full"),
                        Err(error) => log::warn!("Application launch rejected: {error:?}"),
                    }
                    continue;
                }
                commands::Invocation::Quit => {
                    if !server.session_locked() {
                        self.quit_requested = true;
                    }
                    continue;
                }
                commands::Invocation::Window {
                    operation, target, ..
                } => (operation, target),
                commands::Invocation::Focus { origin, direction } => {
                    if server.pointer_data_drag().is_some()
                        && self.settings.borrow().layout.selected
                            == crate::config::LayoutKind::Scrolling
                        && matches!(
                            direction,
                            commands::Direction::Left | commands::Direction::Right
                        )
                    {
                        changed |= self.layout.step_scrolling_drag(
                            server,
                            self.settings.borrow().layout,
                            direction,
                        );
                    } else if let Some(target) = origin.and_then(|origin| {
                        self.layout.focus_target(
                            server,
                            self.settings.borrow().layout,
                            &origin,
                            direction,
                        )
                    }) {
                        changed |= commands::execute(server, Command::Focus(target));
                    }
                    continue;
                }
                commands::Invocation::Switch {
                    origin, previous, ..
                } => {
                    if self.overview.is_active() {
                        changed |= self.overview.close(server, &self.shortcuts);
                    }
                    let wrap = self.settings.borrow().switcher.wrap;
                    changed |= self
                        .switching
                        .step(server, origin, previous, wrap, &self.shortcuts);
                    continue;
                }
                commands::Invocation::ToggleOverview => {
                    if !self.overview.is_active() {
                        if self.switching.is_active() {
                            changed |= self.switching.cancel(server, &self.shortcuts);
                        }
                        if self.snap.picker_active() || self.snap.assist_active() {
                            changed |= self.snap.cancel_overlays(server, &self.shortcuts);
                        }
                    }
                    changed |= self.overview.toggle(
                        server,
                        &self.shortcuts,
                        self.switching.recent_order(),
                    );
                    continue;
                }
                commands::Invocation::ScreenshotRegion => {
                    if !server.session_locked() {
                        changed |= self.trigger_screenshot_region(server);
                    }
                    continue;
                }
                commands::Invocation::ScreenshotScreen => {
                    if !server.session_locked() {
                        changed |= self.trigger_screenshot_screen(server);
                    }
                    continue;
                }
                commands::Invocation::ScreenshotWindow => {
                    if !server.session_locked() {
                        changed |= self.trigger_screenshot_window(server, None);
                    }
                    continue;
                }
                commands::Invocation::ScreenshotConfirm => {
                    changed |= server.confirm_screenshot_selection();
                    self.sync_screenshot(server);
                    continue;
                }
                commands::Invocation::ScreenshotCancel => {
                    changed |= server.cancel_screenshot_selection();
                    self.sync_screenshot(server);
                    continue;
                }
                commands::Invocation::Overview(key) => {
                    changed |= self.overview.key(server, key, &self.shortcuts);
                    continue;
                }
                commands::Invocation::SwitchSelect(index) => {
                    changed |= self.switching.select_index(server, index);
                    continue;
                }
                commands::Invocation::ConfirmSwitch => {
                    changed |= self.switching.confirm_selected(server, &self.shortcuts);
                    continue;
                }
                commands::Invocation::CancelSwitch => {
                    changed |= self.switching.cancel(server, &self.shortcuts);
                    continue;
                }
                commands::Invocation::Snap(key) => {
                    changed |=
                        self.snap
                            .key(server, key, &self.shortcuts, self.switching.recent_order());
                    continue;
                }
                commands::Invocation::SnapAssist(key) => {
                    changed |= self.snap.assist_key(
                        server,
                        key,
                        &self.shortcuts,
                        self.switching.recent_order(),
                    );
                    continue;
                }
                commands::Invocation::Cycle { origin, previous } => {
                    changed |= self
                        .cycle_focus(server, origin.as_ref(), previous)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                    continue;
                }
                commands::Invocation::SwitchSpace(slot) => {
                    let target = server.ensure_interactive_space(slot);
                    changed |= self.switch_to_space(server, target);
                    continue;
                }
                commands::Invocation::StepSpace { previous } => {
                    let target = server.step_interactive_space(previous);
                    changed |= self.switch_to_space(server, target);
                    continue;
                }
                commands::Invocation::FocusOutput(target) => {
                    if let Some(output) = resolve_output_target(server, None, &target) {
                        changed |= server.focus_output(&output);
                    }
                    continue;
                }
                commands::Invocation::WindowMoveToOutput { target, output } => {
                    let origin = server
                        .window(&target)
                        .and_then(|window| window.output_name())
                        .and_then(|name| server.output_by_name(&name));
                    if let Some(dest) = resolve_output_target(server, origin, &output)
                        && server.move_window_to_output(&target, &dest)
                    {
                        changed = true;
                        self.layout_pending = true;
                        changed |= self.reconcile_layout(server);
                    }
                    continue;
                }
                commands::Invocation::ToggleScratchpad(name) => {
                    if self.overview.is_active() {
                        changed |= self.overview.close(server, &self.shortcuts);
                    }
                    if self.switching.is_active() {
                        changed |= self.switching.cancel(server, &self.shortcuts);
                    }
                    if self.snap.picker_active() || self.snap.assist_active() {
                        changed |= self.snap.cancel_overlays(server, &self.shortcuts);
                    }
                    if server.toggle_scratchpad(&name) {
                        changed = true;
                        self.layout_pending = true;
                        changed |= self.reconcile_layout(server);
                    }
                    continue;
                }
                commands::Invocation::WindowToggleScratchpad { target, name } => {
                    let already = server.window_scratchpad(&target) == Some(name.as_ref());
                    if !already {
                        let _ = self.request_floating(server, &target, Some(true));
                    }
                    if server
                        .toggle_window_scratchpad(&target, &name)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged)
                    {
                        changed = true;
                        self.layout_pending = true;
                        changed |= self.reconcile_layout(server);
                    }
                    continue;
                }
                commands::Invocation::TriggerGlobalShortcut {
                    app_id,
                    id,
                    modifiers,
                    key,
                } => {
                    self.shortcuts
                        .globals
                        .borrow_mut()
                        .activate_wayland_trigger(&app_id, &id, modifiers, key, server);
                    continue;
                }
                commands::Invocation::DetachAgentView => {
                    changed |= server
                        .set_agent_view(None, afar_core::wayland::AgentViewMode::Detached, false)
                        .is_ok_and(|view| view.is_none());
                    continue;
                }
                    }
                }
            };
            match operation {
                Shortcut::SnapPicker => {
                    changed |= self
                        .request_snap_picker(server, &target)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::ToggleFloating | Shortcut::SetFloating(_) => {
                    let enabled = match operation {
                        Shortcut::SetFloating(enabled) => Some(enabled),
                        _ => None,
                    };
                    changed |= self
                        .request_floating(server, &target, enabled)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::KeyboardOperation(operation) => {
                    let command = if operation == KeyboardWindowOperation::Resize
                        && let Some(slot) = server
                            .window(&target)
                            .and_then(|window| window.tiled_geometry())
                        && let Some(area) = server
                            .window(&target)
                            .and_then(|window| window_work_area(&server.layout_view(), window))
                            .and_then(|area| self.settings.borrow().layout.area(area))
                    {
                        Command::KeyboardResize {
                            target: target.clone(),
                            edge: if self.settings.borrow().layout.selected
                                == crate::config::LayoutKind::Scrolling
                            {
                                ResizeEdge::BottomRight
                            } else {
                                tiled_resize_edge(
                                    area,
                                    slot,
                                    (f64::from(slot.size.w) / 2., f64::from(slot.size.h) / 2.)
                                        .into(),
                                )
                            },
                        }
                    } else {
                        Command::KeyboardInteraction {
                            target: target.clone(),
                            operation,
                        }
                    };
                    if commands::execute(server, command) {
                        changed = true;
                        if !self.recovery.contains(&target) {
                            self.recovery.push(target);
                        }
                    }
                }
                Shortcut::FinishKeyboardOperation => {
                    changed |=
                        commands::execute(server, Command::FinishKeyboardInteraction(target));
                }
                Shortcut::KeyboardStep(mut delta) => {
                    let Some((id, operation)) = server.keyboard_window_interaction() else {
                        continue;
                    };
                    if *id != target {
                        continue;
                    }
                    if operation == KeyboardWindowOperation::Move
                        && server.window(&target).unwrap().mode() == WindowMode::Normal
                        && !server.window(&target).unwrap().is_changing_mode()
                    {
                        let window = server.window(&target).unwrap();
                        let (Some(bounds), Some(current), Some(geometry)) = (
                            window_work_area(&server.layout_view(), window),
                            window.location(),
                            window.geometry(),
                        ) else {
                            continue;
                        };
                        let requested = (
                            i64::from(current.x) + i64::from(delta.x),
                            i64::from(current.y) + i64::from(delta.y),
                        )
                            .into();
                        let position = reachable_position(bounds, geometry.size, requested);
                        delta = movement_delta(current, position);
                    }
                    changed |= commands::execute(
                        server,
                        Command::KeyboardInteractionStep { target, delta },
                    );
                }
                Shortcut::Focus(direction) => {
                    if let Some(target) = self.layout.focus_target(
                        server,
                        self.settings.borrow().layout,
                        &target,
                        direction,
                    ) {
                        changed |= commands::execute(server, Command::Focus(target));
                    }
                }
                Shortcut::Reorder(_)
                | Shortcut::Join(_)
                | Shortcut::Split(_)
                | Shortcut::ToggleFullWidth
                | Shortcut::Tabbed(_)
                | Shortcut::CycleWidth
                | Shortcut::CenterColumn => {
                    let operation = match operation {
                        Shortcut::Reorder(direction) => layout::LayoutOperation::Move(direction),
                        Shortcut::Join(direction) => layout::LayoutOperation::Join(direction),
                        Shortcut::Split(direction) => layout::LayoutOperation::Split(direction),
                        Shortcut::CenterColumn => layout::LayoutOperation::CenterColumn,
                        Shortcut::CycleWidth => layout::LayoutOperation::CycleWidth,
                        Shortcut::ToggleFullWidth => layout::LayoutOperation::ToggleFullWidth,
                        Shortcut::Tabbed(enabled) => layout::LayoutOperation::Tabbed(enabled),
                        _ => unreachable!(),
                    };
                    changed |= self
                        .request_layout(server, &target, operation)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::ReleasePointer => {
                    changed |= commands::execute(server, Command::ReleasePointer(target));
                }
                Shortcut::Resize(delta) => {
                    changed |= self
                        .request_window(server, &target, WindowOperation::Resize(delta))
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::Mode(action) => {
                    changed |= self
                        .request_window(server, &target, WindowOperation::SetMode(action))
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::SetAlwaysOnTop(enabled) => {
                    changed |= self
                        .request_window(server, &target, WindowOperation::SetAlwaysOnTop(enabled))
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::SetSticky(enabled) => {
                    let next = enabled.unwrap_or(!server.window_sticky(&target));
                    if next {
                        let _ = self.request_floating(server, &target, Some(true));
                    }
                    changed |= self
                        .request_window(server, &target, WindowOperation::SetSticky(Some(next)))
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::Move(delta) => {
                    changed |= self
                        .move_relative(server, &target, delta)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::Close => changed |= commands::execute(server, Command::Close(target)),
                Shortcut::Minimize => {
                    changed |= commands::execute(server, Command::SetMinimized(target, true))
                }
                Shortcut::Center => {
                    changed |= self
                        .center_window(server, &target)
                        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged);
                }
                Shortcut::MoveToSpace(slot) => {
                    if let Some(space) = server.ensure_interactive_space(slot)
                        && server.move_window_to_space(&target, space)
                    {
                        changed = true;
                        self.layout_pending = true;
                        changed |= self.reconcile_layout(server);
                    }
                }
            }
        }
        self.shortcuts
            .globals
            .borrow_mut()
            .sync_wayland(server, &self.settings.borrow());
        changed |= self.update_layout_resize(server);
        changed |= self.switching.refresh(server, &self.shortcuts);
        changed |= self.overview.refresh(server, &self.shortcuts);
        changed |= self.snap.refresh(
            server,
            &self.shortcuts,
            self.switching.recent_order(),
            self.switching.is_active() || self.overview.is_active(),
        );
        changed |= self.apply_configuration(server)?;
        changed |= self.reveal_focus(server);
        let overlay_after = self.switching.is_active()
            || self.overview.is_active()
            || self.snap.picker_active()
            || self.snap.assist_active()
            || server.screenshot_active();
        if shortcut_ran
            && !overlay_after
            && (server.keyboard_focus() != focus_before.as_ref()
                || server.output_identity() != output_before
                || overlay_before)
        {
            changed |= self.warp_pointer_to_focus(server);
        }
        let panned = self.layout.update_edge_scroll(
            server,
            self.settings.borrow().layout,
            &mut self.edge_scroll,
        )?;
        self.layout_pending |= panned && server.pointer_data_drag().is_none();
        changed |= panned;
        changed |= self
            .layout
            .update_drop_preview(server, self.settings.borrow().layout, false);
        Ok(changed)
    }
}

impl DesktopPolicy {
    pub fn take_spawn(&mut self) -> Option<std::sync::Arc<[String]>> {
        self.spawns.pop_front()
    }

    fn warp_pointer_to_focus(&mut self, server: &mut WaylandServer) -> bool {
        if !self.settings.borrow().pointer.warp_mouse_to_focus {
            return false;
        }
        let cursor = server.cursor_position();
        if let Some(id) = server.keyboard_focus().cloned()
            && let Some(window) = server.window(&id)
            && window.is_mapped()
            && !window.is_minimized()
            && !server.is_agent_space(window.space())
            && let Some(loc) = window.location()
            && let Some(geom) = window.geometry()
        {
            let rect = Rectangle::new(loc.to_f64(), geom.size.to_f64());
            if cursor.is_some_and(|pos| rect.contains(pos)) {
                self.last_hover_window = Some(id);
                return false;
            }
            let mut target = Point::<f64, Logical>::from((
                rect.loc.x + rect.size.w * 0.5,
                rect.loc.y + rect.size.h * 0.5,
            ));
            if let Some(output_name) = window.output_name()
                && let Some(bounds) = server.outputs().find_map(|(output, config)| {
                    (output.name() == output_name).then(|| config.bounds())
                })
            {
                let max_x = (bounds.loc.x + bounds.size.w - 1.0).max(bounds.loc.x);
                let max_y = (bounds.loc.y + bounds.size.h - 1.0).max(bounds.loc.y);
                target.x = target.x.clamp(bounds.loc.x, max_x);
                target.y = target.y.clamp(bounds.loc.y, max_y);
            }
            let moved = server.warp_pointer(target);
            if moved {
                self.last_hover_window = Some(id);
            }
            return moved;
        }
        let Some(focused_output) = server.output_identity() else {
            return false;
        };
        let Some(bounds) = server.outputs().find_map(|(output, config)| {
            (output.downgrade() == focused_output).then(|| config.bounds())
        }) else {
            return false;
        };
        if cursor.is_some_and(|pos| bounds.contains(pos)) {
            return false;
        }
        let center = Point::<f64, Logical>::from((
            bounds.loc.x + bounds.size.w * 0.5,
            bounds.loc.y + bounds.size.h * 0.5,
        ));
        let moved = server.warp_pointer(center);
        if moved {
            self.last_hover_window = None;
        }
        moved
    }

    fn switch_to_space(&mut self, server: &mut WaylandServer, target: Option<SpaceId>) -> bool {
        let Some(target) = target else {
            return false;
        };
        if target == server.active_space() {
            return false;
        }
        let mut changed = false;
        if self.overview.is_active() {
            changed |= self.overview.close(server, &self.shortcuts);
        }
        if self.switching.is_active() {
            changed |= self.switching.cancel(server, &self.shortcuts);
        }
        if self.snap.picker_active() || self.snap.assist_active() {
            changed |= self.snap.cancel_overlays(server, &self.shortcuts);
        }
        if server.switch_space(target) {
            changed = true;
            self.layout_pending = true;
            changed |= self.reconcile_layout(server);
        }
        changed
    }

    fn dispatch_gestures(&mut self, server: &mut WaylandServer) -> bool {
        let events = server.take_compositor_gestures();
        if events.is_empty() {
            return false;
        }
        let cfg = self.settings.borrow().gestures;
        let threshold = f64::from(cfg.swipe_threshold.max(40));
        let sign = if cfg.natural { -1.0 } else { 1.0 };
        let mut changed = false;

        for event in events {
            match event {
                CompositorGestureEvent::SwipeBegin { .. } => {
                    self.gesture_swipe = Some(SwipeTrack {
                        started_in_overview: self.overview.is_active(),
                        horizontal_steps: 0,
                        vertical_active: false,
                    });
                }
                CompositorGestureEvent::SwipeUpdate {
                    total_dx,
                    total_dy,
                    axis,
                    ..
                } => {
                    let Some(mut track) = self.gesture_swipe.take() else {
                        continue;
                    };
                    match axis {
                        Some(SwipeAxis::Vertical) => {
                            let effective_dy = total_dy * sign;
                            if !track.started_in_overview {
                                if effective_dy < 0.0 || track.vertical_active {
                                    if !track.vertical_active {
                                        if self.switching.is_active() {
                                            changed |= self.switching.cancel(server, &self.shortcuts);
                                        }
                                        if self.snap.picker_active() || self.snap.assist_active() {
                                            changed |=
                                                self.snap.cancel_overlays(server, &self.shortcuts);
                                        }
                                    }
                                    track.vertical_active = true;
                                    let progress = (-effective_dy / threshold).clamp(0.0, 1.0) as f32;
                                    changed |= self.overview.set_gesture_preview(
                                        server,
                                        &self.shortcuts,
                                        self.switching.recent_order(),
                                        progress,
                                    );
                                }
                            } else if effective_dy > 0.0 || track.vertical_active {
                                track.vertical_active = true;
                                let progress =
                                    (1.0 - effective_dy / threshold).clamp(0.0, 1.0) as f32;
                                changed |= self.overview.set_gesture_preview(
                                    server,
                                    &self.shortcuts,
                                    self.switching.recent_order(),
                                    progress,
                                );
                            }
                        }
                        Some(SwipeAxis::Horizontal) => {
                            let effective_dx = total_dx * sign;
                            let steps = (effective_dx / threshold).trunc() as i32;
                            while track.horizontal_steps != steps {
                                let go_right = steps > track.horizontal_steps;
                                if go_right {
                                    track.horizontal_steps += 1;
                                } else {
                                    track.horizontal_steps -= 1;
                                }
                                changed |= self.step_horizontal_gesture(server, go_right);
                            }
                        }
                        None => {}
                    }
                    self.gesture_swipe = Some(track);
                }
                CompositorGestureEvent::SwipeEnd {
                    cancelled,
                    total_dy,
                    axis,
                    ..
                } => {
                    let Some(track) = self.gesture_swipe.take() else {
                        continue;
                    };
                    if track.vertical_active || axis == Some(SwipeAxis::Vertical) {
                        let effective_dy = total_dy * sign;
                        let commit_open = if !track.started_in_overview {
                            !cancelled && -effective_dy >= threshold * 0.45
                        } else {
                            cancelled || effective_dy < threshold * 0.45
                        };
                        changed |= self.overview.finish_gesture_preview(
                            server,
                            &self.shortcuts,
                            commit_open,
                        );
                    }
                }
            }
        }
        changed
    }

    fn step_horizontal_gesture(&mut self, server: &mut WaylandServer, go_right: bool) -> bool {
        if self.overview.is_active() {
            let direction = if go_right {
                commands::Direction::Right
            } else {
                commands::Direction::Left
            };
            return self
                .overview
                .key(server, commands::OverviewKey::Move(direction), &self.shortcuts);
        }
        let layout_cfg = self.settings.borrow().layout;
        if layout_cfg.selected == crate::config::LayoutKind::Scrolling {
            let direction = if go_right {
                commands::Direction::Right
            } else {
                commands::Direction::Left
            };
            let Some(target) = server.keyboard_focus().cloned() else {
                return false;
            };
            if let Some(next) = self.layout.focus_target(server, layout_cfg, &target, direction) {
                return commands::execute(server, Command::Focus(next));
            }
            return false;
        }
        self.cycle_focus(server, server.keyboard_focus().cloned().as_ref(), !go_right)
            .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged)
    }
}

fn accepted_layout(result: Result<OperationOutcome, LayoutError>) -> bool {
    match result {
        Ok(_) => true,
        Err(LayoutError::Operation(OperationError::Locked | OperationError::Busy)) => false,
        Err(error) => panic!("Invalid built-in floating layout proposal: {error}"),
    }
}

fn window_work_area(view: &LayoutView<'_>, window: &Window) -> Option<Rectangle<i32, Logical>> {
    let output = window.output_identity()?;
    view.for_output(&output)?.work_area()
}

fn movement_delta(
    current: Point<i32, Logical>,
    position: Point<i32, Logical>,
) -> Point<i32, Logical> {
    let difference = |a: i32, b: i32| {
        (i64::from(a) - i64::from(b)).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };
    (
        difference(position.x, current.x),
        difference(position.y, current.y),
    )
        .into()
}

fn reachable_position(
    bounds: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    requested: Point<i64, Logical>,
) -> Point<i32, Logical> {
    let clamp = |minimum: i32, extent: i32, window: i32, wanted: i64| {
        let minimum = i64::from(minimum);
        let maximum =
            (minimum + (i64::from(extent) - i64::from(window)).max(0)).min(i64::from(i32::MAX));
        wanted.clamp(minimum, maximum) as i32
    };
    (
        clamp(bounds.loc.x, bounds.size.w, size.w, requested.x),
        clamp(bounds.loc.y, bounds.size.h, size.h, requested.y),
    )
        .into()
}

fn tabbed_rules(settings: &Settings) -> Rc<[(crate::config::WindowMatch, bool)]> {
    settings
        .window_rules
        .iter()
        .filter_map(|entry| entry.rule.tabbed.map(|enabled| (entry.matcher.clone(), enabled)))
        .collect()
}

fn titlebar_overrides(settings: &Settings) -> Vec<afar_core::wayland::TitlebarRule> {
    settings
        .window_rules
        .iter()
        .filter_map(|entry| {
            entry.rule.titlebar.map(|enabled| afar_core::wayland::TitlebarRule {
                app_id: entry.matcher.app_id.clone(),
                title: entry.matcher.title.clone(),
                enabled,
            })
        })
        .collect()
}

fn block_out_rules(settings: &Settings) -> Vec<afar_core::wayland::BlockOutRule> {
    settings
        .window_rules
        .iter()
        .filter_map(|entry| {
            entry
                .rule
                .block_out_from
                .map(|target| afar_core::wayland::BlockOutRule {
                    app_id: entry.matcher.app_id.clone(),
                    title: entry.matcher.title.clone(),
                    target,
                })
        })
        .collect()
}

fn opacity_rules(settings: &Settings) -> Vec<afar_core::wayland::OpacityRule> {
    settings
        .window_rules
        .iter()
        .filter_map(|entry| {
            entry
                .rule
                .opacity
                .map(|opacity| afar_core::wayland::OpacityRule {
                    app_id: entry.matcher.app_id.clone(),
                    title: entry.matcher.title.clone(),
                    opacity,
                })
        })
        .collect()
}

fn focus_color_rules(settings: &Settings) -> Vec<afar_core::wayland::FocusColorRule> {
    settings
        .window_rules
        .iter()
        .filter_map(|entry| {
            entry
                .rule
                .focus_color
                .map(|color| afar_core::wayland::FocusColorRule {
                    app_id: entry.matcher.app_id.clone(),
                    title: entry.matcher.title.clone(),
                    color,
                })
        })
        .collect()
}

fn resolve_output_target(
    server: &WaylandServer,
    origin: Option<smithay::output::WeakOutput>,
    target: &crate::config::OutputTarget,
) -> Option<smithay::output::WeakOutput> {
    match target {
        crate::config::OutputTarget::Name(name) => server.output_by_name(name),
        crate::config::OutputTarget::Direction(direction) => {
            let current = origin.or_else(|| server.output_identity())?;
            let current_bounds = server.outputs().find_map(|(output, config)| {
                (output.downgrade() == current).then(|| config.bounds())
            })?;
            let cx = current_bounds.loc.x + current_bounds.size.w * 0.5;
            let cy = current_bounds.loc.y + current_bounds.size.h * 0.5;
            server
                .outputs()
                .filter_map(|(output, config)| {
                    let id = output.downgrade();
                    if id == current {
                        return None;
                    }
                    let bounds = config.bounds();
                    let ox = bounds.loc.x + bounds.size.w * 0.5;
                    let oy = bounds.loc.y + bounds.size.h * 0.5;
                    let dx = ox - cx;
                    let dy = oy - cy;
                    let (primary, secondary) = match direction {
                        commands::Direction::Left => (-dx, dy.abs()),
                        commands::Direction::Right => (dx, dy.abs()),
                        commands::Direction::Up => (-dy, dx.abs()),
                        commands::Direction::Down => (dy, dx.abs()),
                    };
                    if primary <= 0.0 {
                        return None;
                    }
                    let score = primary * primary + secondary * secondary * 4.0;
                    Some((score, id))
                })
                .min_by(|(a, _), (b, _)| a.total_cmp(b))
                .map(|(_, id)| id)
        }
    }
}

fn pointer_press(
    server: &mut WaylandServer,
    button: u32,
    time: InputTime,
    settings: &Pointer,
    layout: crate::config::Layout,
) -> bool {
    if server.screenshot_active() {
        return false;
    }
    if server.window_switcher_press(button)
        || server.window_overview_press(button)
        || server.snap_picker_press(button)
        || server.snap_assist_press(button)
        || server.begin_snap_divider_press(button, time)
        || server.window_tab_press(button)
        || server.titlebar_press(button, time)
    {
        return true;
    }
    log::info!(target: "afar::interaction", "Pointer press button={button:#x} position={:?} modifiers={:?} active={} grabbed={} inhibited={}",
        server.cursor_position(), server.physical_keyboard_modifiers(), server.input_active(), server.pointer_grabbed(), server.keyboard_shortcuts_inhibited());
    if let Some((target, _)) = server.keyboard_window_interaction() {
        return commands::execute(server, Command::FinishKeyboardInteraction(target.clone()));
    }
    if server.pointer_grabbed() {
        return false;
    }
    let Some(point) = server.cursor_position() else {
        return false;
    };
    let Some(hit) = server.window_under(point) else {
        log::info!(target: "afar::interaction", "Pointer press has no window hit");
        return false;
    };
    log::info!(target: "afar::interaction", "Pointer hit window={:?} surface={:?} pointer_focus={:?}", hit.window, hit.surface, server.pointer_focus());
    if server.pointer_focus() != Some(hit.surface) {
        log::warn!(target: "afar::interaction", "Window operation rejected: hit surface differs from pointer focus");
        return false;
    }
    let target = hit.window;
    commands::execute(server, Command::Focus(target.clone()));
    let mods = server.physical_keyboard_modifiers();
    let modifier = match button {
        0x110 => settings.move_modifier,
        0x111 => settings.resize_modifier,
        _ => return false,
    };
    if !modifier.matches(&mods) || server.keyboard_shortcuts_inhibited() {
        log::info!(target: "afar::interaction", "Forwarding pointer press to client: modifier_matches={} inhibited={}", modifier.matches(&mods), server.keyboard_shortcuts_inhibited());
        return false;
    }
    let edge = match button {
        0x110 => None,
        0x111 => {
            let window = server.window(&target).unwrap();
            let point = point - window.displayed_location().unwrap();
            let size = window.displayed_size().unwrap();
            if let Some(slot) = window.tiled_geometry() {
                let Some(area) = window_work_area(&server.layout_view(), window)
                    .and_then(|area| layout.area(area))
                else {
                    return false;
                };
                return commands::execute(
                    server,
                    Command::PointerInteraction {
                        target,
                        button,
                        time,
                        edge: Some(if layout.selected == crate::config::LayoutKind::Scrolling {
                            if tiled_resize_edge(area, slot, point) as u32 & 1 != 0 {
                                ResizeEdge::TopRight
                            } else {
                                ResizeEdge::BottomRight
                            }
                        } else {
                            tiled_resize_edge(area, slot, point)
                        }),
                    },
                );
            }
            Some(match (point.x < size.w / 2., point.y < size.h / 2.) {
                (true, true) => ResizeEdge::TopLeft,
                (false, true) => ResizeEdge::TopRight,
                (true, false) => ResizeEdge::BottomLeft,
                (false, false) => ResizeEdge::BottomRight,
            })
        }
        _ => return false,
    };
    commands::execute(
        server,
        Command::PointerInteraction {
            target,
            button,
            time,
            edge,
        },
    )
}

pub(super) fn focus_touch(server: &mut WaylandServer, location: Point<f64, Logical>) {
    if !server.pointer_grabbed()
        && let Some(hit) = server.window_under(location)
    {
        commands::execute(server, Command::Focus(hit.window));
    }
}

fn tiled_resize_edge(
    area: Rectangle<i32, Logical>,
    slot: Rectangle<i32, Logical>,
    point: Point<f64, Logical>,
) -> ResizeEdge {
    let horizontal = if slot.loc.x == area.loc.x { 8 } else { 4 };
    let vertical = if slot.size.h == area.size.h {
        0
    } else if slot.loc.y == area.loc.y {
        2
    } else if i64::from(slot.loc.y) + i64::from(slot.size.h)
        == i64::from(area.loc.y) + i64::from(area.size.h)
        || point.y < f64::from(slot.size.h) / 2.
    {
        1
    } else {
        2
    };
    ResizeEdge::try_from(horizontal | vertical).unwrap()
}
