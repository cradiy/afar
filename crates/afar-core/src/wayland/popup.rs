use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    reexports::wayland_protocols::xdg::shell::server::xdg_wm_base,
    utils::{Logical, Point, Rectangle, Serial},
    wayland::{
        compositor::{TraversalAction, with_surface_tree_downward},
        shell::xdg::{PopupSurface, PositionerState},
    },
};

use super::{
    InputActivity, ObjectId, Resource, State, WaylandServer, WlSurface,
    scene::{SceneOwner, surface_geometry},
};

mod grab;
pub(super) use grab::PopupGrab;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PopupId {
    pub(super) surface: ObjectId,
    role: ObjectId,
}

#[derive(Debug, Clone)]
enum Parent {
    Root(SceneOwner),
    Popup(PopupId),
}

/// Mapping and parent identity for one popup role. Smithay owns its configure
/// queue and committed protocol state; popups do not become managed windows.
#[derive(Debug)]
pub struct Popup {
    id: PopupId,
    pub(super) native: PopupSurface,
    parent: Option<Parent>,
    pub(super) owner: Option<SceneOwner>,
    mapped: bool,
    dismissed: bool,
    grab_serial: Option<Serial>,
    in_flight: Option<Serial>,
    reposition: Option<u32>,
}

impl Popup {
    pub fn id(&self) -> &PopupId {
        &self.id
    }
    pub fn surface_id(&self) -> &ObjectId {
        &self.id.surface
    }
    pub fn is_mapped(&self) -> bool {
        self.mapped
    }
    pub fn geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.mapped
            .then(|| surface_geometry(self.native.wl_surface()))
    }
}

impl WaylandServer {
    pub fn popups(&self) -> impl ExactSizeIterator<Item = &Popup> {
        self.state.popups.values()
    }
    pub fn popup(&self, id: &PopupId) -> Option<&Popup> {
        self.state
            .popups
            .get(&id.surface)
            .filter(|popup| popup.id == *id)
    }
    /// Desktop logical top left of the committed effective popup geometry.
    pub fn popup_location(&self, id: &PopupId) -> Option<Point<f64, Logical>> {
        self.state.popup_location(id)
    }
}

impl State {
    pub(super) fn attach_layer_popup(
        &mut self,
        parent: smithay::wayland::shell::wlr_layer::LayerSurface,
        native: PopupSurface,
    ) {
        let parent = self
            .layers
            .surfaces
            .iter()
            .find(|layer| layer.native == parent)
            .map(|layer| layer.id.clone());
        let Some(parent) = parent else {
            native.send_popup_done();
            return;
        };
        let Some(popup) = self.popups.get_mut(&native.wl_surface().id()) else {
            return;
        };
        if popup.dismissed {
            return;
        }
        if popup.parent.is_some() || popup.native.is_initial_configure_sent() {
            self.layer(&parent).unwrap().native.shell_surface().post_error(
                smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::Error::InvalidSurfaceState,
                "a layer popup must acquire its parent before the initial commit",
            );
            return;
        }
        let owner = SceneOwner::Layer(parent);
        popup.parent = Some(Parent::Root(owner.clone()));
        popup.owner = Some(owner.clone());
        self.popup_order
            .entry(owner.surface().clone())
            .or_default()
            .push(popup.id.clone());
        self.refresh_surface_tree_preferences(native.wl_surface());
    }

    pub(super) fn add_popup(&mut self, native: PopupSurface, positioner: PositionerState) {
        let parent = native.get_parent_surface().and_then(|surface| {
            if let Some(window) = self.windows.get(&surface.id()).filter(|window| {
                window.mapped && !window.is_minimized() && window.location.is_some()
            }) {
                Some(Parent::Root(SceneOwner::Window(window.id.clone())))
            } else {
                self.popups
                    .get(&surface.id())
                    .filter(|popup| !popup.dismissed)
                    .map(|popup| Parent::Popup(popup.id.clone()))
            }
        });
        let owner = parent.as_ref().and_then(|parent| match parent {
            Parent::Root(id) => Some(id.clone()),
            Parent::Popup(id) => self.popups[&id.surface].owner.clone(),
        });
        let id = PopupId {
            surface: native.wl_surface().id(),
            role: native.xdg_popup().id(),
        };
        native.with_pending_state(|state| state.positioner = positioner);
        self.popups.insert(
            id.surface.clone(),
            Popup {
                id: id.clone(),
                native,
                parent,
                owner: owner.clone(),
                mapped: false,
                dismissed: false,
                grab_serial: None,
                in_flight: None,
                reposition: None,
            },
        );
        if let Some(owner) = owner {
            self.popup_order
                .entry(owner.surface().clone())
                .or_default()
                .push(id.clone());
            self.refresh_surface_tree_preferences(self.popups[&id.surface].native.wl_surface());
        }
        let agent_space = self.popups[&id.surface]
            .owner
            .as_ref()
            .and_then(|owner| self.scene_owner_agent_space(owner));
        let invalid_unparented = self.popups[&id.surface].owner.is_none()
            && self.popups[&id.surface].native.get_parent_surface().is_some();
        let blocked = if agent_space.is_some() {
            self.session_lock.active() || invalid_unparented
        } else {
            self.outputs.is_empty()
                || invalid_unparented
                || self.input_activity != InputActivity::Enabled
        };
        if blocked {
            self.dismiss_popup(&id);
        }
    }

    fn parent_origin(&self, parent: &Parent) -> Option<Point<f64, Logical>> {
        match parent {
            Parent::Root(id) => self.scene_owner_origin(id),
            Parent::Popup(id) => self.popup_location(id),
        }
    }

    pub(super) fn popup_location(&self, id: &PopupId) -> Option<Point<f64, Logical>> {
        let mut id = id;
        let mut location = Point::<f64, Logical>::from((0.0, 0.0));
        loop {
            let popup = self
                .popups
                .get(&id.surface)
                .filter(|popup| popup.id == *id && popup.mapped && !popup.dismissed)?;
            let relative = popup
                .native
                .with_committed_state(|state| state.map(|state| state.geometry.loc.to_f64()))?;
            match popup.parent.as_ref()? {
                Parent::Root(id) => {
                    if self.outputs.focused().is_none() && self.scene_owner_agent_space(id).is_none() {
                        return None;
                    }
                    return self
                        .scene_owner_transform(id)
                        .map(|transform| transform.global(relative) + location);
                }
                Parent::Popup(parent) => {
                    location += relative;
                    id = parent;
                }
            }
        }
    }

    pub(super) fn popup_surface_origin(&self, id: &PopupId) -> Option<Point<f64, Logical>> {
        let popup = self.popups.get(&id.surface)?;
        Some(self.popup_location(id)? - popup.geometry()?.loc.to_f64())
    }

    pub(super) fn popup_root_origin(&self, surface: &ObjectId) -> Option<Point<f64, Logical>> {
        self.popups
            .get(surface)
            .and_then(|popup| self.popup_surface_origin(&popup.id))
    }

    pub(super) fn scene_popups<'a>(
        &'a self,
        owner: &ObjectId,
    ) -> impl Iterator<Item = (&'a Popup, Point<f64, Logical>)> {
        self.popup_order
            .get(owner)
            .into_iter()
            .flatten()
            .rev()
            .filter_map(|id| {
                self.popups
                    .get(&id.surface)
                    .and_then(|popup| self.popup_surface_origin(id).map(|origin| (popup, origin)))
            })
    }

    fn is_popup_descendant(&self, id: &PopupId, ancestor: &PopupId) -> bool {
        let mut id = id;
        loop {
            if id == ancestor {
                return true;
            }
            match self
                .popups
                .get(&id.surface)
                .and_then(|popup| popup.parent.as_ref())
            {
                Some(Parent::Popup(parent)) => id = parent,
                _ => return false,
            }
        }
    }

    fn dismiss_one_popup(&mut self, id: &PopupId) {
        let Some((agent_space, surface)) = self
            .popups
            .get_mut(&id.surface)
            .filter(|popup| popup.id == *id && !popup.dismissed)
            .map(|popup| {
                let owner = popup.owner.clone();
                popup.dismissed = true;
                popup.mapped = false;
                popup.reposition = None;
                if popup.native.xdg_popup().is_alive() {
                    popup.native.send_popup_done();
                }
                (owner, popup.native.wl_surface().clone())
            })
        else {
            return;
        };
        let agent_space = agent_space
            .as_ref()
            .and_then(|owner| self.scene_owner_agent_space(owner));
        self.clear_output_tree(&id.surface);
        self.output_update = true;
        if let Some(space) = agent_space {
            if let Some(runtime) = self.agent_spaces.runtimes.get(&space) {
                let output = runtime.output.clone();
                with_surface_tree_downward(
                    &surface,
                    (),
                    |_, _, _| TraversalAction::DoChildren(()),
                    |surf, _, _| output.leave(surf),
                    |_, _, _| true,
                );
            }
            self.sync_agent_popup_grab(space);
            self.agent_spaces.touch(space);
        } else {
            self.sync_popup_grab();
        }
        self.refresh_surface_suspension(&surface);
    }

    pub(super) fn dismiss_popup(&mut self, id: &PopupId) {
        let owner = self
            .popups
            .get(&id.surface)
            .and_then(|popup| popup.owner.clone());
        if let Some(owner) = owner {
            let length = self.popup_order[owner.surface()].len();
            for index in (0..length).rev() {
                let candidate = self.popup_order[owner.surface()][index].clone();
                if self.is_popup_descendant(&candidate, id) {
                    self.dismiss_one_popup(&candidate);
                }
            }
        } else {
            self.dismiss_one_popup(id);
        }
    }

    pub(super) fn dismiss_root_popups(&mut self, owner: &ObjectId) {
        let length = self.popup_order.get(owner).map_or(0, Vec::len);
        for index in (0..length).rev() {
            let id = self.popup_order[owner][index].clone();
            self.dismiss_one_popup(&id);
        }
    }

    pub(super) fn dismiss_all_popups(&mut self) {
        let owners: Vec<_> = self.popup_order.keys().cloned().collect();
        for owner in owners {
            self.dismiss_root_popups(&owner);
        }
    }

    pub(super) fn remove_popup(&mut self, id: &ObjectId, role_destroyed: bool) {
        let Some(popup) = self.popups.get(id) else {
            return;
        };
        let key = popup.id.clone();
        let owner = popup.owner.clone();
        if role_destroyed
            && !popup.dismissed
            && popup.native.client().xdg_wm_base().is_alive()
            && let Some(owner) = &owner
            && let Some(top) = self.popup_order[owner.surface()]
                .iter()
                .rev()
                .find(|candidate| {
                    let node = &self.popups[&candidate.surface];
                    !node.dismissed && (**candidate == key || node.native.xdg_popup().is_alive())
                })
            && *top != key
        {
            popup.native.client().xdg_wm_base().post_error(
                xdg_wm_base::Error::NotTheTopmostPopup,
                "only the topmost popup may be destroyed",
            );
        }
        self.dismiss_popup(&key);
        self.popups.remove(id);
        if let Some(owner) = owner
            && let Some(order) = self.popup_order.get_mut(owner.surface())
        {
            order.retain(|candidate| *candidate != key);
            if order.is_empty() {
                self.popup_order.remove(owner.surface());
            }
        }
    }

    fn constrain_popup(&mut self, id: &PopupId, client_request: bool) -> bool {
        let popup = &self.popups[&id.surface];
        let Some(parent) = popup.parent.as_ref() else {
            return false;
        };
        let Some(origin) = self.parent_origin(parent) else {
            return false;
        };
        let positioner = popup.native.with_pending_state(|state| state.positioner);
        let parent_size = positioner
            .parent_size
            .or_else(|| match parent {
                Parent::Root(id) => self.scene_owner_size(id),
                Parent::Popup(id) => self
                    .popups
                    .get(&id.surface)
                    .and_then(Popup::geometry)
                    .map(|geometry| geometry.size),
            })
            .expect("mapped parent has geometry");
        let anchor = positioner.anchor_rect;
        if anchor.loc.x < 0
            || anchor.loc.y < 0
            || i64::from(anchor.loc.x) + i64::from(anchor.size.w) > i64::from(parent_size.w)
            || i64::from(anchor.loc.y) + i64::from(anchor.size.h) > i64::from(parent_size.h)
        {
            if client_request {
                popup.native.client().xdg_wm_base().post_error(
                    xdg_wm_base::Error::InvalidPositioner,
                    "popup anchor must lie within its parent geometry",
                );
            }
            return false;
        }
        let Some(configuration) = popup
            .owner
            .as_ref()
            .and_then(|owner| self.scene_owner_configuration(owner))
        else {
            return false;
        };
        let bounds = Rectangle::new(
            (configuration.location.to_f64() - origin).to_i32_round(),
            configuration
                .size
                .to_f64()
                .to_logical(configuration.scale)
                .to_i32_round(),
        );
        // Positioner helpers use i32 arithmetic. A legal wire offset may still
        // produce unrepresentable intermediate geometry; cancel that popup.
        let representable =
            |anchor: i32, extent: i32, offset: i32, size: i32, start: i32, length: i32| {
                let values = [
                    i64::from(anchor) + i64::from(offset) - i64::from(size),
                    i64::from(anchor) + i64::from(extent) + i64::from(offset) + i64::from(size),
                    i64::from(start),
                    i64::from(start) + i64::from(length),
                ];
                let low = *values.iter().min().unwrap();
                let high = *values.iter().max().unwrap();
                low >= i64::from(i32::MIN)
                    && high <= i64::from(i32::MAX)
                    && high - low <= i64::from(i32::MAX)
            };
        if bounds.size.w <= 0
            || bounds.size.h <= 0
            || !representable(
                anchor.loc.x,
                anchor.size.w,
                positioner.offset.x,
                positioner.rect_size.w,
                bounds.loc.x,
                bounds.size.w,
            )
            || !representable(
                anchor.loc.y,
                anchor.size.h,
                positioner.offset.y,
                positioner.rect_size.h,
                bounds.loc.y,
                bounds.size.h,
            )
        {
            return false;
        }
        popup.native.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(bounds)
        });
        true
    }

    fn send_popup_pending(&mut self, id: &PopupId) {
        let popup = self.popups.get_mut(&id.surface).unwrap();
        if popup.dismissed || popup.in_flight.is_some() {
            return;
        }
        if !popup.native.is_initial_configure_sent() {
            popup.in_flight = Some(if let Some(token) = popup.reposition.take() {
                popup.native.send_repositioned(token)
            } else {
                popup
                    .native
                    .send_configure()
                    .expect("initial popup configure is permitted")
            });
        } else if let Some(token) = popup.reposition.take() {
            popup.in_flight = Some(popup.native.send_repositioned(token));
        } else if popup.mapped
            && popup
                .native
                .with_committed_state(|state| state.is_some_and(|state| state.positioner.reactive))
        {
            popup.in_flight = popup
                .native
                .send_pending_configure()
                .expect("committed reactive positioner permits reconfiguration");
        }
    }

    pub(super) fn refresh_root_popups(&mut self, owner: &ObjectId) {
        let length = self.popup_order.get(owner).map_or(0, Vec::len);
        for index in 0..length {
            let id = self.popup_order[owner][index].clone();
            let popup = &self.popups[&id.surface];
            if popup.dismissed {
                continue;
            }
            let root_valid = popup
                .owner
                .as_ref()
                .is_some_and(|owner| self.eligible_scene_owner(owner));
            let is_agent = popup
                .owner
                .as_ref()
                .and_then(|owner| self.scene_owner_agent_space(owner))
                .is_some();
            if !root_valid || (!is_agent && self.outputs.is_empty()) {
                self.dismiss_popup(&id);
                continue;
            }
            let mapped = popup.mapped;
            let refresh = !popup.native.is_initial_configure_sent()
                || popup.reposition.is_some()
                || popup
                    .native
                    .with_pending_state(|state| state.positioner.reactive);
            if refresh && !self.constrain_popup(&id, false) {
                if mapped {
                    self.dismiss_popup(&id);
                }
                continue;
            }
            // A popup's first configure is sent only by its initial surface commit.
            if self.popups[&id.surface].native.is_initial_configure_sent() {
                self.send_popup_pending(&id);
            }
            let surface = self.popups[&id.surface].native.wl_surface().clone();
            self.refresh_output_tree(&surface);
        }
    }

    pub(super) fn refresh_all_popups(&mut self) {
        let owners: Vec<_> = self.popup_order.keys().cloned().collect();
        for owner in owners {
            self.refresh_root_popups(&owner);
        }
    }

    pub(super) fn refresh_popup_parents(&mut self, surface: &WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        let owner = self.surface_owner(&root);
        if let Some(owner) = owner {
            self.refresh_root_popups(owner.surface());
        }
    }

    pub(super) fn commit_popup(&mut self, surface: &WlSurface) {
        if let Some(popup) = self.popups.get_mut(&surface.id()) {
            if popup.dismissed {
                return;
            }
            if popup.owner.is_none() {
                let id = popup.id.clone();
                self.dismiss_popup(&id);
                return;
            }
            let was_mapped = popup.mapped;
            popup.mapped = popup
                .native
                .with_cached_state(|state| state.last_acked.is_some())
                && with_renderer_surface_state(surface, |state| state.buffer().is_some())
                    .unwrap_or(false);
            let id = popup.id.clone();
            let owner = popup.owner.clone();
            let mapped = popup.mapped;
            if was_mapped && !mapped {
                self.dismiss_popup(&id);
                return;
            }
            let initial = !self.popups[&id.surface].native.is_initial_configure_sent();
            if !self.constrain_popup(&id, initial) {
                self.dismiss_popup(&id);
                return;
            }
            self.send_popup_pending(&id);
            let agent_space = owner
                .as_ref()
                .and_then(|owner| self.scene_owner_agent_space(owner));
            if let Some(space) = agent_space {
                if !was_mapped
                    && mapped
                    && let Some(runtime) = self.agent_spaces.runtimes.get(&space)
                {
                    let output = runtime.output.clone();
                    with_surface_tree_downward(
                        surface,
                        (),
                        |_, _, _| TraversalAction::DoChildren(()),
                        |surf, _, _| output.enter(surf),
                        |_, _, _| true,
                    );
                }
                self.agent_spaces.touch(space);
            }
            if let Some(owner) = owner {
                self.refresh_root_popups(owner.surface());
            }
            if let Some(space) = agent_space {
                self.sync_agent_popup_grab(space);
            } else {
                self.sync_popup_grab();
            }
        } else {
            self.refresh_popup_parents(surface);
        }
    }

    pub(super) fn ack_popup(&mut self, surface: &WlSurface, serial: Serial) {
        if let Some(popup) = self.popups.get_mut(&surface.id())
            && popup.in_flight.is_some_and(|pending| serial >= pending)
        {
            popup.in_flight = None;
            let id = popup.id.clone();
            if !popup.dismissed && self.constrain_popup(&id, false) {
                self.send_popup_pending(&id);
            }
        }
    }

    pub(super) fn reposition_popup(
        &mut self,
        native: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let Some(popup) = self
            .popups
            .get_mut(&native.wl_surface().id())
            .filter(|popup| !popup.dismissed)
        else {
            return;
        };
        let id = popup.id.clone();
        popup
            .native
            .with_pending_state(|state| state.positioner = positioner);
        popup.reposition = Some(token);
        if self.constrain_popup(&id, true) {
            if self.popups[&id.surface].native.is_initial_configure_sent() {
                self.send_popup_pending(&id);
            }
        } else {
            self.dismiss_popup(&id);
        }
    }
}
