use std::{collections::HashSet, fmt};

use smithay::utils::{Logical, Point, Rectangle, Size};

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

pub struct WindowPlacement {
    pub target: WindowMapping,
    pub location: Point<i32, Logical>,
    pub size: Option<Size<i32, Logical>>,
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
    placement: WindowPlacement,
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
        for placement in &placements {
            if !seen.insert(&placement.target) {
                return Err(LayoutError::DuplicateWindow);
            }
            let window = self
                .window(placement.target.id())
                .filter(|window| {
                    window.mapping_order() == Some(placement.target.sequence)
                        && window.surface().is_alive()
                        && window
                            .native()
                            .is_none_or(|native| native.xdg_toplevel().is_alive())
                        && window.x11().is_none_or(|window| window.alive())
                })
                .ok_or(OperationError::StaleTarget)?;
            if window.location().is_some() && !window.accepts_floating_operation() {
                return Err(OperationError::Unsupported.into());
            }
            if self.state.window_geometry_busy(window.id()) {
                return Err(OperationError::Busy.into());
            }
            if window.location().is_some() && window.is_minimized() {
                return Err(OperationError::BlockedTarget.into());
            }
            let moved = window.location() != Some(placement.location);
            if moved && window.is_resizing() {
                return Err(OperationError::Busy.into());
            }
            if let Some(size) = placement.size {
                if size.w <= 0 || size.h <= 0 {
                    return Err(LayoutError::InvalidSize);
                }
                if !window.accepts_floating_operation() {
                    return Err(OperationError::Unsupported.into());
                }
                if window.is_minimized() {
                    return Err(OperationError::BlockedTarget.into());
                }
                if window.size_constraints().constrain(size) != size {
                    return Err(LayoutError::ConstraintConflict);
                }
            }
        }
        drop(seen);
        let checked: Vec<_> = placements
            .into_iter()
            .map(|placement| {
                let window = self.window(placement.target.id()).unwrap();
                let size_base = placement.size.map(|_| {
                    if let Some(x11) = window.x11() {
                        x11.last_configure().size
                    } else {
                        window.owner_resize.as_ref().map_or_else(
                            || window.geometry().unwrap().size,
                            |resize| resize.desired,
                        )
                    }
                });
                CheckedPlacement {
                    moved: window.location() != Some(placement.location),
                    inserted: window.location().is_none(),
                    placement,
                    size_base,
                }
            })
            .collect();
        let mut moved = false;
        let mut resized = false;
        let mut inserted = false;
        for checked in &checked {
            let id = checked.placement.target.id();
            if checked.moved {
                self.state
                    .place_window_geometry(id, checked.placement.location);
                moved = true;
                inserted |= checked.inserted;
            }
            if let Some(base) = checked.size_base {
                resized |= self.apply_window_size(id, base, checked.placement.size.unwrap());
            }
        }
        self.state.finish_window_placements(
            checked
                .iter()
                .filter(|checked| checked.moved)
                .map(|checked| checked.placement.target.id()),
            inserted,
        );
        Ok(if resized {
            OperationOutcome::Accepted
        } else if moved {
            OperationOutcome::Applied
        } else {
            OperationOutcome::Unchanged
        })
    }
}
