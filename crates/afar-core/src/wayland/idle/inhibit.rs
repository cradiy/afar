use std::collections::HashMap;

use smithay::{
    backend::renderer::element::{Id, RenderElementStates},
    output::WeakOutput,
    wayland::idle_inhibit::IdleInhibitHandler,
};

use super::super::{
    InputActivity, ObjectId, OutputConfiguration, Resource, State, WaylandServer, WlSurface,
    frame::{FrameOwner, frame_owner},
};

/// Visibility of inhibiting surfaces in one successfully composed scene.
/// The owner retains this with the frame until its backend accepts presentation.
#[derive(Debug, PartialEq)]
pub struct SceneVisibility {
    output: WeakOutput,
    configuration: OutputConfiguration,
    visible: HashMap<ObjectId, FrameOwner>,
}

impl WaylandServer {
    /// Snapshot only inhibiting surfaces, using actual renderer occlusion results.
    /// No snapshot is needed when the displayed eligibility has not changed.
    pub fn capture_scene_visibility(
        &self,
        visibility: &RenderElementStates,
    ) -> Option<SceneVisibility> {
        if self.state.idle.inhibitors.is_empty() {
            return None;
        }
        let output = self.state.outputs.focused()?;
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
            configuration: output.configuration,
            visible,
        };
        (self.state.idle.visibility.as_ref() != Some(&snapshot)).then_some(snapshot)
    }

    /// Apply after backend display completion, or accepted nested submission.
    /// A removed or reconfigured output cannot publish an old visibility snapshot.
    pub fn present_scene_visibility(&mut self, visibility: SceneVisibility) {
        if self.state.input_activity == InputActivity::Enabled
            && self.state.outputs.focused().is_some_and(|output| {
                output.output == visibility.output
                    && output.configuration == visibility.configuration
            })
        {
            self.state.idle.visibility = Some(visibility);
        }
    }

    pub(in super::super) fn refresh_idle_inhibition(&mut self) {
        let inhibited = self
            .output_identity()
            .is_some_and(|output| self.output_powered(&output))
            && self.state.input_activity == InputActivity::Enabled
            && self
                .state
                .idle
                .visibility
                .as_ref()
                .is_some_and(|visibility| {
                    self.state.outputs.focused().is_some_and(|output| {
                        output.output == visibility.output
                            && output.configuration == visibility.configuration
                    }) && self.state.idle.inhibitors.keys().any(|id| {
                        self.surface(id)
                            .and_then(|surface| frame_owner(self, surface))
                            .as_ref()
                            .is_some_and(|owner| visibility.visible.get(id) == Some(owner))
                    })
                });
        self.state.idle.set_inhibited(inhibited);
    }
}

impl super::Idle {
    pub(in super::super) fn forget_inhibiting_surface(&mut self, surface: &ObjectId) {
        self.inhibitors.remove(surface);
        if let Some(visibility) = &mut self.visibility {
            visibility.visible.remove(surface);
        }
        if self.inhibitors.is_empty() {
            self.visibility = None;
        }
    }

    pub(in super::super) fn clear_visibility(&mut self) {
        self.visibility = None;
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
