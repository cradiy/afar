use std::time::Duration;

use smithay::{
    backend::renderer::{
        element::{Id, RenderElementStates},
        utils::RendererSurfaceStateUserData,
    },
    wayland::compositor::{
        SUBSURFACE_ROLE, SurfaceAttributes, SurfaceData, TraversalAction, get_parent, get_role,
        with_states, with_surface_tree_downward,
    },
};

use super::{ObjectId, WaylandServer, WlSurface};

impl WaylandServer {
    /// Sends committed frame hints for a tree when the backend permits its next
    /// update. Visibility comes from a successful composition, including one
    /// skipped for lack of damage. The backend selects which output paces a tree.
    /// Pending and synchronized cached requests remain queued. The monotonic
    /// timestamp wraps to the protocol's 32-bit milliseconds. Flush separately.
    /// This is not presentation feedback and is not called by commit or rendering.
    pub fn send_frame_callbacks(
        &mut self,
        root: &ObjectId,
        visibility: &RenderElementStates,
        time: Duration,
    ) -> usize {
        let Some(root) = self.surface(root) else {
            return 0;
        };
        if !ancestors_mapped(root) {
            return 0;
        }
        let mut sent = 0;
        with_surface_tree_downward(
            root,
            (),
            |_, states, _| {
                if mapped(states) {
                    TraversalAction::DoChildren(())
                } else {
                    TraversalAction::SkipChildren
                }
            },
            |surface, states, _| {
                if !mapped(states)
                    || !visibility.element_was_presented(Id::from_wayland_resource(surface))
                {
                    return;
                }
                for callback in states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .drain(..)
                {
                    callback.done(time.as_millis() as u32);
                    sent += 1;
                }
            },
            |_, _, _| true,
        );
        sent
    }
}

fn mapped(states: &SurfaceData) -> bool {
    states
        .data_map
        .get::<RendererSurfaceStateUserData>()
        .is_some_and(|state| state.lock().unwrap().buffer().is_some())
}

fn ancestors_mapped(surface: &WlSurface) -> bool {
    let mut current = surface.clone();
    loop {
        let parent = get_parent(&current);
        if get_role(&current) == Some(SUBSURFACE_ROLE) && parent.is_none() {
            return false;
        }
        if !with_states(&current, mapped) {
            return false;
        }
        let Some(parent) = parent else {
            return true;
        };
        current = parent;
    }
}
