use std::collections::HashMap;

use smithay::{
    backend::renderer::element::{Id, RenderElementStates},
    output::WeakOutput,
    wayland::idle_inhibit::IdleInhibitHandler,
};

use super::super::{
    InputActivity, ObjectId, Resource, State, WaylandServer, WlSurface,
    frame::{FrameOwner, frame_owner},
};

/// Visibility of inhibiting surfaces in one successfully composed scene.
/// The owner retains this with the frame until its backend accepts presentation.
#[derive(Debug, PartialEq)]
pub struct SceneVisibility {
    output: WeakOutput,
    generation: u64,
    visible: HashMap<ObjectId, FrameOwner>,
}

impl WaylandServer {
    /// Snapshot only inhibiting surfaces, using actual renderer occlusion results.
    /// No snapshot is needed when the displayed eligibility has not changed.
    pub fn capture_scene_visibility(
        &self,
        identity: &WeakOutput,
        visibility: &RenderElementStates,
    ) -> Option<SceneVisibility> {
        if self.state.idle.inhibitors.is_empty() {
            return None;
        }
        let output = self.state.outputs.get(identity)?;
        let mut visible = HashMap::new();
        for id in self.state.idle.inhibitors.keys() {
            if let Some(surface) = self.surface(id)
                && visibility.element_was_presented(Id::from_wayland_resource(surface))
                && let Some(owner) = frame_owner(self, surface)
            {
                visible.insert(id.clone(), owner);
            }
        }
        let snapshot = SceneVisibility {
            output: output.output.downgrade(),
            generation: output.frame_generation,
            visible,
        };
        (self.state.idle.visibility.get(identity) != Some(&snapshot)).then_some(snapshot)
    }

    /// Apply after backend display completion, or accepted nested submission.
    /// A removed or reconfigured output cannot publish an old visibility snapshot.
    pub fn present_scene_visibility(&mut self, visibility: SceneVisibility) {
        if self.state.input_activity == InputActivity::Enabled
            && self
                .state
                .outputs
                .get(&visibility.output)
                .is_some_and(|output| output.frame_generation == visibility.generation)
        {
            self.state
                .idle
                .visibility
                .insert(visibility.output.clone(), visibility);
        }
    }

    pub(in super::super) fn refresh_idle_inhibition(&mut self) {
        let inhibited = self.state.input_activity == InputActivity::Enabled
            && (self.state.idle.external_inhibited
                || (!self.state.idle.inhibitors.is_empty()
                    && self.state.idle.visibility.values().any(|visibility| {
                        self.output_powered(&visibility.output)
                            && self
                                .state
                                .outputs
                                .get(&visibility.output)
                                .is_some_and(|output| {
                                    output.frame_generation == visibility.generation
                                })
                            && self.state.idle.inhibitors.keys().any(|id| {
                                self.surface(id)
                                    .and_then(|surface| frame_owner(self, surface))
                                    .as_ref()
                                    .is_some_and(|owner| visibility.visible.get(id) == Some(owner))
                            })
                    })));
        self.state.idle.set_inhibited(inhibited);
    }
}

impl super::Idle {
    pub(in super::super) fn forget_inhibiting_surface(&mut self, surface: &ObjectId) {
        self.inhibitors.remove(surface);
        for visibility in self.visibility.values_mut() {
            visibility.visible.remove(surface);
        }
        if self.inhibitors.is_empty() {
            self.visibility.clear();
        }
    }

    pub(in super::super) fn clear_visibility(&mut self) {
        self.visibility.clear();
    }

    pub(in super::super) fn clear_output_visibility(&mut self, output: &WeakOutput) {
        self.visibility.remove(output);
    }
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        if !surface.is_alive() {
            return;
        }
        *self.idle.inhibitors.entry(surface.id()).or_default() += 1;
        self.output_update = true;
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(count) = self.idle.inhibitors.get_mut(&surface.id()) {
            *count -= 1;
            if *count == 0 {
                self.idle.forget_inhibiting_surface(&surface.id());
            }
        }
    }
}
