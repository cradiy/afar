use smithay::wayland::{
    compositor::{send_surface_state, with_states},
    fractional_scale::{FractionalScaleHandler, FractionalScaleStateUserData},
};

use super::{State, Transform, WlSurface};

impl State {
    pub(super) fn refresh_surface_scale(&self, surface: &WlSurface) {
        let owner = self.surface_owner(surface);
        let output = match owner {
            Some(owner) => self.scene_owner_output(&owner),
            None => self.outputs.focused(),
        };
        let Some(output) = output else {
            return;
        };
        let scale = output.configuration.scale;
        with_states(surface, |states| {
            send_surface_state(surface, states, scale.ceil() as i32, Transform::Normal);
            if let Some(data) = states.data_map.get::<FractionalScaleStateUserData>() {
                // Compare the wire value, so sub-unit host changes do not repeat events.
                data.borrow_mut()
                    .set_preferred_scale((scale * 120.0).round() / 120.0);
            }
        });
    }

    pub(super) fn refresh_surface_scales(&self) {
        for surface in self.surfaces.values() {
            self.refresh_surface_scale(surface);
        }
    }
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.refresh_surface_scale(&surface);
    }
}
