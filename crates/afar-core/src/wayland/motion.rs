use std::time::Instant;

use smithay::{
    backend::input::InputTime,
    utils::{Logical, Point, Rectangle, Scale, Size},
};

use super::{Resource, State, WaylandServer, Window, WindowId, WlSurface};

/// Visual transition style used for Dock launch, minimize, and restore animations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DockAnimation {
    #[default]
    Genie,
    Scale,
    Card,
    Suck,
    Fold,
    Vortex,
}

/// Validated controls for compositor-owned visual transitions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Animations {
    enabled: bool,
    speed: f64,
    dock: DockAnimation,
}

impl Animations {
    pub fn new(enabled: bool, speed: f64) -> Option<Self> {
        (speed.is_finite() && (0.1..=10.).contains(&speed)).then_some(Self {
            enabled,
            speed,
            dock: DockAnimation::default(),
        })
    }

    pub fn with_dock(mut self, dock: DockAnimation) -> Self {
        self.dock = dock;
        self
    }

    pub fn enabled(self) -> bool {
        self.enabled
    }

    pub fn speed(self) -> f64 {
        self.speed
    }

    pub fn dock(self) -> DockAnimation {
        self.dock
    }
}

impl Default for Animations {
    fn default() -> Self {
        Self {
            enabled: true,
            speed: 1.,
            dock: DockAnimation::default(),
        }
    }
}

/// Visual elevation, scale, and separation arc applied during a tiled swap.
#[derive(Debug, Clone, Copy)]
struct SwapEffect {
    arc_offset: Point<f64, Logical>,
    arc_velocity: Point<f64, Logical>,
    scale_offset: f64,
    scale_velocity: f64,
    omega: f64,
}

impl SwapEffect {
    fn retarget(
        current: Option<Self>,
        arc_peak: Point<f64, Logical>,
        scale_peak: f64,
        omega: f64,
        speed: f64,
    ) -> Self {
        let gain = omega * speed * std::f64::consts::E;
        let arc_velocity = Point::from((arc_peak.x * gain, arc_peak.y * gain));
        let scale_velocity = scale_peak * gain;
        match current {
            Some(mut existing) => {
                existing.arc_velocity = arc_velocity;
                existing.scale_velocity = scale_velocity;
                existing.omega = omega;
                existing
            }
            None => Self {
                arc_offset: (0., 0.).into(),
                arc_velocity,
                scale_offset: 0.,
                scale_velocity,
                omega,
            },
        }
    }
}

/// Displacement from accepted placement, sampled once for the composed frame.
#[derive(Debug)]
pub(super) struct Motion {
    offset: Point<f64, Logical>,
    rendered: Point<f64, Logical>,
    velocity: Point<f64, Logical>,
    sampled: Instant,
    speed: f64,
    held: bool,
    extent: Option<Extent>,
    swap: Option<SwapEffect>,
}

#[derive(Debug)]
struct Extent {
    target: Size<i32, Logical>,
    offset: Point<f64, Logical>,
    rendered: Point<f64, Logical>,
    velocity: Point<f64, Logical>,
    pending: bool,
}

impl Motion {
    pub(super) fn new(now: Instant, speed: f64) -> Self {
        Self {
            offset: (0., 0.).into(),
            rendered: (0., 0.).into(),
            velocity: (0., 0.).into(),
            sampled: now,
            speed,
            held: false,
            extent: None,
            swap: None,
        }
    }

    pub(super) fn rendered(&self) -> Point<f64, Logical> {
        self.rendered
    }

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

    pub(super) fn set_speed(&mut self, speed: f64, now: Instant) {
        if !self.held {
            self.integrate(now);
        }
        self.speed = speed;
    }

    pub(super) fn retarget(&mut self, delta: Point<f64, Logical>, now: Instant) {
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
        let omega = self.swap.as_ref().map_or(32. * self.speed, |swap| swap.omega * self.speed);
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
        if let Some(extent) = &mut self.extent {
            (extent.offset.x, extent.velocity.x) = step(extent.offset.x, extent.velocity.x);
            (extent.offset.y, extent.velocity.y) = step(extent.offset.y, extent.velocity.y);
        }
        if let Some(swap) = &mut self.swap {
            (swap.arc_offset.x, swap.arc_velocity.x) =
                step(swap.arc_offset.x, swap.arc_velocity.x);
            (swap.arc_offset.y, swap.arc_velocity.y) =
                step(swap.arc_offset.y, swap.arc_velocity.y);
            (swap.scale_offset, swap.scale_velocity) = step(swap.scale_offset, swap.scale_velocity);
        }
    }

    pub(super) fn sample(&mut self, now: Instant) -> bool {
        self.integrate(now);
        self.rendered = self.offset;
        let position = self.offset.x.abs().max(self.offset.y.abs()) >= 0.05
            || self.velocity.x.abs().max(self.velocity.y.abs()) >= 0.5;
        let size = self.extent.as_mut().is_some_and(|extent| {
            extent.rendered = extent.offset;
            let active = extent.offset.x.abs().max(extent.offset.y.abs()) >= 0.05
                || extent.velocity.x.abs().max(extent.velocity.y.abs()) >= 0.5;
            if !active {
                extent.offset = (0., 0.).into();
                extent.rendered = (0., 0.).into();
                extent.velocity = (0., 0.).into();
            }
            active
        });
        let swap = self.swap.as_ref().is_some_and(|swap| {
            swap.arc_offset.x.abs().max(swap.arc_offset.y.abs()) >= 0.05
                || swap.arc_velocity.x.abs().max(swap.arc_velocity.y.abs()) >= 0.5
                || swap.scale_offset.abs() >= 0.0005
                || swap.scale_velocity.abs() >= 0.005
        });
        if !swap {
            self.swap = None;
        }
        position || size || swap
    }
}

#[derive(PartialEq)]
struct MotionGeometry {
    offset: Point<f64, Logical>,
    extent: Option<Size<f64, Logical>>,
    opening: f64,
    swap_arc: Point<f64, Logical>,
    swap_scale: f64,
}

impl Window {
    pub(super) fn swap_arc_offset(&self) -> Point<f64, Logical> {
        self.motion
            .as_ref()
            .and_then(|motion| motion.swap.as_ref())
            .map_or((0., 0.).into(), |swap| swap.arc_offset)
    }

    pub(super) fn swap_scale_offset(&self) -> f64 {
        self.motion
            .as_ref()
            .and_then(|motion| motion.swap.as_ref())
            .map_or(0., |swap| swap.scale_offset)
    }

    fn motion_geometry(&self) -> MotionGeometry {
        let extent = self
            .motion
            .as_ref()
            .and_then(|motion| motion.extent.as_ref())
            .map(|_| self.layout_displayed_size().unwrap());
        MotionGeometry {
            offset: self.motion_offset(),
            extent,
            opening: self
                .visual
                .opening
                .as_ref()
                .map_or(0., |opening| opening.fade.rendered),
            swap_arc: self.swap_arc_offset(),
            swap_scale: self.swap_scale_offset(),
        }
    }

    pub(super) fn motion_offset(&self) -> Point<f64, Logical> {
        self.motion
            .as_ref()
            .map_or((0., 0.).into(), |motion| motion.rendered)
    }

    pub(super) fn visual_location(&self) -> Point<f64, Logical> {
        self.displayed_location().expect("visual window is placed")
    }

    pub(super) fn animate_offset(
        &mut self,
        delta: Point<f64, Logical>,
        now: Instant,
        speed: f64,
    ) {
        if self
            .x11()
            .is_some_and(|surface| surface.is_override_redirect())
        {
            return;
        }
        let motion = self.motion.get_or_insert_with(|| Motion::new(now, speed));
        motion.retarget(delta, now);
    }

    pub(super) fn focus_weight(&self, is_focused: bool) -> f32 {
        self.visual.focus.as_ref().map_or(
            if is_focused { 1.0 } else { 0.0 },
            super::transition::FocusTransition::value,
        )
    }

    pub(super) fn animate_from(&mut self, previous: Point<i32, Logical>, now: Instant, speed: f64) {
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
            speed,
            held: false,
            extent: None,
            swap: None,
        });
        motion.retarget(delta, now);
    }

    pub(super) fn apply_swap(
        &mut self,
        arc_peak: Point<f64, Logical>,
        scale_peak: f64,
        kick_peak: Point<f64, Logical>,
        omega: f64,
        now: Instant,
        speed: f64,
    ) {
        let motion = self.motion.get_or_insert_with(|| Motion::new(now, speed));
        motion.integrate(now);
        let gain = omega * motion.speed * std::f64::consts::E;
        motion.velocity.x += kick_peak.x * gain;
        motion.velocity.y += kick_peak.y * gain;
        motion.swap = Some(SwapEffect::retarget(
            motion.swap,
            arc_peak,
            scale_peak,
            omega,
            motion.speed,
        ));
    }

    /// Size of the sampled scene, independent of configure acknowledgement.
    pub fn displayed_size(&self) -> Option<Size<f64, Logical>> {
        self.layout_displayed_size().map(|size| {
            let loc = self
                .location
                .map_or((0., 0.).into(), |l| l.to_f64() + self.motion_offset());
            let size = self.visual.opening.as_ref().map_or(size, |opening| {
                opening.geometry(Rectangle::new(loc, size)).size
            });
            let scale = (1.0 + self.swap_scale_offset()).max(0.1);
            (size.w * scale, size.h * scale).into()
        })
    }

    pub(super) fn layout_displayed_size(&self) -> Option<Size<f64, Logical>> {
        self.animated_extent()
            .or_else(|| self.geometry().map(|geometry| geometry.size.to_f64()))
    }

    fn animated_extent(&self) -> Option<Size<f64, Logical>> {
        let extent = self.motion.as_ref()?.extent.as_ref()?;
        Some(
            (
                (f64::from(extent.target.w) + extent.rendered.x).max(1.),
                (f64::from(extent.target.h) + extent.rendered.y).max(1.),
            )
                .into(),
        )
    }

    pub(super) fn visual_geometry_before_commit(
        &self,
        previous_size: Size<i32, Logical>,
    ) -> Option<Rectangle<f64, Logical>> {
        let target = Rectangle::new(
            self.location?.to_f64() + self.motion_offset(),
            self.animated_extent().unwrap_or(previous_size.to_f64()),
        );
        Some(
            self.visual
                .opening
                .as_ref()
                .map_or(target, |opening| opening.geometry(target)),
        )
    }

    pub(super) fn has_dock_opening(&self) -> bool {
        self.visual
            .opening
            .as_ref()
            .is_some_and(super::transition::Opening::is_dock)
    }

    pub(super) fn clips_content_to_displayed_size(&self) -> bool {
        self.motion
            .as_ref()
            .is_some_and(|motion| motion.extent.is_some())
    }

    pub(super) fn layout_content_scale(&self) -> Scale<f64> {
        1.0.into()
    }

    pub(super) fn content_scale(&self) -> Scale<f64> {
        if self
            .motion
            .as_ref()
            .is_none_or(|motion| motion.swap.is_none())
            && self.visual.opening.is_none()
        {
            return 1.0.into();
        }
        let base = self.layout_displayed_size().unwrap();
        let shown = self.displayed_size().unwrap();
        (shown.w / base.w, shown.h / base.h).into()
    }

    pub(super) fn animate_size(&mut self, target: Size<i32, Logical>, now: Instant, speed: f64) {
        let previous = self.layout_displayed_size().unwrap();
        self.animate_from(self.location.unwrap(), now, speed);
        let motion = self.motion.as_mut().unwrap();
        if let Some(extent) = &mut motion.extent {
            let delta = (
                f64::from(extent.target.w) - f64::from(target.w),
                f64::from(extent.target.h) - f64::from(target.h),
            )
                .into();
            extent.offset += delta;
            extent.rendered += delta;
            extent.target = target;
            extent.pending = true;
        } else {
            let offset = (
                previous.w - f64::from(target.w),
                previous.h - f64::from(target.h),
            )
                .into();
            motion.extent = Some(Extent {
                target,
                offset,
                rendered: offset,
                velocity: (0., 0.).into(),
                pending: true,
            });
        }
    }

    pub(super) fn complete_size_motion(&mut self, animate: bool) {
        if !animate {
            self.stop_size_motion();
            return;
        }
        let actual = self.geometry().unwrap().size;
        let Some(extent) = self
            .motion
            .as_ref()
            .and_then(|motion| motion.extent.as_ref())
        else {
            return;
        };
        if extent.target != actual {
            self.animate_size(actual, Instant::now(), self.motion.as_ref().unwrap().speed);
        }
        let motion = self.motion.as_mut().unwrap();
        if let Some(extent) = &mut motion.extent {
            extent.pending = false;
            let active = extent.offset.x.abs().max(extent.offset.y.abs()) >= 0.05
                || extent.velocity.x.abs().max(extent.velocity.y.abs()) >= 0.5;
            if !active {
                motion.extent = None;
            }
        }
        if motion.extent.is_none()
            && motion.swap.is_none()
            && motion.offset.x.abs().max(motion.offset.y.abs()) < 0.05
            && motion.velocity.x.abs().max(motion.velocity.y.abs()) < 0.5
        {
            self.motion = None;
        }
    }

    pub(super) fn stop_size_motion(&mut self) {
        if let Some(motion) = &mut self.motion {
            motion.extent = None;
            if motion.swap.is_none()
                && motion.offset.x.abs().max(motion.offset.y.abs()) < 0.05
                && motion.velocity.x.abs().max(motion.velocity.y.abs()) < 0.5
            {
                self.motion = None;
            }
        }
    }

    pub(super) fn settle_motion(&mut self) {
        let Some(motion) = &mut self.motion else {
            return;
        };
        motion.offset = (0., 0.).into();
        motion.rendered = (0., 0.).into();
        motion.velocity = (0., 0.).into();
        motion.swap = None;
        if let Some(extent) = &mut motion.extent {
            extent.offset = (0., 0.).into();
            extent.rendered = (0., 0.).into();
            extent.velocity = (0., 0.).into();
        }
        if !motion.extent.as_ref().is_some_and(|extent| extent.pending) {
            self.motion = None;
        }
    }
}

impl WaylandServer {
    /// Apply controls without resetting active transitions or replaying old ones.
    pub fn set_animations(&mut self, settings: Animations) {
        if self.state.animations == settings {
            return;
        }
        let now = Instant::now();
        let old_speed = self.state.animations.speed();
        let dock_changed = self.state.animations.dock != settings.dock;
        for closing in &mut self.state.closing {
            closing.fade.integrate(now, old_speed);
            if dock_changed {
                closing.set_dock_style(settings.dock);
            }
        }
        for closing in &mut self.state.layers.closing {
            closing.fade.integrate(now, old_speed);
        }
        for layer in &mut self.state.layers.surfaces {
            if let Some(opening) = &mut layer.opening {
                opening.integrate(now, old_speed);
            }
            if let Some(motion) = &mut layer.motion {
                motion.set_speed(settings.speed, now);
            }
            if !settings.enabled {
                layer.motion = None;
                layer.opening = None;
            }
        }
        self.state.update_animated_windows(|window| {
            if let Some(opening) = &mut window.visual.opening {
                opening.fade.integrate(now, old_speed);
                if dock_changed {
                    opening.set_dock_style(settings.dock);
                }
            }
            if let Some(focus) = &mut window.visual.focus {
                focus.integrate(now, old_speed);
            }
            if let Some(motion) = &mut window.motion {
                motion.set_speed(settings.speed, now);
                if !settings.enabled && !motion.held {
                    window.settle_motion();
                }
            }
            if !settings.enabled {
                window.visual.opening = None;
                window.visual.focus = None;
            }
        });
        if dock_changed {
            self.state.output_update = true;
        }
        if !settings.enabled {
            self.state.output_update = true;
            self.state.finish_visuals();
            self.state.switcher.settle(None);
            self.state.overview.settle(None);
            self.state.snap_overlay.settle(None);
            self.state.settle_tabs(None);
        }
        self.state.animations = settings;
        self.state.refresh_window_suspensions();
        self.state.refresh_input_popup();
        self.state.refresh_pointer(InputTime::now());
    }

    /// Enable compositor-owned placement motion. Owners must sample it before
    /// composing a frame and request another paced frame while it remains active.
    pub fn enable_motion(&mut self) {
        self.state.motion_enabled = true;
    }

    /// Clear spurious position slide introduced when a newly mapped window is
    /// provisionally placed and immediately tiled during the same reconciliation
    /// pass, preserving its opening transition and any active size/swap state.
    pub fn settle_initial_position_motion(&mut self, id: &WindowId) {
        let Some(window) = self
            .state
            .windows
            .get_mut(&id.surface)
            .filter(|window| window.id == *id)
        else {
            return;
        };
        if let Some(motion) = &mut window.motion {
            motion.offset = (0., 0.).into();
            motion.rendered = (0., 0.).into();
            motion.velocity = (0., 0.).into();
            if motion.extent.is_none() && motion.swap.is_none() {
                window.motion = None;
            }
        }
    }

    /// Advance the shared visual/input snapshot without changing logical placement
    /// or requesting client resizes. Offscreen repaint hints follow visibility.
    /// Returns whether another frame is needed.
    pub fn advance_motion(&mut self, now: Instant) -> bool {
        let mut changed = false;
        let mut active = self.state.advance_bell(now);
        let speed = self.state.animations.speed();
        active |= self.state.switcher.advance(now, speed);
        active |= self.state.overview.advance(now, speed);
        active |= self.state.snap_overlay.advance(now, speed);
        active |= self.state.advance_tabs(now, speed);
        let had_closing = !self.state.closing.is_empty();
        for index in 0..self.state.closing.len() {
            if let Some(surface) = self.state.closing[index].minimizing_surface().cloned()
                && let Some(destination) = self.state.minimize_destination(&surface)
            {
                let edge = self
                    .state
                    .windows
                    .get(&surface)
                    .map(|window| self.state.dock_edge(window, destination));
                self.state.closing[index].update_destination(destination, edge);
            }
        }
        self.state
            .closing
            .retain_mut(|closing| closing.fade.sample(now, speed));
        changed |= had_closing;
        active |= !self.state.closing.is_empty();
        let had_closing_layers = !self.state.layers.closing.is_empty();
        self.state
            .layers
            .closing
            .retain_mut(|closing| closing.fade.sample(now, speed));
        changed |= had_closing_layers;
        active |= !self.state.layers.closing.is_empty();
        let (layers_changed, layers_active) = self.state.advance_layers(now, speed);
        changed |= layers_changed;
        active |= layers_active;
        for index in 0..self.state.stacking.len() {
            let surface = self.state.stacking[index].surface.clone();
            if self.state.windows[&surface]
                .visual
                .opening
                .as_ref()
                .is_some_and(super::transition::Opening::tracks_dock)
                && let Some(destination) = self.state.minimize_destination(&surface)
            {
                let edge = self.state.dock_edge(&self.state.windows[&surface], destination);
                if let Some(opening) =
                    &mut self.state.windows.get_mut(&surface).unwrap().visual.opening
                {
                    opening.update_dock_origin(destination, edge);
                }
            }
        }
        self.state.update_animated_windows(|window| {
            if window.is_changing_mode() || window.mode() != super::WindowMode::Normal {
                window.stop_size_motion();
            }
            let visible = window.mapped && !window.is_minimized();
            if let Some(opening) = &mut window.visual.opening {
                changed = true;
                if visible && opening.fade.sample(now, speed) {
                    active = true;
                } else {
                    window.visual.opening = None;
                }
            }
            if let Some(focus) = &mut window.visual.focus {
                if visible && focus.sample(now, speed) {
                    active = true;
                } else {
                    window.visual.focus = None;
                }
            }
            if let Some(motion) = &mut window.motion {
                if visible && motion.held {
                    return;
                }
                changed = true;
                if visible && motion.sample(now) {
                    active = true;
                } else if !visible || !motion.extent.as_ref().is_some_and(|extent| extent.pending) {
                    window.motion = None;
                }
            }
        });
        if changed {
            self.state.refresh_window_suspensions();
            self.state.refresh_input_popup();
            self.state.refresh_pointer(InputTime::now());
        }
        active
    }
}

impl State {
    pub(super) fn update_animated_windows(&mut self, mut update: impl FnMut(&mut Window)) {
        for index in 0..self.stacking.len() {
            let window = self.windows.get_mut(&self.stacking[index].surface).unwrap();
            if window.motion.is_none()
                && window.visual.opening.is_none()
                && window.visual.focus.is_none()
            {
                continue;
            }
            let previous = window.motion_geometry();
            update(window);
            if !window.is_minimized() && previous != window.motion_geometry() {
                let surface = window.surface().clone();
                self.refresh_animated_output_trees(&surface);
            }
        }
    }

    fn refresh_animated_output_trees(&mut self, surface: &WlSurface) {
        let root = surface.id();
        self.refresh_output_tree(surface);
        let count = self.popup_order.get(&root).map_or(0, Vec::len);
        for index in 0..count {
            let popup = &self.popups[&self.popup_order[&root][index].surface];
            let surface = popup.native.wl_surface().clone();
            self.refresh_output_tree(&surface);
        }
    }

    pub(super) fn animate_placements(&self) -> bool {
        self.motion_enabled
            && self.animations.enabled
            && self.rendering_active
            && !self.outputs.is_empty()
            && self.output_power_enabled()
            && !self.session_lock.active()
            && self.input_activity == super::InputActivity::Enabled
    }

    pub(super) fn finish_output_motion(&mut self, identity: &smithay::output::WeakOutput) {
        self.bell.clear_output(identity);
        self.switcher.settle(Some(identity));
        self.overview.settle(Some(identity));
        self.snap_overlay.settle(Some(identity));
        self.settle_tabs(Some(identity));
        self.dock_targets.remove_output(identity);
        self.closing
            .retain(|closing| closing.output.as_ref() != Some(identity));
        self.layers
            .closing
            .retain(|closing| closing.output.as_ref() != Some(identity));
        for layer in self
            .layers
            .surfaces
            .iter_mut()
            .filter(|layer| layer.output.as_ref() == Some(identity))
        {
            layer.motion = None;
            layer.opening = None;
            layer.visual = Default::default();
        }
        for window in self.windows.values_mut().filter(|window| {
            window
                .output
                .as_ref()
                .is_some_and(|output| output == identity)
        }) {
            window.motion = None;
            window.visual = Default::default();
        }
    }

    pub(super) fn finish_motion(&mut self) {
        self.switcher = Default::default();
        self.overview = Default::default();
        self.settle_tabs(None);
        for layer in &mut self.layers.surfaces {
            layer.motion = None;
            layer.opening = None;
        }
        self.update_animated_windows(|window| {
            window.motion = None;
            window.visual.opening = None;
            window.visual.focus = None;
        });
        self.finish_visuals();
    }
}

impl WaylandServer {
    /// Animate a tiled window swap with elevation, scale separation, and directional feedback.
    pub fn animate_window_swap(
        &mut self,
        moved: &[WindowId],
        displaced: &[WindowId],
        direction: Point<i32, Logical>,
    ) {
        if !self.state.animate_placements() || direction == (0, 0).into() {
            return;
        }
        let now = Instant::now();
        let speed = self.state.animations.speed();
        let horizontal = direction.x.abs() >= direction.y.abs();
        let eligible = |window: &Window| {
            window.location.is_some()
                && !window.is_minimized()
                && window.mode() == super::WindowMode::Normal
                && !window
                    .x11()
                    .is_some_and(|surface| surface.is_override_redirect())
        };

        let mut moved_on_screen = false;
        let mut eligible_moved = Vec::with_capacity(moved.len());
        for id in moved {
            if let Some(window) = self.state.windows.get(&id.surface)
                && eligible(window)
            {
                if window.motion.as_ref().is_some_and(|motion| {
                    motion.rendered.x.abs().max(motion.rendered.y.abs()) >= 8.0
                }) {
                    moved_on_screen = true;
                }
                eligible_moved.push(id.clone());
            }
        }
        if eligible_moved.is_empty() {
            return;
        }

        let mut raised = false;
        for id in &eligible_moved {
            raised |= self.state.raise_window_branch(&id.surface);
        }

        let (moved_arc, displaced_arc, moved_scale, displaced_scale, kick, omega) =
            if moved_on_screen {
                let arc = if horizontal { (0., -18.) } else { (16., 0.) };
                let opp = if horizontal { (0., 14.) } else { (-14., 0.) };
                (arc.into(), opp.into(), 0.024, -0.048, (0., 0.).into(), 18.)
            } else {
                let dx = f64::from(direction.x.signum());
                let dy = f64::from(direction.y.signum());
                let arc = if horizontal { (0., -10.) } else { (10., 0.) };
                let opp = if horizontal { (0., 12.) } else { (-12., 0.) };
                let kick = Point::from((-dx * 110., -dy * 80.));
                (arc.into(), opp.into(), -0.055, -0.060, kick, 18.)
            };

        let mut applied = false;
        for id in &eligible_moved {
            if let Some(window) = self.state.windows.get_mut(&id.surface) {
                window.apply_swap(moved_arc, moved_scale, kick, omega, now, speed);
                applied = true;
            }
        }
        for id in displaced {
            if eligible_moved.contains(id) {
                continue;
            }
            if let Some(window) = self.state.windows.get_mut(&id.surface)
                && eligible(window)
            {
                window.apply_swap(
                    displaced_arc,
                    displaced_scale,
                    (0., 0.).into(),
                    omega,
                    now,
                    speed,
                );
                applied = true;
            }
        }
        if raised || applied {
            self.state.output_update = true;
            self.state.refresh_window_suspensions();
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
            speed: 1.,
            held: false,
            extent: None,
            swap: None,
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
    fn speed_scales_travel_time_and_live_changes_preserve_momentum_and_rendered_state() {
        let start = Instant::now();
        let mut normal = motion(start);
        let mut slow = motion(start);
        slow.set_speed(0.25, start);
        normal.sample(start + Duration::from_millis(60));
        slow.sample(start + Duration::from_millis(240));
        assert!((normal.rendered.x - slow.rendered.x).abs() < 0.000001);

        let turn = start + Duration::from_millis(90);
        let mut reference = motion(start);
        reference.sample(turn);
        let rendered = normal.rendered;
        normal.set_speed(0.25, turn);
        assert!((normal.offset.x - reference.offset.x).abs() < 0.000001);
        assert!((normal.velocity.x - reference.velocity.x).abs() < 0.000001);
        assert_eq!(normal.rendered, rendered);
        let position = normal.offset;
        normal.sample(turn + Duration::from_millis(1));
        assert!(
            normal.offset.x > position.x,
            "retiming lost forward momentum"
        );
        assert!(!normal.sample(start + Duration::from_secs(10)));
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
