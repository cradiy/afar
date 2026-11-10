use elara_core::wayland::{
    LayoutError, LayoutView, OperationError, WaylandServer, Window, WindowMode, WindowPlacement,
};
use smithay::utils::{Logical, Rectangle};

use crate::config::{Layout, LayoutKind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Progress {
    Applied,
    Input,
    Commit,
}

pub(super) fn apply(server: &mut WaylandServer, layout: Layout) -> Progress {
    if server.session_locked()
        || server.window_interacting()
        || server.pointer_grabbed()
        || server.touch_grabbed()
    {
        return Progress::Input;
    }
    let mut waiting = false;
    let mut conflicts = Vec::new();
    let result = server.arrange_windows(|view| {
        let placements = plan(view, layout, &mut conflicts);
        waiting = placements.iter().any(|placement| match placement {
            WindowPlacement::Tiled { target, .. }
            | WindowPlacement::RestoreFloating { target }
            | WindowPlacement::ConstraintFloating { target } => {
                view.window(target.id()).is_some_and(|window| {
                    window.tiled_geometry().is_some() && window.is_changing_mode()
                })
            }
            WindowPlacement::Floating { .. } => unreachable!(),
        });
        if waiting { Vec::new() } else { placements }
    });
    if waiting {
        return Progress::Commit;
    }
    match result {
        Ok(_) => {
            for mapping in conflicts {
                log::warn!(
                    "Window w{mapping} cannot fit the master-stack arrangement; retained as floating"
                );
            }
            Progress::Applied
        }
        Err(LayoutError::Operation(OperationError::Busy | OperationError::Locked)) => {
            Progress::Input
        }
        Err(error) => panic!("Invalid built-in layout proposal: {error}"),
    }
}

fn plan(view: &LayoutView<'_>, layout: Layout, conflicts: &mut Vec<u64>) -> Vec<WindowPlacement> {
    let mut placements: Vec<_> = view
        .windows()
        .filter(|window| {
            (layout.selected == LayoutKind::Floating
                && (window.tiled_geometry().is_some() || window.is_constraint_floating()))
                || (window.tiled_geometry().is_some() && window.parent().is_some())
        })
        .map(|window| WindowPlacement::RestoreFloating {
            target: window.mapping().unwrap(),
        })
        .collect();
    if layout.selected == LayoutKind::Floating {
        return placements;
    }
    let Some(area) = view
        .work_area()
        .filter(|area| area.size.w > 0 && area.size.h > 0)
    else {
        return placements;
    };
    let eligible: Vec<_> = view
        .windows()
        .filter(|window| {
            window.location().is_some()
                && window.parent().is_none()
                && !window.is_minimized()
                && !window.is_constraint_floating()
        })
        .collect();
    let mut windows: Vec<_> = eligible
        .iter()
        .copied()
        .filter(|window| window.tiled_geometry().is_some())
        .collect();
    let mut geometry = loop {
        match fit(area, layout, &windows) {
            Ok(slots) => break slots,
            Err(index) => {
                // Output or committed constraints can invalidate an old slot.
                // Release the affected member rather than retain an unreachable tile.
                let window = windows.remove(index.unwrap_or(windows.len() - 1));
                conflicts.push(window.mapping_order().unwrap());
                placements.push(WindowPlacement::ConstraintFloating {
                    target: window.mapping().unwrap(),
                });
            }
        }
    };
    for candidate in eligible
        .into_iter()
        .filter(|window| window.tiled_geometry().is_none())
    {
        let index =
            windows.partition_point(|window| window.mapping_order() < candidate.mapping_order());
        windows.insert(index, candidate);
        match fit(area, layout, &windows) {
            Ok(slots) => geometry = slots,
            Err(_) => {
                windows.remove(index);
                conflicts.push(candidate.mapping_order().unwrap());
                placements.push(WindowPlacement::ConstraintFloating {
                    target: candidate.mapping().unwrap(),
                });
            }
        }
    }
    for (window, geometry) in windows.iter().zip(geometry) {
        // A newly mapped maximized/fullscreen client has no established
        // floating size yet. Reserve its order and join after restoration.
        if window.tiled_geometry() != Some(geometry)
            && (window.tiled_geometry().is_some()
                || (window.mode() == WindowMode::Normal && !window.is_changing_mode()))
        {
            placements.push(WindowPlacement::Tiled {
                target: window.mapping().unwrap(),
                geometry,
            });
        }
    }
    placements
}

fn fit(
    area: Rectangle<i32, Logical>,
    layout: Layout,
    windows: &[&Window],
) -> Result<Vec<Rectangle<i32, Logical>>, Option<usize>> {
    if windows.is_empty() {
        return Ok(Vec::new());
    }
    let slots = slots(area, layout, windows.len()).ok_or(None)?;
    if let Some(index) = windows
        .iter()
        .zip(&slots)
        .position(|(window, slot)| window.size_constraints().constrain(slot.size) != slot.size)
    {
        return Err(Some(index));
    }
    Ok(slots)
}

fn slots(
    area: Rectangle<i32, Logical>,
    layout: Layout,
    count: usize,
) -> Option<Vec<Rectangle<i32, Logical>>> {
    if count == 1 {
        return Some(vec![area]);
    }
    let rows = i64::try_from(count - 1).ok()?;
    let gap = i64::from(layout.gap);
    let width = i64::from(area.size.w) - gap;
    let height = i64::from(area.size.h) - gap.checked_mul(rows - 1)?;
    if width < 2 || height < rows {
        return None;
    }
    let master = ((width as f64 * layout.master_ratio).floor() as i64).clamp(1, width - 1);
    let stack_x = i32::try_from(i64::from(area.loc.x) + master + gap).ok()?;
    let mut result = Vec::with_capacity(count);
    result.push(Rectangle::new(
        area.loc,
        (master as i32, area.size.h).into(),
    ));
    let mut y = i64::from(area.loc.y);
    for row in 0..rows {
        let size = height / rows + i64::from(row < height % rows);
        result.push(Rectangle::new(
            (stack_x, i32::try_from(y).ok()?).into(),
            ((width - master) as i32, size as i32).into(),
        ));
        y += size + gap;
    }
    Some(result)
}
