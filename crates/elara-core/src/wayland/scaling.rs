use smithay::wayland::{
    compositor::with_states,
    fractional_scale::{
        FractionalScaleHandler, FractionalScaleStateUserData, with_fractional_scale,
    },
};

use super::{State, WlSurface};

impl State {
    fn output_scale(&self) -> Option<f64> {
        self.output.as_ref().map(|output| {
            // Compare the wire value, so sub-unit host changes do not repeat events.
            (output.configuration.scale * 120.0).round() / 120.0
        })
    }

    pub(super) fn refresh_fractional_scales(&self) {
        let Some(scale) = self.output_scale() else {
            return;
        };
        for surface in self.surfaces.values() {
            with_states(surface, |states| {
                if let Some(data) = states.data_map.get::<FractionalScaleStateUserData>() {
                    data.borrow_mut().set_preferred_scale(scale);
                }
            });
        }
    }
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        if let Some(scale) = self.output_scale() {
            with_states(&surface, |states| {
                with_fractional_scale(states, |state| state.set_preferred_scale(scale));
            });
        }
    }
}
