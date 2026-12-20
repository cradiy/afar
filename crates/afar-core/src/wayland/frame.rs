use std::time::Duration;

use smithay::{
    backend::renderer::{
        element::{Id, RenderElementStates},
        utils::RendererSurfaceStateUserData,
    },
    output::WeakOutput,
    reexports::wayland_server::Resource,
    wayland::{
        compositor::{
            SUBSURFACE_ROLE, SurfaceAttributes, SurfaceData, TraversalAction, get_parent, get_role,
            with_states, with_surface_tree_downward,
        },
        seat::CURSOR_IMAGE_ROLE,
        shell::xdg::{XDG_POPUP_ROLE, XDG_TOPLEVEL_ROLE},
    },
};

use super::{
    CursorImage, ObjectId, PopupId, WaylandServer, WindowId, WlSurface, output::SceneOutput,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FrameOwner {
    Unmanaged,
    Lock(ObjectId, ObjectId),
    Window(WindowId, u64, u64),
    Cursor(ObjectId),
    Layer(super::layer::LayerId, u64),
    Popup(PopupId),
    InputPopup(super::input_method::InputPopupId),
    DragIcon(ObjectId, u64),
    X11OverrideRedirect(ObjectId, u32),
}

/// Callback boundaries belonging to one successful composition. Requests stay
/// in their surface's committed queue until sent, so cancelling this snapshot
/// leaves them available to a later frame and surface teardown still owns them.
#[derive(Debug)]
#[must_use]
pub struct FrameCallbacks {
    owner: FrameOwner,
    output: Option<(WeakOutput, u64)>,
    boundaries: Vec<(ObjectId, ObjectId)>,
}

impl WaylandServer {
    /// Captures the visible scene's callback boundaries after composition.
    /// The backend retains these with the submitted frame and sends them when
    /// pacing permits. Hidden trees and later commits do not join this batch.
    /// Pass the rendered output for display frames, or None for offscreen scenes.
    pub fn capture_scene_frame_callbacks(
        &self,
        output: Option<&WeakOutput>,
        visibility: &RenderElementStates,
    ) -> Vec<FrameCallbacks> {
        let output = match output {
            Some(identity) => {
                let Some(current) = self.state.outputs.get(identity) else {
                    return Vec::new();
                };
                Some((identity, current))
            }
            None => None,
        };
        let mut callbacks = Vec::new();
        let mut capture = |surface: &WlSurface| {
            let requests = self.capture_tree_frame_callbacks(Some(surface), visibility, output);
            if !requests.boundaries.is_empty() {
                callbacks.push(requests);
            }
        };
        self.for_each_scene_root(output.map(|(identity, _)| identity), &mut capture);
        // Pace callbacks queued on an active persistent input popup that is
        // currently unmapped (e.g. hidden via `attach(nil)` before render or
        // awaiting a frame before attaching its next buffer).
        if let Some((surface, popup_id)) = self
            .state
            .active_unmapped_input_popup(output.map(|(identity, _)| identity))
        {
            let mut requests = FrameCallbacks {
                owner: FrameOwner::InputPopup(popup_id),
                output: output
                    .map(|(identity, output)| (identity.clone(), output.frame_generation)),
                boundaries: Vec::new(),
            };
            with_surface_tree_downward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surface, states, _| {
                    if let Some(last) = states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .frame_callbacks
                        .last()
                    {
                        requests.boundaries.push((surface.id(), last.id()));
                    }
                },
                |_, _, _| true,
            );
            if !requests.boundaries.is_empty() {
                callbacks.push(requests);
            }
        }
        callbacks
    }

    pub(super) fn for_each_scene_root(
        &self,
        output: Option<&WeakOutput>,
        mut capture: impl FnMut(&WlSurface),
    ) {
        let bounds = output
            .and_then(|identity| self.state.outputs.get(identity))
            .map(|output| output.configuration.bounds());
        let _: std::ops::ControlFlow<()> = self.state.visit_scene(output, |node| {
            match node {
                super::scene::SceneNode::Tree { surface, .. } => capture(surface),
                super::scene::SceneNode::Backdrop {
                    occludes_output: true,
                    area,
                    ..
                } if bounds.is_some_and(|bounds| area.contains_rect(bounds)) => {
                    return std::ops::ControlFlow::Break(());
                }
                super::scene::SceneNode::Backdrop { .. }
                | super::scene::SceneNode::Closing(_)
                | super::scene::SceneNode::ClosingLayer(_)
                | super::scene::SceneNode::Titlebar { .. }
                | super::scene::SceneNode::Tabs { .. }
                | super::scene::SceneNode::AgentView => {}
            }
            std::ops::ControlFlow::Continue(())
        });
    }

    /// Captures committed callback boundaries immediately after successful
    /// composition, before dispatching more client requests. A composition with
    /// no damage still provides visibility. Pending and synchronized cached
    /// requests remain excluded. The backend selects which output paces a tree.
    pub fn capture_frame_callbacks(
        &self,
        root: &ObjectId,
        visibility: &RenderElementStates,
    ) -> FrameCallbacks {
        self.capture_tree_frame_callbacks(self.surface(root), visibility, None)
    }

    fn capture_tree_frame_callbacks(
        &self,
        root: Option<&WlSurface>,
        visibility: &RenderElementStates,
        output: Option<(&WeakOutput, &SceneOutput)>,
    ) -> FrameCallbacks {
        let mut callbacks = FrameCallbacks {
            owner: FrameOwner::Unmanaged,
            output: output.map(|(identity, output)| (identity.clone(), output.frame_generation)),
            boundaries: Vec::new(),
        };
        let Some(root) = root else {
            return callbacks;
        };
        let Some(owner) = frame_owner(self, root) else {
            return callbacks;
        };
        callbacks.owner = owner;
        let root_id = root.id();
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
                if !mapped(states) {
                    return;
                }
                if let Some(last) = states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .last()
                {
                    let id = surface.id();
                    // The composed scene reflects placement motion even when
                    // the surface's output membership still reflects an older position.
                    let presented =
                        visibility.element_was_presented(Id::from_wayland_resource(surface));
                    // Pace unavailable old GPU buffers on a member output so
                    // the client can submit a replacement.
                    if presented
                        || (self.state.dmabuf.unavailable(states)
                            && output.is_none_or(|(_, output)| {
                                output.contains_tree_surface(&root_id, &id)
                            }))
                    {
                        callbacks.boundaries.push((id, last.id()));
                    }
                }
            },
            |_, _, _| true,
        );
        callbacks
    }

    /// Sends only the captured requests when the backend permits the next
    /// update. Later commits cannot join this frame. Destroyed or now-unmapped
    /// trees are skipped; their queued requests remain owned by the surfaces.
    /// The monotonic timestamp wraps to 32-bit milliseconds. Flush separately.
    /// This is a pacing hint, not GPU completion or presentation feedback.
    pub fn send_frame_callbacks(&mut self, callbacks: FrameCallbacks, time: Duration) -> usize {
        if callbacks
            .output
            .as_ref()
            .is_some_and(|(identity, generation)| {
                self.state
                    .outputs
                    .get(identity)
                    .is_none_or(|output| output.frame_generation != *generation)
            })
        {
            return 0;
        }
        let mut sent = 0;
        for (surface, last) in callbacks.boundaries {
            let Some(surface) = self.surface(&surface) else {
                continue;
            };
            let owned = match &callbacks.owner {
                FrameOwner::InputPopup(captured) => {
                    let mut root = surface.clone();
                    while let Some(parent) = get_parent(&root) {
                        root = parent;
                    }
                    self.state.input_popup_owns_frame(&root.id(), captured)
                }
                _ => frame_owner(self, surface).as_ref() == Some(&callbacks.owner),
            };
            if !owned {
                continue;
            }
            with_states(surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                let current = attributes.current();
                // An overlapping snapshot may have consumed this boundary.
                // Never substitute a newer request if the old one is gone.
                let Some(end) = current
                    .frame_callbacks
                    .iter()
                    .position(|cb| cb.id() == last)
                else {
                    return;
                };
                for callback in current.frame_callbacks.drain(..=end) {
                    callback.done(time.as_millis() as u32);
                    sent += 1;
                }
            });
        }
        sent
    }
}

fn mapped(states: &SurfaceData) -> bool {
    states
        .data_map
        .get::<RendererSurfaceStateUserData>()
        .is_some_and(|state| state.lock().unwrap().buffer().is_some())
}

pub(super) fn frame_owner(server: &WaylandServer, surface: &WlSurface) -> Option<FrameOwner> {
    let mut current = surface.clone();
    let mut owner = FrameOwner::Unmanaged;
    loop {
        let parent = get_parent(&current);
        match get_role(&current) {
            Some("ext_session_lock_surface_v1") => {
                let locked = server.state.lock_surface(&current)?;
                owner = FrameOwner::Lock(locked.ext_session_lock().id(), current.id());
            }
            Some(XDG_TOPLEVEL_ROLE | smithay::wayland::xwayland_shell::XWAYLAND_SHELL_ROLE) => {
                if server.session_locked() {
                    return None;
                }
                if let Some(window) = server.state.windows.get(&current.id()) {
                    if !window.is_mapped()
                        || window.is_minimized()
                        || !server.state.window_space_rendered(window)
                    {
                        return None;
                    }
                    owner = FrameOwner::Window(
                        window.id().clone(),
                        window.mapping_order().unwrap(),
                        window.visibility_generation(),
                    );
                } else {
                    let or = server
                        .state
                        .x11_override_redirect
                        .get(&current.id())
                        .filter(|or| or.mapped && or.space == server.state.spaces.active())?;
                    owner = FrameOwner::X11OverrideRedirect(current.id(), or.window.window_id());
                }
            }
            Some(smithay::wayland::shell::wlr_layer::LAYER_SURFACE_ROLE) => {
                if server.session_locked() {
                    return None;
                }
                let layer = server
                    .state
                    .layers
                    .surfaces
                    .iter()
                    .find(|layer| layer.native.wl_surface() == &current && layer.mapped)?;
                owner = FrameOwner::Layer(layer.id.clone(), layer.generation);
            }
            Some(XDG_POPUP_ROLE) => {
                let popup = server.state.popups.get(&current.id())?;
                server.state.popup_location(popup.id())?;
                owner = FrameOwner::Popup(popup.id().clone());
            }
            Some(CURSOR_IMAGE_ROLE) => {
                if !(server.state.pointer_present
                    && matches!(server.cursor_image(), CursorImage::Surface { surface, .. } if *surface == current.id()))
                    && !server.state.tablets.owns_cursor(&current.id())
                {
                    return None;
                }
                owner = FrameOwner::Cursor(current.id());
            }
            Some(smithay::wayland::input_method::INPUT_POPUP_SURFACE_ROLE) => {
                owner = FrameOwner::InputPopup(server.state.input_popup_id(&current.id())?);
            }
            Some(SUBSURFACE_ROLE) if parent.is_none() => return None,
            Some(smithay::wayland::selection::data_device::DND_ICON_ROLE) => {
                let (icon, _, generation) = server.state.drag_icon()?;
                if icon != &current {
                    return None;
                }
                owner = FrameOwner::DragIcon(current.id(), generation);
            }
            _ => (),
        }
        if !with_states(&current, mapped) {
            return None;
        }
        let Some(parent) = parent else {
            return Some(owner);
        };
        current = parent;
    }
}
