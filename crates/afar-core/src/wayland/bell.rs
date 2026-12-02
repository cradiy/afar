use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::{element::Id, utils::CommitCounter},
    output::WeakOutput,
    reexports::wayland_server::DisplayHandle,
    utils::{Logical, Point, Rectangle, Scale},
    wayland::xdg_system_bell::{XdgSystemBellHandler, XdgSystemBellState},
};

use super::{
    InputActivity, Resource, State, WindowId, WindowMapping, WindowMode, WlSurface,
    appearance::{AppearanceRenderer, Ring, RingElement, Shape},
};

const DURATION: Duration = Duration::from_millis(180);

pub(super) struct Bell {
    _global: XdgSystemBellState,
    flash: Option<Flash>,
}

struct Flash {
    window: Option<WindowMapping>,
    output: WeakOutput,
    started: Instant,
    strength: f32,
    id: Id,
    revision: CommitCounter,
}

impl Bell {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: XdgSystemBellState::new::<State>(display),
            flash: None,
        }
    }

    pub fn active(&self) -> bool {
        self.flash.is_some()
    }

    pub fn clear(&mut self) {
        self.flash = None;
    }
}

impl Bell {
    pub(super) fn replace_output(&mut self, previous: &WeakOutput, current: &WeakOutput) {
        if let Some(flash) = &mut self.flash
            && &flash.output == previous
        {
            flash.output = current.clone();
        }
    }

    pub(super) fn clear_output(&mut self, identity: &WeakOutput) {
        if self
            .flash
            .as_ref()
            .is_some_and(|flash| &flash.output == identity)
        {
            self.clear();
        }
    }
}

impl State {
    fn bell_bounds(
        &self,
        target: Option<&WindowMapping>,
        identity: &WeakOutput,
    ) -> Option<(Rectangle<f64, Logical>, u32)> {
        if self.session_lock.active()
            || !self.rendering_active
            || self.input_activity != InputActivity::Enabled
        {
            return None;
        }
        let output = self.outputs.get(identity)?;
        if !output.power.enabled() {
            return None;
        }
        let output = output.configuration.bounds();
        match target {
            None => Some((output, 0)),
            Some(target) => {
                let window = self.window(target.id())?;
                if window.mapping_order() != Some(target.sequence)
                    || window.is_minimized()
                    || window.location().is_none()
                {
                    return None;
                }
                let rect = Rectangle::new(window.visual_location(), window.displayed_size()?);
                rect.overlaps(output).then_some((
                    rect,
                    if window.mode() == WindowMode::Normal {
                        self.appearance.corner_radius
                    } else {
                        0
                    },
                ))
            }
        }
    }

    pub(super) fn refresh_bell(&mut self) {
        if self.bell.flash.as_ref().is_some_and(|flash| {
            self.bell_bounds(flash.window.as_ref(), &flash.output)
                .is_none()
        }) {
            self.bell.clear();
            self.output_update = true;
        }
    }

    pub(super) fn advance_bell(&mut self, now: Instant) -> bool {
        self.refresh_bell();
        let Some(flash) = &mut self.bell.flash else {
            return false;
        };
        let elapsed = now.saturating_duration_since(flash.started);
        self.output_update = true;
        if elapsed >= DURATION {
            self.bell.clear();
            return false;
        }
        flash.strength = (1. - elapsed.as_secs_f32() / DURATION.as_secs_f32()).powi(2);
        flash.revision.increment();
        true
    }

    pub(super) fn bell_element<R: AppearanceRenderer>(
        &self,
        window: Option<&WindowId>,
        programs: Option<&R::Programs>,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
        output: Option<&WeakOutput>,
    ) -> Option<RingElement<R>> {
        let flash = self.bell.flash.as_ref()?;
        if flash.window.as_ref().map(WindowMapping::id) != window {
            return None;
        }
        if output.is_some_and(|output| *output != flash.output) {
            return None;
        }
        let (rect, radius) = self.bell_bounds(flash.window.as_ref(), &flash.output)?;
        // Keep the pulse inside its target, including fullscreen/output edges.
        let width = 3f64.min(rect.size.w / 4.).min(rect.size.h / 4.);
        let mut shape = Shape::new(rect, radius, origin, scale);
        shape.rect.loc += Point::from((width * scale.x, width * scale.y));
        shape.rect.size.w -= 2. * width * scale.x;
        shape.rect.size.h -= 2. * width * scale.y;
        shape.radius = (shape.radius - width).max(0.);
        let strength = flash.strength;
        let ring = Ring {
            id: flash.id.clone(),
            commit: flash.revision,
            shape,
            width,
            color: [strength, 0.7 * strength, 0.2 * strength, strength],
        };
        let output = self
            .outputs
            .get(&flash.output)
            .unwrap()
            .configuration
            .bounds();
        RingElement::new(
            ring,
            programs
                .expect("active visual bells prepare appearance programs")
                .clone(),
            Some(Rectangle::new(
                (output.loc - origin.to_f64()).to_physical(scale),
                output.size.to_physical(scale),
            )),
        )
    }
}

impl State {
    pub(super) fn ring_window(&mut self, surface: &WlSurface) {
        self.ring_bell(Some(surface.clone()));
    }

    pub(super) fn ring_bell(&mut self, surface: Option<WlSurface>) {
        let window = match surface {
            Some(surface) => {
                let Some(window) = self.windows.get(&surface.id()) else {
                    return;
                };
                let Some(mapping) = window.mapping() else {
                    return;
                };
                Some(mapping)
            }
            None => None,
        };
        let output = match window.as_ref() {
            Some(window) => self
                .window(window.id())
                .and_then(|window| self.window_output(window)),
            None => self.outputs.focused(),
        }
        .map(|output| output.output.downgrade());
        let Some(output) = output else {
            return;
        };
        if self.bell_bounds(window.as_ref(), &output).is_none() {
            return;
        }
        self.refresh_bell();
        if self.bell.active() {
            // Coalesce bursts without extending the pulse or queuing more work.
            return;
        }
        self.bell.flash = Some(Flash {
            window,
            output,
            started: Instant::now(),
            strength: 1.,
            id: Id::new(),
            revision: CommitCounter::default(),
        });
        self.output_update = true;
    }
}

impl XdgSystemBellHandler for State {
    fn ring(&mut self, surface: Option<WlSurface>) {
        self.ring_bell(surface);
    }
}
