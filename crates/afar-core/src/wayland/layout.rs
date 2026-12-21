use std::{collections::HashSet, fmt};

use smithay::{
    output::WeakOutput,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Size},
    wayland::shell::xdg::ToplevelState,
};

use super::{
    OperationError, OperationOutcome, Resource, WaylandServer, Window, WindowId, WindowMapping,
    session_management::SavedWindowPlacement,
};

/// Read-only input for synchronous built-in geometry planning. The owner cannot
/// dispatch clients or mutate the core until the planner returns its proposal.
pub struct LayoutView<'a> {
    server: &'a WaylandServer,
    output: Option<WeakOutput>,
    space: Option<super::SpaceId>,
}

impl<'a> LayoutView<'a> {
    /// Select one live output without changing the seat's operation target.
    pub fn for_output(&self, identity: &WeakOutput) -> Option<LayoutView<'a>> {
        self.server.state.outputs.get(identity)?;
        Some(LayoutView {
            server: self.server,
            output: Some(identity.clone()),
            space: self.space,
        })
    }

    /// Select one live space without changing the seat's active space.
    pub fn for_space(&self, space: super::SpaceId) -> Option<LayoutView<'a>> {
        self.server.space(space)?;
        Some(LayoutView {
            server: self.server,
            output: self.output.clone(),
            space: Some(space),
        })
    }

    fn contains(&self, window: &Window) -> bool {
        self.space.is_none_or(|space| window.space == space)
            && self.output.as_ref().is_none_or(|identity| {
                window
                    .output
                    .as_ref()
                    .is_some_and(|output| output == identity)
            })
    }

    pub fn windows(&self) -> impl DoubleEndedIterator<Item = &Window> {
        self.server
            .mapped_windows()
            .filter(|window| self.contains(window))
    }

    pub fn window(&self, id: &WindowId) -> Option<&Window> {
        self.server
            .window(id)
            .filter(|window| window.is_mapped() && self.contains(window))
    }

    pub fn session_window_placement(&self, id: &WindowId) -> Option<&SavedWindowPlacement> {
        self.server.session_window_placement(id)
    }

    pub fn work_area(&self) -> Option<Rectangle<i32, Logical>> {
        match &self.output {
            Some(identity) => Some(self.server.state.outputs.get(identity).unwrap().work_area),
            None => self.server.output_work_area(),
        }
    }

    pub fn output_area(&self) -> Option<Rectangle<i32, Logical>> {
        let configuration = match &self.output {
            Some(identity) => {
                self.server
                    .state
                    .outputs
                    .get(identity)
                    .unwrap()
                    .configuration
            }
            None => self.server.output_configuration()?,
        };
        Some(Rectangle::new(
            configuration.location,
            configuration.bounds().size.to_i32_round(),
        ))
    }
}

#[derive(Clone, Copy)]
enum ArrangeMode<'a> {
    Normal,
    Resize(&'a WindowId),
    MovePan(&'a WindowId),
    DragPan { animate: bool },
}

pub enum WindowPlacement {
    RecoverFloating {
        target: WindowMapping,
        location: Point<i32, Logical>,
    },
    Floating {
        target: WindowMapping,
        location: Point<i32, Logical>,
        size: Option<Size<i32, Logical>>,
    },
    Tiled {
        target: WindowMapping,
        geometry: Rectangle<i32, Logical>,
    },
    Scrolling {
        target: WindowMapping,
        geometry: Rectangle<i32, Logical>,
        mode_origin: Point<i32, Logical>,
    },
    JoinTiled {
        target: WindowMapping,
        geometry: Rectangle<i32, Logical>,
    },
    FloatingOverride {
        target: WindowMapping,
        geometry: Option<Rectangle<i32, Logical>>,
    },
    RestoreFloating {
        target: WindowMapping,
    },
    ConstraintFloating {
        target: WindowMapping,
    },
}

impl WindowPlacement {
    fn target(&self) -> &WindowMapping {
        match self {
            Self::RecoverFloating { target, .. }
            | Self::Floating { target, .. }
            | Self::Tiled { target, .. }
            | Self::Scrolling { target, .. }
            | Self::JoinTiled { target, .. }
            | Self::FloatingOverride { target, .. }
            | Self::RestoreFloating { target }
            | Self::ConstraintFloating { target } => target,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TiledPlacement {
    pub(super) geometry: Rectangle<i32, Logical>,
    pub(super) mode_origin: Option<Point<i32, Logical>>,
    floating: Option<Rectangle<i32, Logical>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloatingSnap {
    pub slot: Rectangle<i32, Logical>,
    pub restore: Rectangle<i32, Logical>,
}

#[derive(Debug, Default)]
pub(super) struct FloatingState {
    pub(super) user_size: Option<Size<i32, Logical>>,
    pub(super) natural_size: Option<Size<i32, Logical>>,
    pub(super) position_recovered: bool,
    pub(super) committed_size: Option<Size<i32, Logical>>,
    pub(super) location: Option<Point<i32, Logical>>,
    pub(super) snap: Option<FloatingSnap>,
    pub(super) last_unsnap_restore: Option<Rectangle<i32, Logical>>,
}

impl Window {
    pub fn floating_snap(&self) -> Option<FloatingSnap> {
        self.floating.snap
    }

    /// Last size explicitly chosen by an owner or interactive floating resize.
    pub fn floating_user_size(&self) -> Option<Size<i32, Logical>> {
        self.floating.user_size
    }

    /// Client geometry committed without a compositor-selected size or mode.
    pub fn floating_natural_size(&self) -> Option<Size<i32, Logical>> {
        self.floating.natural_size
    }

    pub fn floating_restore_location(&self) -> Option<Point<i32, Logical>> {
        self.floating.location
    }
    /// Position intent for reachability correction. A temporary correction must
    /// not replace the user's floating anchor when client geometry changes again.
    pub fn floating_recovery_location(&self) -> Option<Point<i32, Logical>> {
        if self.floating.position_recovered {
            self.floating.location
        } else {
            self.location
        }
    }
    pub fn scrolling_origin(&self) -> Option<Point<i32, Logical>> {
        self.tiled.and_then(|tiled| tiled.mode_origin)
    }

    /// The accepted tile slot, independent of normal/maximized/fullscreen mode
    /// and the size of the client's latest committed buffer.
    pub fn tiled_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.tiled.map(|tiled| tiled.geometry)
    }

    /// Floating restore intent is saved once when joining a managed arrangement.
    /// Pending resize commits cannot overwrite it with a tile's buffer dimensions.
    pub fn floating_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        if let Some(tiled) = self.tiled {
            tiled.floating
        } else {
            self.normal_geometry()
        }
    }

    pub fn is_constraint_floating(&self) -> bool {
        self.constraint_floating
    }

    pub fn has_floating_override(&self) -> bool {
        self.floating_override
    }
}

pub(super) fn set_tiled_states(state: &mut ToplevelState, tiled: bool) {
    for edge in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        if tiled {
            state.states.set(edge);
        } else {
            state.states.unset(edge);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    Operation(OperationError),
    DuplicateWindow,
    InvalidSize,
    ConstraintConflict,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Operation(error) => return error.fmt(f),
            Self::DuplicateWindow => "Layout proposal contains a duplicate window",
            Self::InvalidSize => "Layout size dimensions must be positive",
            Self::ConstraintConflict => "Layout size conflicts with committed window constraints",
        })
    }
}
impl std::error::Error for LayoutError {}
impl From<OperationError> for LayoutError {
    fn from(error: OperationError) -> Self {
        Self::Operation(error)
    }
}

struct CheckedPlacement {
    target: WindowMapping,
    location: Point<i32, Logical>,
    size: Option<Size<i32, Logical>>,
    tiled: Option<TiledPlacement>,
    layout_changed: bool,
    constraint_floating: bool,
    floating_override: bool,
    normal: Option<Rectangle<i32, Logical>>,
    clear_normal: bool,
    moved: bool,
    inserted: bool,
    recovery: bool,
    size_base: Option<Size<i32, Logical>>,
}

impl WaylandServer {
    /// Apply an explicit floating placement and replace its recovery anchor,
    /// retaining the original free-floating geometry across consecutive snaps.
    pub fn place_floating_snap(
        &mut self,
        output: &WeakOutput,
        target: WindowMapping,
        geometry: Rectangle<i32, Logical>,
    ) -> Result<OperationOutcome, LayoutError> {
        let id = target.id().clone();
        let previous_snap = self.window(&id).and_then(Window::floating_snap);
        let unsnap_restore = self
            .state
            .windows
            .get_mut(&id.surface)
            .and_then(|w| w.floating.last_unsnap_restore.take());
        let restore = previous_snap
            .map(|snap| snap.restore)
            .or(unsnap_restore)
            .or_else(|| self.window(&id).and_then(Window::normal_geometry));

        if let Some(outcome) = self.coalesce_in_flight_floating(
            output,
            &target,
            geometry,
            restore.map(|r| FloatingSnap {
                slot: geometry,
                restore: r,
            }),
        )? {
            return Ok(outcome);
        }

        if let Some(restore) = restore
            && let Some(window) = self.state.windows.get_mut(&id.surface)
        {
            window.floating.snap = Some(FloatingSnap {
                slot: geometry,
                restore,
            });
        }
        let outcome = match self.arrange_output_windows(output, |_| {
            vec![WindowPlacement::Floating {
                target,
                location: geometry.loc,
                size: Some(geometry.size),
            }]
        }) {
            Ok(outcome) => outcome,
            Err(error) => {
                if let Some(window) = self.state.windows.get_mut(&id.surface) {
                    window.floating.snap = previous_snap;
                }
                return Err(error);
            }
        };
        let window = self.state.windows.get_mut(&id.surface).unwrap();
        window.floating.position_recovered = false;
        window.floating.location = Some(geometry.loc);
        Ok(outcome)
    }

    /// Restore a snapped floating window to its pre-snap free-floating geometry.
    pub fn unsnap_floating_window(
        &mut self,
        output: &WeakOutput,
        target: WindowMapping,
        restore: Rectangle<i32, Logical>,
    ) -> Result<OperationOutcome, LayoutError> {
        let id = target.id().clone();
        if let Some(window) = self.state.windows.get_mut(&id.surface) {
            window.floating.last_unsnap_restore = None;
        }
        if let Some(outcome) = self.coalesce_in_flight_floating(output, &target, restore, None)? {
            return Ok(outcome);
        }
        let previous_snap = self.window(&id).and_then(Window::floating_snap);
        if let Some(window) = self.state.windows.get_mut(&id.surface) {
            window.floating.snap = None;
        }
        let outcome = match self.arrange_output_windows(output, |_| {
            vec![WindowPlacement::Floating {
                target,
                location: restore.loc,
                size: Some(restore.size),
            }]
        }) {
            Ok(outcome) => outcome,
            Err(error) => {
                if let Some(window) = self.state.windows.get_mut(&id.surface) {
                    window.floating.snap = previous_snap;
                }
                return Err(error);
            }
        };
        let window = self.state.windows.get_mut(&id.surface).unwrap();
        window.floating.position_recovered = false;
        window.floating.location = Some(restore.loc);
        Ok(outcome)
    }

    fn coalesce_in_flight_floating(
        &mut self,
        output: &WeakOutput,
        target: &WindowMapping,
        geometry: Rectangle<i32, Logical>,
        next_snap: Option<FloatingSnap>,
    ) -> Result<Option<OperationOutcome>, LayoutError> {
        if self.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if self.state.outputs.get(output).is_none() {
            return Err(OperationError::NoOutput.into());
        }
        let id = target.id();
        let Some(window) = self.window(id).filter(|w| w.matches_mapping(target)) else {
            return Err(OperationError::StaleTarget.into());
        };
        if window.owner_resize.is_none() || window.resize.is_some() {
            return Ok(None);
        }
        if self.state.window_geometry_busy(id) {
            return Err(OperationError::Busy.into());
        }
        if window.output.as_ref().is_none_or(|o| o != output) || window.is_minimized() {
            return Err(OperationError::BlockedTarget.into());
        }
        if window.tiled.is_some() || !window.accepts_normal_operation() {
            return Err(OperationError::Unsupported.into());
        }
        if geometry.size.w <= 0 || geometry.size.h <= 0 {
            return Err(LayoutError::InvalidSize);
        }
        if window.size_constraints().constrain(geometry.size) != geometry.size {
            return Err(LayoutError::ConstraintConflict);
        }
        let base = window.owner_resize.as_ref().unwrap().desired;
        let previous_loc = window.location;
        let id_owned = id.clone();
        self.state
            .place_arranged_window_geometry(&id_owned, geometry.loc);
        let animate = self.state.animate_placements();
        let speed = self.state.animations.speed();
        {
            let win = self.state.windows.get_mut(&id_owned.surface).unwrap();
            win.floating.snap = next_snap;
            win.floating.position_recovered = false;
            win.floating.location = Some(geometry.loc);
            win.set_normal_geometry(geometry);
            if animate
                && let Some(prev) = previous_loc
                && prev != geometry.loc
            {
                win.animate_from(prev, std::time::Instant::now(), speed);
            }
        }
        let resized = self.apply_window_size(&id_owned, base, geometry.size, false);
        self.state
            .finish_window_placements(std::iter::once(&id_owned), false);
        Ok(Some(if resized {
            OperationOutcome::Accepted
        } else {
            OperationOutcome::Applied
        }))
    }

    /// Stage a floating snap destination while leaving maximized mode so the
    /// client's restore configure lands directly in the snapped slot.
    pub fn stage_post_unmaximize_snap(
        &mut self,
        target: &WindowMapping,
        destination: Rectangle<i32, Logical>,
    ) {
        let Some(window) = self
            .state
            .windows
            .get_mut(&target.id().surface)
            .filter(|w| w.matches_mapping(target))
        else {
            return;
        };
        let restore = window
            .floating
            .snap
            .map(|s| s.restore)
            .or_else(|| window.normal_geometry())
            .unwrap_or(destination);
        window.floating.snap = Some(FloatingSnap {
            slot: destination,
            restore,
        });
        window.floating.position_recovered = false;
        window.floating.location = Some(destination.loc);
        window.set_normal_geometry(destination);
        let content_size = Window::content_size_for_outer(destination.size, window.titlebar_height);
        if let Some(native) = window.native().cloned() {
            native.with_pending_state(|state| {
                set_tiled_states(state, false);
                state.size = Some(content_size);
            });
            if native.is_initial_configure_sent() {
                native.send_pending_configure();
            }
        }
    }

    /// Atomically resize and reposition coupled snapped windows along a shared
    /// split divider without spring lag while preserving pre-snap restore sizes.
    pub fn place_floating_snap_coupled(
        &mut self,
        output: &WeakOutput,
        updates: &[(WindowMapping, Rectangle<i32, Logical>)],
    ) -> Result<OperationOutcome, LayoutError> {
        if updates.is_empty() {
            return Ok(OperationOutcome::Unchanged);
        }
        if self.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if self.state.outputs.get(output).is_none() {
            return Err(OperationError::NoOutput.into());
        }
        let mut seen = HashSet::with_capacity(updates.len());
        for (target, geometry) in updates {
            if !seen.insert(target) {
                return Err(LayoutError::DuplicateWindow);
            }
            if geometry.size.w <= 0 || geometry.size.h <= 0 {
                return Err(LayoutError::InvalidSize);
            }
            let window = self
                .window(target.id())
                .filter(|w| w.matches_mapping(target))
                .ok_or(OperationError::StaleTarget)?;
            if window.output.as_ref().is_none_or(|o| o != output) || window.is_minimized() {
                return Err(OperationError::BlockedTarget.into());
            }
            if window.tiled.is_some() || !window.accepts_normal_operation() {
                return Err(OperationError::Unsupported.into());
            }
            if window.resize.is_some() || self.state.window_geometry_busy(target.id()) {
                return Err(OperationError::Busy.into());
            }
            if window.size_constraints().constrain(geometry.size) != geometry.size {
                return Err(LayoutError::ConstraintConflict);
            }
        }

        let mut any_resized = false;
        let mut any_moved = false;
        let mut moved_ids = Vec::new();
        for (target, geometry) in updates {
            let id = target.id().clone();
            let (base, prev_loc, restore) = {
                let win = &self.state.windows[&id.surface];
                let base = if let Some(x11) = win.x11() {
                    let mut size = x11.last_configure().size;
                    size.h = size.h.saturating_add(win.titlebar_height);
                    size
                } else {
                    win.owner_resize
                        .as_ref()
                        .map_or_else(|| win.geometry().unwrap().size, |r| r.desired)
                };
                let restore = win
                    .floating
                    .snap
                    .map(|s| s.restore)
                    .or_else(|| win.normal_geometry())
                    .unwrap_or(*geometry);
                (base, win.location, restore)
            };
            if prev_loc != Some(geometry.loc) {
                self.state.place_arranged_window_geometry(&id, geometry.loc);
                any_moved = true;
                moved_ids.push(id.clone());
            }
            {
                let win = self.state.windows.get_mut(&id.surface).unwrap();
                win.motion = None;
                win.stop_size_motion();
                win.floating.snap = Some(FloatingSnap {
                    slot: *geometry,
                    restore,
                });
                win.floating.position_recovered = false;
                win.floating.location = Some(geometry.loc);
                win.set_normal_geometry(*geometry);
            }
            any_resized |= self.apply_window_size(&id, base, geometry.size, false);
        }
        if !moved_ids.is_empty() {
            self.state.finish_window_placements(moved_ids.iter(), false);
        }
        Ok(if any_resized {
            OperationOutcome::Accepted
        } else if any_moved {
            OperationOutcome::Applied
        } else {
            OperationOutcome::Unchanged
        })
    }

    pub fn layout_view(&self) -> LayoutView<'_> {
        LayoutView {
            server: self,
            output: None,
            space: Some(self.state.spaces.active()),
        }
    }

    /// Validates the complete proposal before changing any geometry or sending
    /// configures. Accepted intent is coherent before pointer/popup/output
    /// reconciliation; client commits and presentation remain asynchronous.
    /// This synchronous boundary is not an external provider protocol.
    pub fn arrange_windows(
        &mut self,
        propose: impl FnOnce(&LayoutView<'_>) -> Vec<WindowPlacement>,
    ) -> Result<OperationOutcome, LayoutError> {
        self.arrange(None, propose, ArrangeMode::Normal)
    }

    /// Validate one output's complete proposal before applying any placement.
    /// Membership is checked by output instance, independently of seat focus.
    pub fn arrange_output_windows(
        &mut self,
        output: &WeakOutput,
        propose: impl FnOnce(&LayoutView<'_>) -> Vec<WindowPlacement>,
    ) -> Result<OperationOutcome, LayoutError> {
        self.arrange(Some(output), propose, ArrangeMode::Normal)
    }

    /// Apply a tiled resize proposal only while its original validated grab owns
    /// the source. Other operations retain the ordinary geometry-busy boundary.
    pub fn arrange_layout_resize(
        &mut self,
        resize: &super::WindowLayoutResize,
        propose: impl FnOnce(&LayoutView<'_>) -> Vec<WindowPlacement>,
    ) -> Result<OperationOutcome, LayoutError> {
        if !self.state.owns_layout_resize(resize) {
            return Err(OperationError::Busy.into());
        }
        let output = self
            .window(resize.target.id())
            .unwrap()
            .output
            .as_ref()
            .map(|output| output.downgrade());
        self.arrange(
            output.as_ref(),
            propose,
            ArrangeMode::Resize(resize.target.id()),
        )
    }

    /// Translate accepted scrolling slots during the original pointer grab.
    /// The moving root stays under the pointer; sizes, modes and membership do not change.
    pub fn pan_scrolling_move(
        &mut self,
        movement: &super::WindowMove,
        delta: i32,
    ) -> Result<OperationOutcome, LayoutError> {
        let live = self.window_pointer_move().ok_or(OperationError::Busy)?;
        if live.serial != movement.serial || live.mapping() != movement.mapping() {
            return Err(OperationError::StaleTarget.into());
        }
        if !self.window(&movement.window).is_some_and(|window| {
            window.scrolling_origin().is_some()
                && window.parent().is_none()
                && window.mode() == super::WindowMode::Normal
                && !window.is_changing_mode()
                && !window.is_minimized()
        }) {
            return Err(OperationError::Unsupported.into());
        }
        if delta == 0 {
            return Ok(OperationOutcome::Unchanged);
        }
        let output = self.window(&movement.window).unwrap().output.clone();
        let placements =
            self.scrolling_pan_placements(output.as_ref(), delta, Some(&movement.window))?;
        let output = output.as_ref().map(|output| output.downgrade());
        self.arrange(
            output.as_ref(),
            |_| placements,
            ArrangeMode::MovePan(&movement.window),
        )
    }

    /// Translate accepted scrolling slots on `output` during an active pointer data drag.
    /// Sizes, modes, and membership do not change; pointer drag focus refreshes automatically.
    pub fn pan_scrolling_drag(
        &mut self,
        output: &WeakOutput,
        delta: i32,
        animate: bool,
    ) -> Result<OperationOutcome, LayoutError> {
        if self.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if self.pointer_data_drag().is_none() {
            return Err(OperationError::Busy.into());
        }
        let Some(scene_output) = self.state.outputs.get(output) else {
            return Err(OperationError::NoOutput.into());
        };
        if delta == 0 {
            return Ok(OperationOutcome::Unchanged);
        }
        let output_obj = scene_output.output.clone();
        let placements = self.scrolling_pan_placements(Some(&output_obj), delta, None)?;
        self.arrange(
            Some(output),
            |_| placements,
            ArrangeMode::DragPan { animate },
        )
    }

    fn scrolling_pan_placements(
        &self,
        output: Option<&smithay::output::Output>,
        delta: i32,
        exclude_root: Option<&WindowId>,
    ) -> Result<Vec<WindowPlacement>, LayoutError> {
        let shift = |point: Point<i32, Logical>| -> Result<Point<i32, Logical>, LayoutError> {
            Ok((
                point
                    .x
                    .checked_add(delta)
                    .ok_or(OperationError::Unsupported)?,
                point.y,
            )
                .into())
        };
        let active_space = self.state.spaces.active();
        let mut placements = Vec::new();
        for window in self
            .mapped_windows()
            .filter(|window| window.space == active_space && window.output.as_ref() == output)
        {
            if let Some(tiled) = window.tiled.filter(|tile| tile.mode_origin.is_some()) {
                if window.is_changing_mode() {
                    return Err(OperationError::Busy.into());
                }
                let location = shift(tiled.geometry.loc)?;
                location
                    .x
                    .checked_add(tiled.geometry.size.w)
                    .ok_or(OperationError::Unsupported)?;
                let mode_origin = shift(tiled.mode_origin.unwrap())?;
                mode_origin
                    .x
                    .checked_add(window.geometry().unwrap().size.w)
                    .ok_or(OperationError::Unsupported)?;
                placements.push(WindowPlacement::Scrolling {
                    target: window.mapping().unwrap(),
                    geometry: Rectangle::new(location, tiled.geometry.size),
                    mode_origin,
                });
            } else if window.parent().is_some()
                && !window.is_minimized()
                && window.mode() == super::WindowMode::Normal
                && !window.is_changing_mode()
            {
                let mut root = window;
                while let Some(parent) = root.parent() {
                    root = self.window(parent).unwrap();
                }
                if exclude_root != Some(root.id())
                    && root.scrolling_origin().is_some()
                    && let Some(location) = window.location()
                {
                    placements.push(WindowPlacement::Floating {
                        target: window.mapping().unwrap(),
                        location: shift(location)?,
                        size: None,
                    });
                }
            }
        }
        Ok(placements)
    }

    fn arrange(
        &mut self,
        output: Option<&WeakOutput>,
        propose: impl FnOnce(&LayoutView<'_>) -> Vec<WindowPlacement>,
        mode: ArrangeMode<'_>,
    ) -> Result<OperationOutcome, LayoutError> {
        let resizing = match mode {
            ArrangeMode::Resize(id) => Some(id),
            _ => None,
        };
        let moving = match mode {
            ArrangeMode::MovePan(id) => Some(id),
            _ => None,
        };
        let is_pan = matches!(mode, ArrangeMode::MovePan(_) | ArrangeMode::DragPan { .. });
        if output.is_some_and(|identity| self.state.outputs.get(identity).is_none()) {
            return Err(OperationError::NoOutput.into());
        }
        let placements = propose(&LayoutView {
            server: self,
            output: output.cloned(),
            space: Some(self.state.spaces.active()),
        });
        if placements.is_empty() {
            return Ok(OperationOutcome::Unchanged);
        }
        if self.session_locked() {
            return Err(OperationError::Locked.into());
        }
        let mut seen = HashSet::with_capacity(placements.len());
        let mut checked = Vec::with_capacity(placements.len());
        for placement in &placements {
            let target = placement.target();
            if !seen.insert(target) {
                return Err(LayoutError::DuplicateWindow);
            }
            let window = self
                .window(target.id())
                .filter(|window| {
                    window.mapping_order() == Some(target.sequence)
                        && window.surface().is_alive()
                        && window
                            .native()
                            .is_none_or(|native| native.xdg_toplevel().is_alive())
                        && window.x11().is_none_or(|window| window.alive())
                })
                .ok_or(OperationError::StaleTarget)?;
            if window.space != self.state.spaces.active()
                || output.is_some_and(|identity| {
                    window
                        .output
                        .as_ref()
                        .is_none_or(|output| output != identity)
                })
            {
                return Err(OperationError::BlockedTarget.into());
            }
            if resizing.is_some()
                && (!matches!(
                    placement,
                    WindowPlacement::Tiled { .. } | WindowPlacement::Scrolling { .. }
                ) || window.tiled.is_none()
                    || !window.accepts_normal_operation()
                    || window.is_minimized())
            {
                return Err(OperationError::Unsupported.into());
            }
            let busy = match mode {
                ArrangeMode::DragPan { .. } => {
                    window.resize.is_some()
                        || self.state.interaction.is_some()
                        || self.state.popup_grab.is_some()
                        || self.state.agent_window_geometry_busy(window.id())
                }
                _ => {
                    self.state.window_geometry_busy(window.id())
                        && resizing != Some(window.id())
                        && moving != Some(window.id())
                }
            };
            if busy {
                return Err(OperationError::Busy.into());
            }
            let constraint_floating = match placement {
                WindowPlacement::ConstraintFloating { .. } => true,
                WindowPlacement::Floating { .. } | WindowPlacement::RecoverFloating { .. } => {
                    window.constraint_floating
                }
                _ => false,
            };
            let floating_override = match placement {
                WindowPlacement::FloatingOverride { geometry, .. } => geometry.is_some(),
                WindowPlacement::JoinTiled { .. } => false,
                _ => window.floating_override,
            };
            let mut normal = None;
            let mut clear_normal = false;
            let (location, size, tiled) = match placement {
                WindowPlacement::Floating { location, .. }
                | WindowPlacement::RecoverFloating { location, .. } => {
                    let size = match placement {
                        WindowPlacement::Floating { size, .. } => *size,
                        _ => None,
                    };
                    if window.tiled.is_some()
                        || (window.location().is_some() && !window.accepts_normal_operation())
                    {
                        return Err(OperationError::Unsupported.into());
                    }
                    if window.location() != Some(*location) && window.is_resizing() {
                        return Err(OperationError::Busy.into());
                    }
                    (*location, size, None)
                }
                WindowPlacement::Tiled { geometry, .. }
                | WindowPlacement::Scrolling { geometry, .. }
                | WindowPlacement::JoinTiled { geometry, .. } => {
                    if matches!(
                        placement,
                        WindowPlacement::Tiled { .. } | WindowPlacement::Scrolling { .. }
                    ) && window.floating_override
                    {
                        return Err(OperationError::Unsupported.into());
                    }
                    if window.is_changing_mode() {
                        return Err(OperationError::Busy.into());
                    }
                    if window.parent().is_some() {
                        return Err(OperationError::Unsupported.into());
                    }
                    if window.location().is_none() {
                        return Err(OperationError::BlockedTarget.into());
                    }
                    let floating = window.floating_geometry();
                    normal = Some(*geometry);
                    (
                        geometry.loc,
                        Some(geometry.size),
                        Some(TiledPlacement {
                            geometry: *geometry,
                            mode_origin: match placement {
                                WindowPlacement::Scrolling { mode_origin, .. } => {
                                    Some(*mode_origin)
                                }
                                _ => None,
                            },
                            floating,
                        }),
                    )
                }
                WindowPlacement::FloatingOverride { geometry: None, .. } => (
                    window.location().ok_or(OperationError::BlockedTarget)?,
                    None,
                    window.tiled,
                ),
                WindowPlacement::FloatingOverride {
                    geometry: Some(geometry),
                    ..
                } => {
                    if window.is_changing_mode() && window.tiled.is_some() {
                        return Err(OperationError::Busy.into());
                    }
                    normal = Some(*geometry);
                    (geometry.loc, Some(geometry.size), None)
                }
                WindowPlacement::RestoreFloating { .. }
                | WindowPlacement::ConstraintFloating { .. } => {
                    if window.is_changing_mode() && window.tiled.is_some() {
                        return Err(OperationError::Busy.into());
                    }
                    if let Some(tiled) = window.tiled {
                        if let Some(saved) = tiled.floating {
                            let floating = Rectangle::new(
                                saved.loc,
                                window.size_constraints().constrain(saved.size),
                            );
                            normal = Some(floating);
                            (floating.loc, Some(floating.size), None)
                        } else if window.mode() == super::WindowMode::Normal {
                            let floating = Rectangle::new(
                                tiled.geometry.loc,
                                window.size_constraints().constrain(tiled.geometry.size),
                            );
                            normal = Some(floating);
                            (floating.loc, Some(floating.size), None)
                        } else {
                            clear_normal = true;
                            (
                                window.location().ok_or(OperationError::BlockedTarget)?,
                                None,
                                None,
                            )
                        }
                    } else {
                        (
                            window.location().ok_or(OperationError::BlockedTarget)?,
                            None,
                            None,
                        )
                    }
                }
            };
            if matches!(
                placement,
                WindowPlacement::Floating { .. } | WindowPlacement::RecoverFloating { .. }
            ) && window.location().is_some()
                && window.is_minimized()
            {
                return Err(OperationError::BlockedTarget.into());
            }
            if let Some(size) = size {
                if size.w <= 0 || size.h <= 0 {
                    return Err(LayoutError::InvalidSize);
                }
                if matches!(placement, WindowPlacement::Floating { .. })
                    && !window.accepts_normal_operation()
                {
                    return Err(OperationError::Unsupported.into());
                }
                if matches!(placement, WindowPlacement::Floating { .. }) && window.is_minimized() {
                    return Err(OperationError::BlockedTarget.into());
                }
                if window.size_constraints().constrain(size) != size {
                    return Err(LayoutError::ConstraintConflict);
                }
            }
            // Scrolling moves constrained content with its column while retaining
            // the normal restore size. Other layouts keep output-anchored modes.
            let size =
                size.filter(|_| !is_pan && window.mode() == super::WindowMode::Normal);
            let location = if window.mode() == super::WindowMode::Normal {
                location
            } else {
                window.mode_location_for(
                    location,
                    window.geometry().unwrap().size,
                    tiled.and_then(|tile| tile.mode_origin),
                )
            };
            let size_base = size.map(|_| {
                if let Some(x11) = window.x11() {
                    let mut size = x11.last_configure().size;
                    size.h = size.h.saturating_add(window.titlebar_height);
                    size
                } else {
                    window
                        .owner_resize
                        .as_ref()
                        .map_or_else(|| window.geometry().unwrap().size, |resize| resize.desired)
                }
            });
            checked.push(CheckedPlacement {
                target: target.clone(),
                location,
                size,
                tiled,
                layout_changed: tiled != window.tiled
                    || constraint_floating != window.constraint_floating
                    || floating_override != window.floating_override,
                constraint_floating,
                floating_override,
                normal,
                clear_normal,
                moved: moving != Some(window.id()) && window.location() != Some(location),
                inserted: window.location().is_none(),
                recovery: matches!(placement, WindowPlacement::RecoverFloating { .. }),
                size_base,
            });
        }
        let mut applied = false;
        let mut resized = false;
        let mut inserted = false;
        let mut stacking_order_changed = false;
        let motion_enabled = self.state.animate_placements();
        let speed = self.state.animations.speed();
        let animate = motion_enabled
            && match mode {
                ArrangeMode::Normal => true,
                ArrangeMode::DragPan { animate } => animate,
                ArrangeMode::Resize(_) | ArrangeMode::MovePan(_) => false,
            };
        let now = std::time::Instant::now();
        for checked in &checked {
            let id = checked.target.id();
            if checked.layout_changed {
                self.state.observe_window(id, super::WindowChange::Geometry);
                let window = self.state.windows.get_mut(&id.surface).unwrap();
                stacking_order_changed |= (self.state.floating_above_tiled
                    || self.state.pinned_windows.contains(id))
                    && window.tiled.is_some() != checked.tiled.is_some();
                if window.tiled.is_none()
                    && checked.tiled.is_some()
                    // Automatic bounds correction is not a user-selected anchor.
                    && !window.floating.position_recovered
                    && (window.floating.location.is_some() || window.floating.user_size.is_some())
                {
                    window.floating.location = window.normal_geometry().map(|rect| rect.loc);
                }
                if checked.floating_override && !window.floating_override {
                    window.floating.location = checked.normal.map(|rect| rect.loc);
                    window.floating.position_recovered = false;
                }
                if checked.tiled.is_some() || checked.floating_override {
                    window.floating.snap = None;
                }
                window.tiled = checked.tiled;
                window.constraint_floating = checked.constraint_floating;
                window.floating_override = checked.floating_override;
                if let Some(normal) = checked.normal {
                    window.set_normal_geometry(normal);
                } else if checked.clear_normal {
                    window.clear_normal_geometry();
                }
                applied = true;
            }
            if checked.moved {
                if checked.recovery {
                    let window = self.state.windows.get_mut(&id.surface).unwrap();
                    if window.floating_override {
                        if !window.floating.position_recovered {
                            window.floating.location =
                                window.normal_geometry().map(|geometry| geometry.loc);
                        }
                        window.floating.position_recovered = true;
                    }
                }
                let previous = self.state.windows[&id.surface].location;
                self.state.place_arranged_window_geometry(
                    id,
                    checked.normal.map_or(checked.location, |normal| normal.loc),
                );
                let window = self.state.windows.get_mut(&id.surface).unwrap();
                if (animate
                    || window
                        .motion
                        .as_ref()
                        .is_some_and(super::motion::Motion::is_held))
                    && let Some(previous) = previous
                {
                    window.animate_from(previous, now, speed);
                } else if !motion_enabled {
                    if self.state.animations.enabled() {
                        window.motion = None;
                    } else {
                        window.settle_motion();
                    }
                }
                applied = true;
                inserted |= checked.inserted;
            }
            if let Some(base) = checked.size_base {
                if (animate
                    || (!self.state.animations.enabled()
                        && self.state.windows[&id.surface].motion.is_some()))
                    && base != checked.size.unwrap()
                    && self.state.windows[&id.surface].native().is_some()
                {
                    self.state
                        .windows
                        .get_mut(&id.surface)
                        .unwrap()
                        .animate_size(checked.size.unwrap(), now, speed);
                    if !motion_enabled {
                        self.state
                            .windows
                            .get_mut(&id.surface)
                            .unwrap()
                            .settle_motion();
                    }
                }
                resized |= self.apply_window_size(id, base, checked.size.unwrap(), false);
            }
        }
        self.state.finish_window_placements(
            checked
                .iter()
                .filter(|checked| checked.moved)
                .map(|checked| checked.target.id()),
            inserted,
        );
        if stacking_order_changed {
            self.state.refresh_stacking_order();
            self.state
                .refresh_pointer(smithay::backend::input::InputTime::now());
        }
        Ok(if resized {
            OperationOutcome::Accepted
        } else if applied {
            OperationOutcome::Applied
        } else {
            OperationOutcome::Unchanged
        })
    }
}
