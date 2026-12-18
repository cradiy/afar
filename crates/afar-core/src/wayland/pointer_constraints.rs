use std::collections::HashSet;

use smithay::{
    backend::{input::InputTime, renderer::utils::RendererSurfaceStateUserData},
    input::pointer::{CursorIcon, PointerHandle},
    utils::{Logical, Point},
    wayland::{
        compositor::{SurfaceAttributes, with_states},
        pointer_constraints::{
            ConstraintRemove, PointerConstraint, PointerConstraintsHandler,
            PointerConstraintsState, with_pointer_constraint,
        },
    },
};

use super::{
    CursorImage, InputActivity, ObjectId, Resource, State, WaylandServer, WindowId, WlSurface,
};

mod region;
use region::Region;

#[derive(Default)]
pub(super) struct Constraints {
    manager: Option<PointerConstraintsState>,
    active: Option<Active>,
    requested: HashSet<ObjectId>,
    pending: Option<Pending>,
    blocked: Option<(ObjectId, WindowId)>,
    hint: Option<(WlSurface, WindowId, Point<f64, Logical>)>,
    dirty: bool,
}

struct Pending {
    surface: ObjectId,
    locked: bool,
    region: Region,
}

impl Constraints {
    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn is_idle(&self) -> bool {
        !self.dirty && self.active.is_none()
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn surface_committed(&mut self, surface: &ObjectId) {
        self.dirty |= self.requested.contains(surface);
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| &pending.surface == surface)
        {
            self.pending = None;
        }
    }
}

struct Active {
    surface: WlSurface,
    window: WindowId,
    transform: super::scene::SurfaceTransform,
    region: Region,
    locked: bool,
}

impl WaylandServer {
    /// Publish standard zwp_pointer_constraints_v1 v1 on a backend that can
    /// continue relative motion while its compositor cursor is locked.
    pub fn enable_pointer_constraints(&mut self) {
        assert!(self.state.relative_pointer.is_some());
        assert!(self.state.pointer_constraints.manager.is_none());
        self.state.pointer_constraints.manager = Some(PointerConstraintsState::new::<State>(
            &self.display.handle(),
        ));
    }

    /// Release only the captured window's current constraint. Keep it suppressed
    /// until pointer focus leaves the surface or keyboard focus leaves the window.
    pub fn release_pointer_constraint(&mut self, target: &WindowId) -> bool {
        let Some(active) = self
            .state
            .pointer_constraints
            .active
            .as_ref()
            .filter(|active| &active.window == target)
        else {
            return false;
        };
        self.state.pointer_constraints.blocked = Some((active.surface.id(), active.window.clone()));
        self.state.deactivate_constraint();
        self.state
            .set_cursor_image(CursorImage::Named(CursorIcon::Default));
        true
    }
}

impl State {
    fn deactivate_constraint(&mut self) {
        if let Some(active) = self.pointer_constraints.active.take() {
            with_pointer_constraint(&active.surface, &self.pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.deactivate();
                }
            });
            if with_pointer_constraint(&active.surface, &self.pointer, |constraint| {
                constraint.is_none()
            }) {
                self.pointer_constraints
                    .requested
                    .remove(&active.surface.id());
            }
        }
    }

    fn constraint_region(&self, surface: &WlSurface) -> Option<(bool, Region)> {
        let (locked, region) = with_pointer_constraint(surface, &self.pointer, |constraint| {
            constraint.map(|constraint| {
                (
                    matches!(&*constraint, PointerConstraint::Locked(_)),
                    constraint.region().cloned(),
                )
            })
        })?;
        let (size, input) = with_states(surface, |states| {
            let size = states
                .data_map
                .get::<RendererSurfaceStateUserData>()?
                .lock()
                .unwrap()
                .surface_size()?;
            let input = states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .input_region
                .clone();
            Some((size, input))
        })?;
        Some((locked, Region::new(size, input.as_ref(), region.as_ref())))
    }

    pub(super) fn refresh_constraints(&mut self, activate: bool) {
        if self.pointer_constraints.requested.is_empty()
            && self.pointer_constraints.blocked.is_none()
        {
            return;
        }
        let pointer = self.pointer.clone();
        let focus = pointer.current_focus();
        if self
            .pointer_constraints
            .blocked
            .as_ref()
            .is_some_and(|(surface, window)| {
                focus.as_ref().is_none_or(|focus| focus.id() != *surface)
                    || self.focused_window() != Some(window)
            })
        {
            self.pointer_constraints.blocked = None;
        }
        if self.pointer_constraints.active.is_none()
            && focus
                .as_ref()
                .is_none_or(|surface| !self.pointer_constraints.requested.contains(&surface.id()))
        {
            self.pointer_constraints.dirty = false;
            return;
        }
        let position = pointer.current_location();
        let eligible = (self.input_activity == InputActivity::Enabled
            && self.pointer_present
            && self.x11_keys.is_none()
            && !self.pointer_interacting()
            && self.keyboard_window_interaction().is_none()
            && !self.pointer_drag_active())
        .then(|| self.window_under(position))
        .flatten()
        .filter(|hit| {
            self.focused_window() == Some(&hit.window)
                && self
                    .window(&hit.window)
                    .and_then(|window| self.window_output(window))
                    .is_some_and(|output| output.configuration.bounds().contains(position))
                && hit.surface.same_client_as(&hit.window.surface)
                && focus
                    .as_ref()
                    .is_some_and(|surface| surface.id() == hit.surface)
        })
        .and_then(|hit| {
            Some((
                focus.clone()?,
                hit.window,
                self.surface_transform(focus.as_ref()?)?,
            ))
        });
        if let Some(mut active) = self.pointer_constraints.active.take() {
            let valid = eligible
                .as_ref()
                .is_some_and(|(surface, window, transform)| {
                    *surface == active.surface
                        && *window == active.window
                        && *transform == active.transform
                });
            if valid && self.pointer_constraints.dirty {
                let (locked, region) = self
                    .constraint_region(&active.surface)
                    .expect("active constraint belongs to a mapped protocol surface");
                active.locked = locked;
                active.region = region;
            }
            let keep = valid && active.region.contains(active.transform.local(position));
            self.pointer_constraints.active = Some(active);
            if !keep {
                self.deactivate_constraint();
            }
        }
        self.pointer_constraints.dirty = false;
        if activate
            && self.pointer_constraints.active.is_none()
            && self.pointer_constraints.blocked.is_none()
            && let Some((surface, window, transform)) = eligible
        {
            let geometry = self
                .pointer_constraints
                .pending
                .take()
                .filter(|pending| pending.surface == surface.id())
                .map(|pending| (pending.locked, pending.region))
                .or_else(|| self.constraint_region(&surface));
            if let Some((locked, region)) = geometry {
                if region.contains(transform.local(position)) {
                    with_pointer_constraint(&surface, &pointer, |constraint| {
                        constraint.unwrap().activate()
                    });
                    self.pointer_constraints.active = Some(Active {
                        surface,
                        window,
                        transform,
                        region,
                        locked,
                    });
                } else {
                    self.pointer_constraints.pending = Some(Pending {
                        surface: surface.id(),
                        region,
                        locked,
                    });
                }
            }
        }
    }

    pub(super) fn constrain_pointer(
        &self,
        requested: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        let Some(active) = &self.pointer_constraints.active else {
            return Some(requested);
        };
        if active.locked {
            return None;
        }
        let output = self
            .window_output(self.window(&active.window).unwrap())
            .unwrap()
            .configuration;
        let clamp = |point| output.clamp_input(point);
        Some(clamp(active.transform.global(active.region.confine(
            active.transform.local(self.pointer.current_location()),
            active.transform.local(clamp(requested)),
        ))))
    }

    pub(super) fn apply_constraint_hint(&mut self) {
        let Some((surface, window, hint)) = self.pointer_constraints.hint.take() else {
            return;
        };
        if self.pointer_constraints.active.is_some()
            || self.input_activity != InputActivity::Enabled
            || self.focused_window() != Some(&window)
            || self.pointer.current_focus().as_ref() != Some(&surface)
        {
            return;
        }
        let Some(transform) = self.surface_transform(&surface) else {
            return;
        };
        let position = transform.global(hint);
        if self
            .window(&window)
            .and_then(|window| self.window_output(window))
            .is_some_and(|output| output.configuration.bounds().contains(position))
            && self
                .window_under(position)
                .is_some_and(|hit| hit.surface == surface.id() && hit.window == window)
        {
            self.sync_pointer(position, InputTime::now(), true);
            self.refresh_constraints(true);
        }
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer == &self.pointer {
            self.pointer_constraints.requested.insert(surface.id());
            self.pointer_constraints.pending = None;
            self.pointer_constraints.dirty = true;
            self.refresh_pointer(InputTime::now());
        }
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        reason: ConstraintRemove,
    ) {
        if pointer != &self.pointer {
            return;
        }
        if matches!(reason, ConstraintRemove::Destroyed(_))
            || with_pointer_constraint(surface, pointer, |constraint| constraint.is_none())
        {
            self.pointer_constraints.requested.remove(&surface.id());
        }
        if self
            .pointer_constraints
            .pending
            .as_ref()
            .is_some_and(|pending| pending.surface == surface.id())
        {
            self.pointer_constraints.pending = None;
        }
        if !self
            .pointer_constraints
            .active
            .as_ref()
            .is_some_and(|active| active.surface == *surface)
        {
            return;
        }
        // Pointer leave runs under Smithay's pointer lock. Only retire cached
        // ownership here; apply a destroyed lock's hint later outside that lock.
        let active = self.pointer_constraints.active.take().unwrap();
        if let ConstraintRemove::Destroyed(constraint) = reason
            && constraint.is_active()
            && let PointerConstraint::Locked(locked) = constraint
            && let Some(hint) = locked.cursor_position_hint()
            && active.region.contains(hint)
        {
            self.pointer_constraints.hint = Some((surface.clone(), active.window, hint));
        }
    }
}
