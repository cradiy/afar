use std::collections::HashMap;

use afar_protocols::hyprland_focus_grab::server::{
    hyprland_focus_grab_manager_v1::{self as manager, HyprlandFocusGrabManagerV1},
    hyprland_focus_grab_v1::{self as grab, HyprlandFocusGrabV1},
};
use smithay::{
    backend::input::InputTime,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        backend::{ClientId, GlobalId},
    },
    utils::SERIAL_COUNTER,
    wayland::compositor::get_parent,
};

use super::{ClientState, InputActivity, ObjectId, State, WlSurface, scene::SceneOwner};

struct GrabEntry {
    resource: HyprlandFocusGrabV1,
    pending: Vec<WlSurface>,
    committed: Vec<WlSurface>,
}

struct ActiveFocusGrab {
    grab_id: ObjectId,
    restore: Option<SceneOwner>,
}

pub(super) struct FocusGrabs {
    _global: GlobalId,
    grabs: HashMap<ObjectId, GrabEntry>,
    active: Option<ActiveFocusGrab>,
}

impl FocusGrabs {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<State, HyprlandFocusGrabManagerV1, _>(1, ()),
            grabs: HashMap::new(),
            active: None,
        }
    }
}

impl State {
    pub(super) fn focus_grab_active(&self) -> bool {
        self.focus_grabs.active.is_some()
    }

    pub(super) fn focus_grab_allows_surface(&self, surface: &WlSurface) -> bool {
        let Some(active) = &self.focus_grabs.active else {
            return true;
        };
        if self.input_popup_contains(&surface.id()) {
            return true;
        }
        let Some(entry) = self.focus_grabs.grabs.get(&active.grab_id) else {
            return true;
        };
        let mut current = surface.clone();
        loop {
            if entry
                .committed
                .iter()
                .any(|allowed| allowed.id() == current.id())
            {
                return true;
            }
            let Some(parent) = get_parent(&current) else {
                return false;
            };
            current = parent;
        }
    }

    pub(super) fn focus_grab_allows_surface_id(&self, surface_id: &ObjectId) -> bool {
        if self.focus_grabs.active.is_none() {
            return true;
        }
        if self.input_popup_contains(surface_id) {
            return true;
        }
        self.surfaces
            .get(surface_id)
            .is_some_and(|surface| self.focus_grab_allows_surface(surface))
    }

    pub(super) fn focus_grab_contains_owner(&self, owner: &SceneOwner) -> bool {
        let Some(active) = &self.focus_grabs.active else {
            return false;
        };
        let Some(entry) = self.focus_grabs.grabs.get(&active.grab_id) else {
            return false;
        };
        entry.committed.iter().any(|surface| {
            surface.id() == *owner.surface()
                || self.surface_owner(surface).as_ref() == Some(owner)
        })
    }

    fn focus_grab_blocked(&self) -> bool {
        self.session_lock.active()
            || self.input_activity != InputActivity::Enabled
            || self.exclusive_layer().is_some()
            || self.interaction.is_some()
            || self.pointer_drag_active()
            || self.screenshot.is_active()
    }

    fn focus_grab_surface_eligible(&self, surface: &WlSurface) -> bool {
        if !surface.is_alive() || !self.surfaces.contains_key(&surface.id()) {
            return false;
        }
        match self.surface_owner(surface) {
            Some(SceneOwner::Window(id)) => self.windows.get(&id.surface).is_some_and(|window| {
                !window.is_minimized()
                    && self.window_in_active_space(window)
                    && !self.spaces.is_agent(window.space)
            }),
            Some(SceneOwner::Layer(id)) => self.layer_live(&id),
            None => true,
        }
    }

    fn restore_focus_grab_owner(&mut self, restore: Option<SceneOwner>) {
        let restore = self.popup_keyboard_restore(restore);
        self.change_scene_focus(restore.clone());
        if self.x11_keys.is_some() {
            return;
        }
        let target = restore.and_then(|owner| self.scene_owner_surface(&owner).cloned());
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != target {
            self.keyboard_trigger = None;
            self.prepare_input_focus_change();
            self.selection_focus(&self.seat.clone(), target.as_ref());
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }

    /// Cancels the active focus grab (sending `cleared` if alive) and optionally
    /// restores the previous keyboard focus.
    pub(super) fn clear_focus_grab(&mut self, restore_focus: bool) {
        let Some(active) = self.focus_grabs.active.take() else {
            return;
        };
        if let Some(entry) = self.focus_grabs.grabs.get_mut(&active.grab_id) {
            entry.pending.clear();
            entry.committed.clear();
            if entry.resource.is_alive() {
                entry.resource.cleared();
            }
        }
        self.placement_update = true;
        if restore_focus {
            self.restore_focus_grab_owner(active.restore);
        }
    }

    fn deactivate_focus_grab_silently(&mut self, grab_id: &ObjectId, restore_focus: bool) {
        if self
            .focus_grabs
            .active
            .as_ref()
            .is_none_or(|active| active.grab_id != *grab_id)
        {
            return;
        }
        let active = self.focus_grabs.active.take().unwrap();
        self.placement_update = true;
        if restore_focus {
            self.restore_focus_grab_owner(active.restore);
        }
    }

    pub(super) fn retire_focus_grab_surface(&mut self, surface_id: &ObjectId) {
        let mut active_affected = false;
        let active_id = self
            .focus_grabs
            .active
            .as_ref()
            .map(|active| active.grab_id.clone());
        for (grab_id, entry) in &mut self.focus_grabs.grabs {
            entry.pending.retain(|surface| surface.id() != *surface_id);
            let before = entry.committed.len();
            entry
                .committed
                .retain(|surface| surface.id() != *surface_id);
            if Some(grab_id) == active_id.as_ref() && entry.committed.len() != before {
                active_affected = true;
            }
        }
        if active_affected {
            self.sync_focus_grab();
        }
    }

    pub(super) fn unmap_focus_grab_surface(&mut self, surface_id: &ObjectId) {
        let Some(active_id) = self
            .focus_grabs
            .active
            .as_ref()
            .map(|active| active.grab_id.clone())
        else {
            return;
        };
        let removed = self
            .focus_grabs
            .grabs
            .get_mut(&active_id)
            .is_some_and(|entry| {
                let before = entry.committed.len();
                entry
                    .committed
                    .retain(|surface| surface.id() != *surface_id);
                entry.committed.len() != before
            });
        if removed {
            self.sync_focus_grab();
        }
    }

    pub(super) fn sync_focus_grab(&mut self) {
        let Some(active_id) = self
            .focus_grabs
            .active
            .as_ref()
            .map(|active| active.grab_id.clone())
        else {
            return;
        };
        if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
            self.clear_focus_grab(false);
            return;
        }
        let live_surfaces = &self.surfaces;
        let Some(entry) = self.focus_grabs.grabs.get_mut(&active_id) else {
            let active = self.focus_grabs.active.take().unwrap();
            self.placement_update = true;
            self.restore_focus_grab_owner(active.restore);
            return;
        };
        entry
            .committed
            .retain(|surface| surface.is_alive() && live_surfaces.contains_key(&surface.id()));
        if entry.committed.is_empty() {
            self.clear_focus_grab(true);
            return;
        }
        let candidates = entry.committed.clone();
        let current = self.keyboard.current_focus();
        let keep_current = current.as_ref().is_some_and(|surface| {
            candidates
                .iter()
                .any(|allowed| allowed.id() == surface.id())
                && self.focus_grab_surface_eligible(surface)
        });
        let target = if keep_current {
            current
        } else {
            candidates
                .iter()
                .find(|surface| {
                    self.focus_grab_surface_eligible(surface)
                        && self.surface_origin(surface).is_some()
                })
                .or_else(|| {
                    candidates
                        .iter()
                        .find(|surface| self.focus_grab_surface_eligible(surface))
                })
                .cloned()
        };
        let Some(target) = target else {
            self.clear_focus_grab(true);
            return;
        };
        let scene_owner = self.surface_owner(&target).filter(|owner| match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .is_some_and(|window| self.keyboard_eligible(window)),
            SceneOwner::Layer(id) => self.layer_mapped_live(id),
        });
        if let Some(owner) = scene_owner {
            if self.keyboard_focus.as_ref() != Some(&owner) {
                self.change_scene_focus(Some(owner));
            }
        } else if self.keyboard_focus.is_some() {
            self.change_scene_focus(None);
        }
        if self.x11_keys.is_some() {
            return;
        }
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus().as_ref() != Some(&target) {
            self.keyboard_trigger = None;
            self.prepare_input_focus_change();
            self.selection_focus(&self.seat.clone(), Some(&target));
            keyboard.set_focus(self, Some(target), SERIAL_COUNTER.next_serial());
        }
    }

    fn commit_focus_grab(&mut self, resource: &HyprlandFocusGrabV1) {
        let grab_id = resource.id();
        let live_surfaces = &self.surfaces;
        let pending = {
            let Some(entry) = self.focus_grabs.grabs.get_mut(&grab_id) else {
                return;
            };
            entry
                .pending
                .retain(|surface| surface.is_alive() && live_surfaces.contains_key(&surface.id()));
            entry.pending.clone()
        };
        if pending.is_empty() {
            if let Some(entry) = self.focus_grabs.grabs.get_mut(&grab_id) {
                entry.committed.clear();
            }
            self.deactivate_focus_grab_silently(&grab_id, true);
            self.refresh_pointer(InputTime::now());
            return;
        }
        if self.focus_grab_blocked() {
            let was_active = self
                .focus_grabs
                .active
                .as_ref()
                .is_some_and(|active| active.grab_id == grab_id);
            if was_active {
                self.clear_focus_grab(false);
            } else {
                if let Some(entry) = self.focus_grabs.grabs.get_mut(&grab_id) {
                    entry.pending.clear();
                    entry.committed.clear();
                }
                if resource.is_alive() {
                    resource.cleared();
                }
            }
            return;
        }
        let already_active = self
            .focus_grabs
            .active
            .as_ref()
            .is_some_and(|active| active.grab_id == grab_id);
        if !already_active {
            let inherited_restore = self.focus_grabs.active.take().map(|old| {
                if let Some(old_entry) = self.focus_grabs.grabs.get_mut(&old.grab_id) {
                    old_entry.pending.clear();
                    old_entry.committed.clear();
                    if old_entry.resource.is_alive() {
                        old_entry.resource.cleared();
                    }
                }
                old.restore
            });
            if self.popup_grab.is_some() {
                self.dismiss_popup_grab();
            }
            let restore = inherited_restore.unwrap_or_else(|| self.keyboard_focus.clone());
            let pointer = self.pointer.clone();
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
            self.move_drop = None;
            self.keyboard_trigger = None;
            self.pointer_trigger = None;
            self.focus_grabs.active = Some(ActiveFocusGrab {
                grab_id: grab_id.clone(),
                restore,
            });
        }
        if let Some(entry) = self.focus_grabs.grabs.get_mut(&grab_id) {
            entry.committed = pending;
        }
        self.sync_focus_grab();
        self.refresh_pointer(InputTime::now());
    }
}

impl GlobalDispatch<HyprlandFocusGrabManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<HyprlandFocusGrabManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_unrestricted(&client)
    }
}

impl Dispatch<HyprlandFocusGrabManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &HyprlandFocusGrabManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CreateGrab { grab } => {
                let resource = data_init.init(grab, ());
                state.focus_grabs.grabs.insert(
                    resource.id(),
                    GrabEntry {
                        resource,
                        pending: Vec::new(),
                        committed: Vec::new(),
                    },
                );
            }
            manager::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<HyprlandFocusGrabV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &HyprlandFocusGrabV1,
        request: grab::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            grab::Request::AddSurface { surface } => {
                if let Some(entry) = state.focus_grabs.grabs.get_mut(&resource.id())
                    && !entry
                        .pending
                        .iter()
                        .any(|existing| existing.id() == surface.id())
                {
                    entry.pending.push(surface);
                }
            }
            grab::Request::RemoveSurface { surface } => {
                if let Some(entry) = state.focus_grabs.grabs.get_mut(&resource.id()) {
                    entry.pending.retain(|existing| existing.id() != surface.id());
                }
            }
            grab::Request::Commit => {
                state.commit_focus_grab(resource);
            }
            grab::Request::Destroy => {
                let grab_id = resource.id();
                state.focus_grabs.grabs.remove(&grab_id);
                state.deactivate_focus_grab_silently(&grab_id, true);
                state.refresh_pointer(InputTime::now());
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &HyprlandFocusGrabV1, _: &()) {
        let grab_id = resource.id();
        state.focus_grabs.grabs.remove(&grab_id);
        state.deactivate_focus_grab_silently(&grab_id, true);
        state.refresh_pointer(InputTime::now());
    }
}
