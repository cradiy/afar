use smithay::wayland::{
    compositor::{
        SurfaceData, TraversalAction, send_surface_state, with_states, with_surface_tree_downward,
    },
    fractional_scale::{FractionalScaleHandler, FractionalScaleStateUserData},
};

use super::{OutputConfiguration, Resource, State, WlSurface};

fn send_preferences(surface: &WlSurface, states: &SurfaceData, output: OutputConfiguration) {
    let scale = output.scale;
    send_surface_state(surface, states, scale.ceil() as i32, output.transform);
    if let Some(data) = states.data_map.get::<FractionalScaleStateUserData>() {
        // Compare the wire value, so sub-unit host changes do not repeat events.
        data.borrow_mut()
            .set_preferred_scale((scale * 120.0).round() / 120.0);
    }
}

impl State {
    fn surface_preference_output(&self, surface: &WlSurface) -> Option<OutputConfiguration> {
        let owner = self.surface_owner(surface);
        if let Some(super::scene::SceneOwner::Window(id)) = &owner
            && let Some(config) = self
                .windows
                .get(&id.surface)
                .and_then(|window| self.agent_spaces.configuration(window.space))
        {
            return Some(config);
        }
        let output = match owner {
            Some(owner) => self.scene_owner_output(&owner),
            None if self.is_drag_icon_tree(surface) => self.drag_icon_output(),
            None => {
                if let Some(config) = surface
                    .client()
                    .and_then(|client| super::ClientState::space(&client))
                    .and_then(|space| self.agent_spaces.configuration(space))
                {
                    return Some(config);
                }
                self.outputs.focused()
            }
        };
        output.map(|output| output.configuration)
    }

    pub(super) fn refresh_surface_preferences(&self, surface: &WlSurface) {
        if let Some(output) = self.surface_preference_output(surface) {
            with_states(surface, |states| send_preferences(surface, states, output));
        }
    }

    pub(super) fn refresh_surface_tree_preferences(&self, surface: &WlSurface) {
        if let Some(output) = self.surface_preference_output(surface) {
            with_surface_tree_downward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surface, states, _| send_preferences(surface, states, output),
                |_, _, _| true,
            );
        }
    }

    pub(super) fn refresh_output_preferences(&self) {
        for surface in self.surfaces.values() {
            self.refresh_surface_preferences(surface);
        }
    }
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.refresh_surface_preferences(&surface);
    }
}
