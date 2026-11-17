use smithay::{
    backend::{input::InputTime, renderer::utils::with_renderer_surface_state},
    input::pointer::PointerHandle,
    reexports::wayland_server::protocol::wl_pointer::WlPointer,
    utils::{Logical, Point, Rectangle, Serial},
    wayland::pointer_warp::{PointerWarpHandler, PointerWarpManager},
};

use super::{InputActivity, Resource, State, WaylandServer, WlSurface};

impl WaylandServer {
    /// Publish wp_pointer_warp_v1 v1 when the backend owns cursor positioning.
    /// Host-driven absolute coordinates in a nested session cannot preserve a warp.
    pub fn enable_pointer_warp(&mut self) {
        assert!(self.state.pointer_warp.is_none());
        self.state.pointer_warp = Some(PointerWarpManager::new::<State>(&self.display.handle()));
    }
}

impl PointerWarpHandler for State {
    fn warp_pointer(
        &mut self,
        surface: WlSurface,
        pointer: WlPointer,
        position: Point<f64, Logical>,
        serial: Serial,
    ) {
        if self.input_activity != InputActivity::Enabled
            || !self.pointer_present
            || self.session_lock.active()
            || self.pointer_interacting()
            || self.keyboard_window_interaction().is_some()
            || self.pointer_drag_active()
            || PointerHandle::<Self>::from_resource(&pointer).as_ref() != Some(&self.pointer)
            || self.pointer.last_enter() != Some(serial)
        {
            return;
        }
        let Some(focus) = self.pointer.current_focus() else {
            return;
        };
        if !focus.id().same_client_as(&surface.id())
            || !self.popup_pointer_allowed(&surface.id())
            || (self.pointer.is_grabbed() && focus != surface)
        {
            return;
        }
        let Some(size) =
            with_renderer_surface_state(&surface, |state| state.surface_size()).flatten()
        else {
            return;
        };
        if !Rectangle::from_size(size.to_f64()).contains(position) {
            return;
        }
        let Some(transform) = self.surface_transform(&surface) else {
            return;
        };
        let location = transform.global(position);
        if self
            .outputs
            .focused()
            .is_none_or(|output| !output.configuration.bounds().contains(location))
            || (!self.pointer.is_grabbed()
                && self
                    .surface_under(location)
                    .is_none_or(|hit| hit.surface != surface))
        {
            return;
        }
        self.refresh_constraints(false);
        if self.constrain_pointer(location) != Some(location) {
            return;
        }
        let moved = location != self.pointer.current_location();
        // A client warp is not physical activity or relative device motion.
        self.sync_pointer(location, InputTime::now(), moved);
        self.output_update |= moved;
        self.refresh_constraints(true);
    }
}
