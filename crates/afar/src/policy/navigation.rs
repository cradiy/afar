use afar_core::wayland::{WaylandServer, Window, WindowId};

use crate::commands::Direction;

struct Bounds {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
    mapping_order: u64,
}

impl Bounds {
    fn new(window: &Window) -> Self {
        let position = window.location().unwrap();
        let size = window.geometry().unwrap().size;
        let left = i64::from(position.x);
        let top = i64::from(position.y);
        Self {
            left,
            top,
            right: left + i64::from(size.w),
            bottom: top + i64::from(size.h),
            mapping_order: window.mapping_order().unwrap(),
        }
    }

    fn score(&self, origin: &Self, direction: Direction) -> Option<(bool, i128, u64)> {
        // Doubled centers preserve half-pixel differences without coordinate overflow.
        let dx = self.left + self.right - origin.left - origin.right;
        let dy = self.top + self.bottom - origin.top - origin.bottom;
        if dx == 0 && dy == 0 {
            // Centered floating windows need an order independent of focus raises.
            let forward = match direction {
                Direction::Left | Direction::Up => self.mapping_order < origin.mapping_order,
                Direction::Right | Direction::Down => self.mapping_order > origin.mapping_order,
            };
            return forward.then_some((
                false,
                0,
                self.mapping_order.abs_diff(origin.mapping_order),
            ));
        }
        let (forward, aligned) = match direction {
            Direction::Left => (-dx, self.top < origin.bottom && origin.top < self.bottom),
            Direction::Right => (dx, self.top < origin.bottom && origin.top < self.bottom),
            Direction::Up => (-dy, self.left < origin.right && origin.left < self.right),
            Direction::Down => (dy, self.left < origin.right && origin.left < self.right),
        };
        if forward <= 0 {
            return None;
        }
        Some((
            !aligned,
            i128::from(dx) * i128::from(dx) + i128::from(dy) * i128::from(dy),
            0,
        ))
    }
}

pub(super) fn target(
    server: &WaylandServer,
    origin: &WindowId,
    direction: Direction,
) -> Option<WindowId> {
    select(server, origin, direction, false)
}

pub(super) fn tiled_target(
    server: &WaylandServer,
    origin: &WindowId,
    direction: Direction,
) -> Option<WindowId> {
    select(server, origin, direction, true)
}

fn select(
    server: &WaylandServer,
    origin: &WindowId,
    direction: Direction,
    tiled: bool,
) -> Option<WindowId> {
    // A disappeared, minimized or newly blocked origin does not retarget the request.
    if server.keyboard_focus_target(origin).as_ref() != Some(origin) {
        return None;
    }
    let origin_window = server.window(origin).unwrap();
    let output = origin_window.output_identity();
    let origin_bounds = Bounds::new(origin_window);
    let mut best = None;
    for window in server.keyboard_focus_candidates() {
        if window.id() == origin
            || (tiled && (window.tiled_geometry().is_none() || window.output_identity() != output))
        {
            continue;
        }
        let Some(score) = Bounds::new(window).score(&origin_bounds, direction) else {
            continue;
        };
        if best.as_ref().is_none_or(|(previous, _)| score < *previous) {
            best = Some((score, window.id().clone()));
        }
    }
    best.map(|(_, id)| id)
}
