use std::collections::HashMap;

use smithay::{
    output::WeakOutput,
    reexports::wayland_server::{Client, DisplayHandle, Weak, backend::ClientId},
    wayland::{
        compositor::{Barrier, is_sync_subsurface, with_states},
        fifo::{FifoBarrierCachedState, FifoManagerState},
    },
};

use super::{
    ObjectId, Resource, State, WaylandServer, WlSurface,
    frame::{FrameOwner, frame_owner},
};

#[derive(Default)]
pub(super) struct Fifo {
    protocol: Option<FifoManagerState>,
    surfaces: HashMap<ObjectId, Surface>,
    wake: HashMap<ClientId, Client>,
}

struct Surface {
    surface: Weak<WlSurface>,
    client: Client,
    current: Option<Barrier>,
}

/// Conditions from one composed scene, independent of later surface commits.
pub(crate) struct SceneFifo {
    output: WeakOutput,
    generation: u64,
    barriers: Vec<Barrier>,
}

impl Fifo {
    pub fn enable(&mut self, display: &DisplayHandle) {
        self.protocol = Some(FifoManagerState::new::<State>(display));
    }

    pub fn retire_surface(&mut self, id: &ObjectId) {
        if let Some(surface) = self.surfaces.remove(id) {
            self.wake.insert(surface.client.id(), surface.client);
        }
    }
}

fn current_barrier(surface: &WlSurface) -> Option<Barrier> {
    with_states(surface, |states| {
        if !states.cached_state.has::<FifoBarrierCachedState>() {
            return None;
        }
        states
            .cached_state
            .get::<FifoBarrierCachedState>()
            .current()
            .barrier
            .clone()
    })
}

pub(super) fn track(state: &mut State, _: &DisplayHandle, surface: &WlSurface) {
    if state.fifo.protocol.is_none()
        || !with_states(surface, |states| {
            states
                .cached_state
                .has::<smithay::wayland::fifo::FifoCachedState>()
        })
    {
        return;
    }
    state
        .fifo
        .surfaces
        .entry(surface.id())
        .or_insert_with(|| Surface {
            surface: surface.downgrade(),
            client: surface.client().unwrap(),
            current: None,
        });
}

impl State {
    pub(super) fn commit_fifo(&mut self, surface: &WlSurface) {
        if let Some(tracked) = self.fifo.surfaces.get_mut(&surface.id()) {
            let current = current_barrier(surface);
            if tracked.current != current {
                if tracked.current.as_ref().is_some_and(Barrier::is_signaled) {
                    self.fifo
                        .wake
                        .insert(tracked.client.id(), tracked.client.clone());
                }
                tracked.current = current;
            }
        }
    }
}

impl WaylandServer {
    fn fifo_displayable(&self, surface: &WlSurface) -> bool {
        self.state.rendering_active
            && self
                .state
                .surface_outputs(surface)
                .any(|output| output.power.enabled())
            && frame_owner(self, surface).is_some_and(|owner| owner != FrameOwner::Unmanaged)
    }

    pub(crate) fn capture_scene_fifo(&self, identity: &WeakOutput) -> Option<SceneFifo> {
        let output = self.state.outputs.get(identity)?;
        if !self.state.rendering_active || !output.power.enabled() {
            return None;
        }
        let barriers: Vec<_> = self
            .state
            .fifo
            .surfaces
            .values()
            .filter_map(|tracked| {
                let barrier = tracked
                    .current
                    .as_ref()
                    .filter(|barrier| !barrier.is_signaled())?;
                let surface = tracked.surface.upgrade().ok()?;
                (frame_owner(self, &surface).is_some_and(|owner| owner != FrameOwner::Unmanaged)
                    && self
                        .state
                        .surface_outputs(&surface)
                        .any(|output| output.output == *identity)
                    && !is_sync_subsurface(&surface))
                .then(|| barrier.clone())
            })
            .collect();
        (!barriers.is_empty()).then(|| SceneFifo {
            output: output.output.downgrade(),
            generation: output.frame_generation,
            barriers,
        })
    }

    /// Release only after the backend completes this scene's refresh cycle.
    pub(crate) fn present_scene_fifo(&mut self, fifo: SceneFifo) {
        if self
            .state
            .outputs
            .get(&fifo.output)
            .is_some_and(|output| output.frame_generation == fifo.generation)
        {
            for barrier in fifo.barriers {
                barrier.signal();
            }
        }
    }

    pub(super) fn resolve_fifos(&mut self) {
        loop {
            let release: Vec<_> = self
                .state
                .fifo
                .surfaces
                .iter()
                .filter_map(|(id, tracked)| {
                    let surface = tracked.surface.upgrade().ok()?;
                    let sync = is_sync_subsurface(&surface);
                    if sync {
                        return tracked.current.as_ref().map(|_| (id.clone(), surface));
                    }
                    let barrier = tracked.current.as_ref()?;
                    (barrier.is_signaled() || !self.fifo_displayable(&surface))
                        .then(|| (id.clone(), surface))
                })
                .collect();
            for (id, surface) in release {
                let tracked = self.state.fifo.surfaces.get_mut(&id).unwrap();
                if let Some(barrier) = tracked.current.take() {
                    barrier.signal();
                    with_states(&surface, |states| {
                        states
                            .cached_state
                            .get::<FifoBarrierCachedState>()
                            .current()
                            .barrier = None;
                    });
                    self.state
                        .fifo
                        .wake
                        .insert(tracked.client.id(), tracked.client.clone());
                }
            }
            let wake = std::mem::take(&mut self.state.fifo.wake);
            if wake.is_empty() {
                break;
            }
            for client in wake.into_values() {
                super::xwayland::compositor_state(&client)
                    .blocker_cleared(&mut self.state, &self.display.handle());
            }
        }
    }
}
