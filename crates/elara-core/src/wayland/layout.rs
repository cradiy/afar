use std::{collections::HashSet, fmt};

use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Size},
    wayland::shell::xdg::ToplevelState,
};

use super::{
    OperationError, OperationOutcome, Resource, WaylandServer, Window, WindowId, WindowMapping,
};

/// Read-only input for synchronous built-in geometry planning. The owner cannot
/// dispatch clients or mutate the core until the planner returns its proposal.
pub struct LayoutView<'a> {
    server: &'a WaylandServer,
}

impl LayoutView<'_> {
    pub fn windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.server.mapped_windows()
    }

    pub fn window(&self, id: &WindowId) -> Option<&Window> {
        self.server.window(id).filter(|window| window.is_mapped())
    }

    pub fn work_area(&self) -> Option<Rectangle<i32, Logical>> {
        self.server.output_work_area()
    }
}

pub enum WindowPlacement {
    Floating {
        target: WindowMapping,
        location: Point<i32, Logical>,
        size: Option<Size<i32, Logical>>,
    },
    Tiled {
        target: WindowMapping,
        geometry: Rectangle<i32, Logical>,
    },
    RestoreFloating {
        target: WindowMapping,
    },
}

impl WindowPlacement {
    fn target(&self) -> &WindowMapping {
        match self {
            Self::Floating { target, .. }
            | Self::Tiled { target, .. }
            | Self::RestoreFloating { target } => target,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TiledPlacement {
    pub(super) geometry: Rectangle<i32, Logical>,
    floating: Rectangle<i32, Logical>,
}

impl Window {
    /// The accepted tile slot, independent of normal/maximized/fullscreen mode
    /// and the size of the client's latest committed buffer.
    pub fn tiled_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.tiled.map(|tiled| tiled.geometry)
    }

    /// Floating restore intent is saved once when joining a managed arrangement.
    /// Pending resize commits cannot overwrite it with a tile's buffer dimensions.
    pub fn floating_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.tiled
            .map(|tiled| tiled.floating)
            .or_else(|| self.normal_geometry())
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
    moved: bool,
    inserted: bool,
    size_base: Option<Size<i32, Logical>>,
}

impl WaylandServer {
    /// Validates the complete proposal before changing any geometry or sending
    /// configures. Accepted intent is coherent before pointer/popup/output
    /// reconciliation; client commits and presentation remain asynchronous.
    /// This synchronous boundary is not an external provider protocol.
    pub fn arrange_windows(
        &mut self,
        propose: impl FnOnce(&LayoutView<'_>) -> Vec<WindowPlacement>,
    ) -> Result<OperationOutcome, LayoutError> {
        let placements = propose(&LayoutView { server: self });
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
            if self.state.window_geometry_busy(window.id()) {
                return Err(OperationError::Busy.into());
            }
            let (location, size, tiled) = match placement {
                WindowPlacement::Floating { location, size, .. } => {
                    if window.tiled.is_some()
                        || (window.location().is_some() && !window.accepts_normal_operation())
                    {
                        return Err(OperationError::Unsupported.into());
                    }
                    if window.location() != Some(*location) && window.is_resizing() {
                        return Err(OperationError::Busy.into());
                    }
                    (*location, *size, None)
                }
                WindowPlacement::Tiled { geometry, .. } => {
                    if !window.accepts_normal_operation() || window.parent().is_some() {
                        return Err(OperationError::Unsupported.into());
                    }
                    let floating = window
                        .floating_geometry()
                        .ok_or(OperationError::BlockedTarget)?;
                    (
                        geometry.loc,
                        Some(geometry.size),
                        Some(TiledPlacement {
                            geometry: *geometry,
                            floating,
                        }),
                    )
                }
                WindowPlacement::RestoreFloating { .. } => {
                    if !window.accepts_normal_operation() {
                        return Err(OperationError::Unsupported.into());
                    }
                    let floating = window
                        .floating_geometry()
                        .ok_or(OperationError::BlockedTarget)?;
                    (
                        floating.loc,
                        window
                            .tiled
                            .map(|_| window.size_constraints().constrain(floating.size)),
                        None,
                    )
                }
            };
            if window.location().is_some() && window.is_minimized() {
                return Err(OperationError::BlockedTarget.into());
            }
            if let Some(size) = size {
                if size.w <= 0 || size.h <= 0 {
                    return Err(LayoutError::InvalidSize);
                }
                if !window.accepts_normal_operation() {
                    return Err(OperationError::Unsupported.into());
                }
                if window.is_minimized() {
                    return Err(OperationError::BlockedTarget.into());
                }
                if window.size_constraints().constrain(size) != size {
                    return Err(LayoutError::ConstraintConflict);
                }
            }
            let size_base = size.map(|_| {
                if let Some(x11) = window.x11() {
                    x11.last_configure().size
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
                layout_changed: tiled != window.tiled,
                moved: window.location() != Some(location),
                inserted: window.location().is_none(),
                size_base,
            });
        }
        let mut applied = false;
        let mut resized = false;
        let mut inserted = false;
        for checked in &checked {
            let id = checked.target.id();
            if checked.layout_changed {
                self.state.observe_window(id, super::WindowChange::Geometry);
                self.state.windows.get_mut(&id.surface).unwrap().tiled = checked.tiled;
                applied = true;
            }
            if checked.moved {
                self.state
                    .place_arranged_window_geometry(id, checked.location);
                applied = true;
                inserted |= checked.inserted;
            }
            if let Some(base) = checked.size_base {
                resized |= self.apply_window_size(id, base, checked.size.unwrap());
            }
        }
        self.state.finish_window_placements(
            checked
                .iter()
                .filter(|checked| checked.moved)
                .map(|checked| checked.target.id()),
            inserted,
        );
        Ok(if resized {
            OperationOutcome::Accepted
        } else if applied {
            OperationOutcome::Applied
        } else {
            OperationOutcome::Unchanged
        })
    }
}
