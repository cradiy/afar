use std::io;

use elara_core::wayland::WindowMove;
use smithay::utils::Serial;

use super::*;
use crate::policy::edge_scroll::EdgeScroll;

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
        let Some(area) = server.output_work_area().and_then(|area| layout.area(area)) else {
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
        let Some(step) = timer.step(velocity.map(|velocity| (sample.serial, velocity)))? else {
            return Ok(false);
        };
        if step == 0 {
            return Ok(false);
        }
        let next = if step < 0 {
            (self.offset + i64::from(step)).max(lower)
        } else {
            (self.offset + i64::from(step)).min(upper)
        };
        let delta = i32::try_from(self.offset - next).unwrap();
        match server.pan_scrolling_move(&sample, delta) {
            Ok(outcome) => {
                self.offset = next;
                self.drop_preview = None;
                if (step < 0 && next == lower) || (step > 0 && next == upper) {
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

    fn pan_limits(
        &self,
        server: &WaylandServer,
        area: Rectangle<i32, Logical>,
    ) -> Option<(i64, i64)> {
        let mut left = None;
        let mut right = None;
        for window in server
            .mapped_windows()
            .filter(|window| !window.is_minimized() && window.scrolling_origin().is_some())
        {
            let slot = window.tiled_geometry().unwrap();
            let extent = match window.mode() {
                WindowMode::Normal => slot.size.w,
                WindowMode::Maximized => server.output_work_area().unwrap().size.w,
                WindowMode::Fullscreen => {
                    server
                        .output_configuration()
                        .unwrap()
                        .bounds()
                        .size
                        .to_i32_round()
                        .w
                }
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
        let output = server.output_configuration()?.bounds();
        if !output.contains(sample.location)
            || sample.location.y < f64::from(area.loc.y)
            || sample.location.y >= f64::from(area.loc.y) + f64::from(area.size.h)
        {
            return None;
        }
        let band = (f64::from(area.size.w) / 2.).min(48.);
        let left = f64::from(area.loc.x) + band;
        let right = f64::from(area.loc.x) + f64::from(area.size.w) - band;
        if sample.location.x < left {
            Some(-900. * ((left - sample.location.x) / band).min(1.))
        } else if sample.location.x > right {
            Some(900. * ((sample.location.x - right) / band).min(1.))
        } else {
            None
        }
    }
}
