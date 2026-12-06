use std::{collections::BTreeMap, io};

use afar_core::wayland::WindowMove;
use smithay::utils::Serial;

use super::*;
use crate::policy::edge_scroll::{EdgeKey, EdgeScroll};

pub(super) struct Pan {
    source: WindowMapping,
    serial: Serial,
    offset: i64,
    centered: Option<Centered>,
}

impl Scrolling {
    pub(in super::super) fn restore_pan(&mut self) -> bool {
        let Some(pan) = self.pan.take() else {
            return false;
        };
        self.offset = pan.offset;
        self.centered = pan.centered;
        self.drop_preview = None;
        true
    }

    pub(in super::super) fn update_edge_scroll(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        timer: &mut EdgeScroll,
    ) -> io::Result<bool> {
        let sample = server.window_pointer_move().filter(|sample| {
            server.window(&sample.window).is_some_and(|window| {
                window.parent().is_none()
                    && !window.is_minimized()
                    && window.mode() == WindowMode::Normal
                    && !window.is_changing_mode()
                    && window.scrolling_origin().is_some()
            })
        });
        let Some(sample) = sample else {
            timer.step(None)?;
            return Ok(self.restore_pan());
        };
        if self
            .pan
            .as_ref()
            .is_some_and(|pan| pan.serial != sample.serial || pan.source != sample.mapping())
        {
            let original = self.pan.as_ref().unwrap().offset;
            let delta = i32::try_from(self.offset - original)
                .expect("a live pan has bounded accepted coordinates");
            match server.pan_scrolling_move(&sample, delta) {
                Ok(_) => {
                    self.restore_pan();
                }
                Err(
                    LayoutError::Operation(OperationError::Busy | OperationError::Unsupported)
                    | LayoutError::ConstraintConflict,
                ) => {
                    timer.step(None)?;
                    return Ok(false);
                }
                Err(error) => panic!("Invalid scrolling pan handoff: {error}"),
            }
        }
        let Some(area) = self
            .view(server)
            .work_area()
            .and_then(|area| layout.area(area))
        else {
            timer.step(None)?;
            return Ok(self.restore_pan());
        };
        let Some((lower, upper)) = self.pan_limits(server, area) else {
            timer.step(None)?;
            return Ok(self.restore_pan());
        };
        let velocity = self
            .edge_velocity(server, &sample, area)
            .filter(|velocity| {
                if *velocity < 0. {
                    self.offset > lower
                } else {
                    self.offset < upper
                }
            });
        if velocity.is_some() && self.pan.is_none() {
            self.pan = Some(Pan {
                source: sample.mapping(),
                serial: sample.serial,
                offset: self.offset,
                centered: self.centered,
            });
            self.centered = None;
        }
        let Some(next) =
            self.step_edge_pan_target(timer, EdgeKey::Move(sample.serial), velocity, lower, upper)?
        else {
            return Ok(false);
        };
        let delta = i32::try_from(self.offset - next).unwrap();
        match server.pan_scrolling_move(&sample, delta) {
            Ok(outcome) => {
                self.offset = next;
                self.drop_preview = None;
                if next == lower || next == upper {
                    timer.step(None)?;
                }
                Ok(outcome != OperationOutcome::Unchanged)
            }
            Err(
                LayoutError::Operation(OperationError::Busy | OperationError::Unsupported)
                | LayoutError::ConstraintConflict,
            ) => {
                timer.step(None)?;
                Ok(false)
            }
            Err(error) => panic!("Invalid scrolling pan proposal: {error}"),
        }
    }

    pub(in super::super) fn update_drag_edge_scroll(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        timer: &mut EdgeScroll,
        location: Point<f64, Logical>,
        generation: u64,
    ) -> io::Result<bool> {
        let Some(area) = self
            .view(server)
            .work_area()
            .and_then(|area| layout.area(area))
        else {
            timer.step(None)?;
            return Ok(false);
        };
        let Some((lower, upper)) = self.pan_limits(server, area) else {
            timer.step(None)?;
            return Ok(false);
        };
        let Some(output) = self.view(server).output_area().map(|area| area.to_f64()) else {
            timer.step(None)?;
            return Ok(false);
        };
        let velocity = horizontal_edge_velocity(output, area, location)
            .filter(|velocity| self.can_pan(*velocity, lower, upper));
        let Some(next) = self.step_edge_pan_target(
            timer,
            EdgeKey::Drag(generation, self.space),
            velocity,
            lower,
            upper,
        )?
        else {
            return Ok(false);
        };
        let delta = i32::try_from(self.offset - next).unwrap();
        match server.pan_scrolling_drag(&self.output, delta, false) {
            Ok(outcome) => {
                self.offset = next;
                self.centered = None;
                if next == lower || next == upper {
                    timer.step(None)?;
                }
                Ok(outcome != OperationOutcome::Unchanged)
            }
            Err(
                LayoutError::Operation(OperationError::Busy | OperationError::Unsupported)
                | LayoutError::ConstraintConflict,
            ) => {
                timer.step(None)?;
                Ok(false)
            }
            Err(error) => panic!("Invalid scrolling drag pan proposal: {error}"),
        }
    }

    pub(in super::super) fn step_drag(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        direction: crate::commands::Direction,
    ) -> bool {
        let Some(area) = self
            .view(server)
            .work_area()
            .and_then(|area| layout.area(area))
        else {
            return false;
        };
        let Some((lower, upper)) = self.pan_limits(server, area) else {
            return false;
        };
        let mut columns = BTreeMap::<i64, i64>::new();
        for window in server.mapped_windows().filter(|window| {
            self.owns(window) && !window.is_minimized() && window.scrolling_origin().is_some()
        }) {
            let slot = window.tiled_geometry().unwrap();
            let extent = match window.mode() {
                WindowMode::Normal => slot.size.w,
                WindowMode::Maximized => self.view(server).work_area().unwrap().size.w,
                WindowMode::Fullscreen => self.view(server).output_area().unwrap().size.w,
            };
            let left = self.offset + i64::from(slot.loc.x) - i64::from(area.loc.x);
            let right = left + i64::from(extent);
            columns
                .entry(left)
                .and_modify(|existing| *existing = (*existing).max(right))
                .or_insert(right);
        }
        let target_offset = match direction {
            crate::commands::Direction::Left => columns
                .iter()
                .rev()
                .find(|&(&left, _)| left < self.offset)
                .map(|(&left, _)| left.max(lower)),
            crate::commands::Direction::Right => {
                let view_right = self.offset + i64::from(area.size.w);
                columns
                    .iter()
                    .find(|&(_, &right)| right > view_right)
                    .map(|(&left, &right)| {
                        let wanted = if right - left >= i64::from(area.size.w) {
                            left
                        } else {
                            right - i64::from(area.size.w)
                        };
                        wanted.min(upper)
                    })
            }
            crate::commands::Direction::Up | crate::commands::Direction::Down => None,
        };
        let Some(target_offset) = target_offset else {
            return false;
        };
        let Ok(delta) = i32::try_from(self.offset - target_offset) else {
            return false;
        };
        match server.pan_scrolling_drag(&self.output, delta, true) {
            Ok(outcome) if outcome != OperationOutcome::Unchanged => {
                self.offset = target_offset;
                self.centered = None;
                true
            }
            Ok(_)
            | Err(
                LayoutError::Operation(OperationError::Busy | OperationError::Unsupported)
                | LayoutError::ConstraintConflict,
            ) => false,
            Err(error) => panic!("Invalid scrolling drag step proposal: {error}"),
        }
    }

    fn can_pan(&self, velocity: f64, lower: i64, upper: i64) -> bool {
        if velocity < 0. {
            self.offset > lower
        } else {
            self.offset < upper
        }
    }

    fn step_edge_pan_target(
        &self,
        timer: &mut EdgeScroll,
        key: EdgeKey,
        velocity: Option<f64>,
        lower: i64,
        upper: i64,
    ) -> io::Result<Option<i64>> {
        let Some(step) = timer.step(velocity.map(|velocity| (key, velocity)))? else {
            return Ok(None);
        };
        if step == 0 {
            return Ok(None);
        }
        let next = if step < 0 {
            (self.offset + i64::from(step)).max(lower)
        } else {
            (self.offset + i64::from(step)).min(upper)
        };
        Ok(Some(next))
    }

    fn pan_limits(
        &self,
        server: &WaylandServer,
        area: Rectangle<i32, Logical>,
    ) -> Option<(i64, i64)> {
        let mut left = None;
        let mut right = None;
        for window in server.mapped_windows().filter(|window| {
            self.owns(window) && !window.is_minimized() && window.scrolling_origin().is_some()
        }) {
            let slot = window.tiled_geometry().unwrap();
            let extent = match window.mode() {
                WindowMode::Normal => slot.size.w,
                WindowMode::Maximized => self.view(server).work_area().unwrap().size.w,
                WindowMode::Fullscreen => self.view(server).output_area().unwrap().size.w,
            };
            let start = i64::from(slot.loc.x);
            let end = start + i64::from(extent);
            left = Some(left.map_or(start, |old: i64| old.min(start)));
            right = Some(right.map_or(end, |old: i64| old.max(end)));
        }
        let lower = self.offset + left? - i64::from(area.loc.x);
        let upper = self.offset + right? - i64::from(area.loc.x) - i64::from(area.size.w);
        Some((lower, upper.max(lower)))
    }

    fn edge_velocity(
        &self,
        server: &WaylandServer,
        sample: &WindowMove,
        area: Rectangle<i32, Logical>,
    ) -> Option<f64> {
        let delta = sample.location - sample.start;
        if delta.x.abs().max(delta.y.abs()) < 8. {
            return None;
        }
        let output = self.view(server).output_area()?.to_f64();
        horizontal_edge_velocity(output, area, sample.location)
    }
}

fn horizontal_edge_velocity(
    output: Rectangle<f64, Logical>,
    area: Rectangle<i32, Logical>,
    location: Point<f64, Logical>,
) -> Option<f64> {
    if !output.contains(location)
        || location.y < f64::from(area.loc.y)
        || location.y >= f64::from(area.loc.y) + f64::from(area.size.h)
    {
        return None;
    }
    let band = (f64::from(area.size.w) / 2.).min(48.);
    let left = f64::from(area.loc.x) + band;
    let right = f64::from(area.loc.x) + f64::from(area.size.w) - band;
    if location.x < left {
        Some(-900. * ((left - location.x) / band).min(1.))
    } else if location.x > right {
        Some(900. * ((location.x - right) / band).min(1.))
    } else {
        None
    }
}
