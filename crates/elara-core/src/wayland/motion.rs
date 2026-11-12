use std::time::Instant;

use smithay::{
    backend::input::InputTime,
    utils::{Logical, Point},
};

use super::{State, WaylandServer, Window};

/// Displacement from accepted placement, sampled once for the composed frame.
#[derive(Debug)]
pub(super) struct Motion {
    offset: Point<f64, Logical>,
    rendered: Point<f64, Logical>,
    velocity: Point<f64, Logical>,
    sampled: Instant,
    held: bool,
}

impl Motion {
    pub(super) fn is_held(&self) -> bool {
        self.held
    }

    pub(super) fn hold(&mut self) {
        self.offset = self.rendered;
        self.velocity = (0., 0.).into();
        self.held = true;
    }

    pub(super) fn release(&mut self) {
        if self.held {
            self.held = false;
            self.sampled = Instant::now();
        }
    }

    fn retarget(&mut self, delta: Point<f64, Logical>, now: Instant) {
        if !self.held {
            self.integrate(now);
        }
        self.offset += delta;
        self.rendered += delta;
        self.sampled = now;
    }

    fn integrate(&mut self, now: Instant) {
        let dt = now.duration_since(self.sampled).as_secs_f64();
        self.sampled = now;
        // Analytic critically damped spring: independent of frame rate and
        // stable after stalls, without integration substeps or catch-up work.
        let omega = 32.;
        let decay = (-omega * dt).exp();
        let step = |offset: f64, velocity: f64| {
            let c = velocity + omega * offset;
            (
                (offset + c * dt) * decay,
                (velocity - omega * c * dt) * decay,
            )
        };
        (self.offset.x, self.velocity.x) = step(self.offset.x, self.velocity.x);
        (self.offset.y, self.velocity.y) = step(self.offset.y, self.velocity.y);
    }

    fn sample(&mut self, now: Instant) -> bool {
        self.integrate(now);
        self.rendered = self.offset;
        self.offset.x.abs().max(self.offset.y.abs()) >= 0.05
            || self.velocity.x.abs().max(self.velocity.y.abs()) >= 0.5
    }
}

impl Window {
    pub(super) fn motion_offset(&self) -> Point<f64, Logical> {
        self.motion
            .as_ref()
            .map_or((0., 0.).into(), |motion| motion.rendered)
    }

    pub(super) fn visual_location(&self) -> Point<f64, Logical> {
        self.displayed_location().expect("visual window is placed")
    }

    pub(super) fn animate_from(&mut self, previous: Point<i32, Logical>, now: Instant) {
        if self
            .x11()
            .is_some_and(|surface| surface.is_override_redirect())
        {
            return;
        }
        let delta = previous.to_f64() - self.location.unwrap().to_f64();
        let motion = self.motion.get_or_insert(Motion {
            offset: (0., 0.).into(),
            rendered: (0., 0.).into(),
            velocity: (0., 0.).into(),
            sampled: now,
            held: false,
        });
        motion.retarget(delta, now);
    }
}

impl WaylandServer {
    /// Enable compositor-owned placement motion. Owners must sample it before
    /// composing a frame and request another paced frame while it remains active.
    pub fn enable_motion(&mut self) {
        self.state.motion_enabled = true;
    }

    /// Advance the shared visual/input snapshot. Logical placement and protocol
    /// configure state remain unchanged. Returns whether another frame is needed.
    pub fn advance_motion(&mut self, now: Instant) -> bool {
        let mut changed = false;
        let mut active = false;
        for window in self.state.windows.values_mut() {
            let visible = window.mapped && !window.is_minimized();
            if let Some(motion) = &mut window.motion {
                if visible && motion.held {
                    continue;
                }
                changed = true;
                if visible && motion.sample(now) {
                    active = true;
                } else {
                    window.motion = None;
                }
            }
        }
        if changed {
            self.state.refresh_input_popup();
            self.state.refresh_pointer(InputTime::now());
        }
        active
    }
}

impl State {
    pub(super) fn animate_placements(&self) -> bool {
        self.motion_enabled
            && self.rendering_active
            && self.output.is_some()
            && self.output_power.enabled()
            && !self.session_lock.active()
            && self.input_activity == super::InputActivity::Enabled
    }

    pub(super) fn finish_motion(&mut self) {
        for window in self.windows.values_mut() {
            window.motion = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn motion(now: Instant) -> Motion {
        Motion {
            offset: (-100., 0.).into(),
            rendered: (-100., 0.).into(),
            velocity: (0., 0.).into(),
            sampled: now,
            held: false,
        }
    }

    #[test]
    fn spring_sampling_is_refresh_rate_independent_and_settles_after_a_stall() {
        let start = Instant::now();
        let mut samples = Vec::new();
        for hz in [60, 144] {
            let mut motion = motion(start);
            for frame in 1..=hz / 4 {
                assert!(
                    motion
                        .sample(start + Duration::from_secs_f64(f64::from(frame) / f64::from(hz)))
                );
            }
            samples.push(motion.offset);
            assert!(!motion.sample(start + Duration::from_secs(2)));
        }
        assert!((samples[0].x - samples[1].x).abs() < 0.000001);
    }

    #[test]
    fn reversing_the_target_preserves_position_and_momentum() {
        let start = Instant::now();
        let mut motion = motion(start);
        let turn = start + Duration::from_millis(60);
        motion.sample(turn);
        let previous = motion.offset.x + 100.;
        motion.retarget((100., 0.).into(), turn);
        assert!((motion.offset.x - previous).abs() < 0.000001);
        motion.sample(turn + Duration::from_millis(1));
        assert!(
            motion.offset.x > previous,
            "reversing the target reset the existing forward velocity"
        );
        assert!(!motion.sample(start + Duration::from_secs(2)));
    }

    #[test]
    fn between_frame_requests_do_not_restart_time_or_advance_the_rendered_snapshot() {
        let start = Instant::now();
        let mut reference = motion(start);
        let mut frequent = motion(start);
        for millis in 1..120 {
            frequent.retarget((0., 0.).into(), start + Duration::from_millis(millis));
            assert_eq!(frequent.rendered, (-100., 0.).into());
        }
        let frame = start + Duration::from_millis(120);
        reference.sample(frame);
        frequent.sample(frame);
        assert!((reference.rendered.x - frequent.rendered.x).abs() < 0.000001);
    }
}
