use smithay::{
    backend::input::InputTime,
    input::Seat,
    reexports::wayland_server::protocol::wl_seat::WlSeat,
    utils::SERIAL_COUNTER,
    wayland::selection::{
        data_device::set_data_device_focus, primary_selection::set_primary_focus,
    },
};

use super::super::SpaceId;
use super::*;

/// One seat's explicit popup chain. Surface trees, mapping and stacking remain
/// owned by the existing popup and window records.
pub(in super::super) struct PopupGrab {
    top: PopupId,
    owner: SceneOwner,
    restore: Option<SceneOwner>,
}

impl PopupGrab {
    pub(in super::super) fn owner(&self) -> &SceneOwner {
        &self.owner
    }
}

impl State {
    pub(in super::super) fn begin_popup_grab(
        &mut self,
        native: PopupSurface,
        seat: WlSeat,
        serial: Serial,
    ) {
        let popup = &self.popups[&native.wl_surface().id()];
        if popup.dismissed {
            return;
        }
        let id = popup.id.clone();
        let Some(owner) = popup.owner.clone() else {
            self.dismiss_popup(&id);
            return;
        };
        if let Some(Parent::Popup(parent)) = &popup.parent {
            let parent = &self.popups[&parent.surface];
            if parent.grab_serial.is_none() {
                native.client().xdg_wm_base().post_error(
                    xdg_wm_base::Error::InvalidPopupParent,
                    "a grabbing popup requires a grabbing parent",
                );
                return;
            }
        }
        if let Some(space) = self.scene_owner_agent_space(&owner) {
            self.begin_agent_popup_grab(space, native, seat, serial, id, owner);
            return;
        }
        if let Some(grab) = &self.popup_grab
            && grab.owner.surface().same_client_as(&id.surface)
            && popup.parent.as_ref().is_none_or(
                |parent| !matches!(parent, Parent::Popup(parent) if *parent == grab.top),
            )
        {
            native.client().xdg_wm_base().post_error(
                xdg_wm_base::Error::NotTheTopmostPopup,
                "a nested grab must extend the topmost grabbing popup",
            );
            return;
        }
        let seat_matches = Seat::<Self>::from_resource(&seat).is_some_and(|seat| {
            seat.get_pointer().as_ref() == Some(&self.pointer)
                && seat.get_keyboard().as_ref() == Some(&self.keyboard)
        });
        let pointer_action = (self.pointer.has_grab(serial)
            && self.pointer.grab_start_data().is_some_and(|start| {
                self.pointer.is_button_pressed(start.button)
                    && start.focus.as_ref().is_some_and(|(surface, _)| {
                        self.surface_owner(surface).as_ref() == Some(&owner)
                    })
            }))
            || self.pointer_trigger.as_ref().is_some_and(|trigger| {
                trigger.matches(serial)
                    && self.pointer.current_focus().is_some_and(|surface| {
                        surface.id() == trigger.surface
                            && self.surface_owner(&surface).as_ref() == Some(&owner)
                    })
            });
        let touch_action = self
            .touch_action(serial)
            .is_some_and(|(_, _, surface)| self.surface_owner(&surface).as_ref() == Some(&owner));
        let tablet_action = self
            .tablet_popup_action(serial)
            .is_some_and(|surface| self.surface_owner(surface).as_ref() == Some(&owner));
        let keyboard_action = self.keyboard_trigger.as_ref().is_some_and(|trigger| {
            trigger.matches(serial)
                && self.keyboard.current_focus().is_some_and(|surface| {
                    surface.id() == trigger.surface
                        && self.surface_owner(&surface).as_ref() == Some(&owner)
                })
        });
        let inherited = self.popup_grab.as_ref().is_some_and(|grab| {
            grab.owner == owner
                && self.popups[&grab.top.surface].grab_serial == Some(serial)
                && matches!(&popup.parent, Some(Parent::Popup(parent)) if *parent == grab.top)
        });
        if !seat_matches
            || self.input_activity != InputActivity::Enabled
            || !self.eligible_scene_owner(&owner)
            || self.interaction.is_some()
            || !(pointer_action || touch_action || tablet_action || keyboard_action || inherited)
            || self.tablet_grab_conflicts(&id.surface)
            || self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| grab.owner != owner)
            || self.pointer.grab_start_data().is_some_and(|start| {
                start
                    .focus
                    .is_none_or(|(surface, _)| !surface.id().same_client_as(&id.surface))
            })
        {
            self.dismiss_popup(&id);
            return;
        }
        if let Some(grab) = &mut self.popup_grab {
            grab.top = id.clone();
        } else {
            self.clear_focus_grab(false);
            self.popup_grab = Some(PopupGrab {
                top: id.clone(),
                owner,
                restore: self.keyboard_focus.clone(),
            });
            // Explicit popup routing replaces the initiating implicit click grab.
            // Keep its held buttons so their eventual releases remain paired.
            let pointer = self.pointer.clone();
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        }
        self.move_drop = None;
        self.keyboard_trigger = None;
        self.pointer_trigger = None;
        self.popups.get_mut(&id.surface).unwrap().grab_serial = Some(serial);
        self.begin_tablet_popup_grab();
        self.sync_popup_grab();
        self.refresh_pointer(InputTime::now());
    }

    pub(in super::super) fn popup_pointer_allowed(&self, surface: &ObjectId) -> bool {
        if self.input_popup_contains(surface) {
            return true;
        }
        self.popup_grab
            .as_ref()
            .is_none_or(|grab| grab.owner.surface().same_client_as(surface))
            && self.focus_grab_allows_surface_id(surface)
    }

    pub(in super::super) fn dismiss_popup_grab(&mut self) {
        if let Some(grab) = &self.popup_grab {
            let mut root = grab.top.clone();
            while let Some(Parent::Popup(parent)) = &self.popups[&root.surface].parent {
                root = parent.clone();
            }
            self.dismiss_popup(&root);
        }
    }

    pub(in super::super) fn suspend_popup_grab(&mut self) {
        if let Some(grab) = &mut self.popup_grab {
            grab.restore = None;
        }
        self.dismiss_all_popups();
    }

    pub(in super::super) fn sync_popup_grab(&mut self) {
        let Some(mut grab) = self.popup_grab.take() else {
            return;
        };
        let mut top = Some(grab.top.clone());
        while let Some(id) = &top {
            let popup = &self.popups[&id.surface];
            if !popup.dismissed
                && popup.native.wl_surface().is_alive()
                && popup.native.xdg_popup().is_alive()
                && self.eligible_scene_owner(&grab.owner)
            {
                break;
            }
            top = match &popup.parent {
                Some(Parent::Popup(parent))
                    if self.popups[&parent.surface].grab_serial.is_some() =>
                {
                    Some(parent.clone())
                }
                _ => None,
            };
        }
        let target = if let Some(top) = top {
            grab.top = top.clone();
            if self.input_activity != InputActivity::Enabled {
                self.popup_grab = Some(grab);
                self.change_keyboard_focus(None);
                return;
            }
            if matches!(&grab.owner, SceneOwner::Layer(id) if !self.layer_accepts_keyboard(id)) {
                // Layer reconciliation may already have restored an application
                // after the parent dropped keyboard interactivity.
                let restore = self
                    .popup_keyboard_restore(grab.restore.clone())
                    .or_else(|| self.popup_keyboard_restore(self.keyboard_focus.clone()));
                grab.restore = restore.clone();
                self.popup_grab = Some(grab);
                self.change_scene_focus(restore.clone());
                restore.and_then(|owner| self.scene_owner_surface(&owner).cloned())
            } else {
                self.change_scene_focus(Some(grab.owner.clone()));
                let mut id = top;
                let surface = loop {
                    let popup = &self.popups[&id.surface];
                    if popup.mapped {
                        break popup.native.wl_surface().clone();
                    }
                    match &popup.parent {
                        Some(Parent::Popup(parent)) => id = parent.clone(),
                        _ => {
                            break self.scene_owner_surface(&grab.owner).unwrap().clone();
                        }
                    }
                };
                self.popup_grab = Some(grab);
                Some(surface)
            }
        } else {
            self.placement_update = true;
            if !self.eligible_scene_owner(&grab.owner)
                && self.keyboard_focus.as_ref() == Some(&grab.owner)
            {
                self.cancel_keyboard();
            }
            let restore = self.popup_keyboard_restore(grab.restore);
            self.change_scene_focus(restore.clone());
            restore.and_then(|id| self.scene_owner_surface(&id).cloned())
        };
        // Restoring an X11 owner must finish its XWM focus handshake first.
        if self.x11_keys.is_some() {
            return;
        }
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != target {
            self.keyboard_trigger = None;
            self.prepare_input_focus_change();
            self.selection_focus(&self.seat.clone(), target.as_ref());
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }

    pub(in super::super) fn popup_keyboard_restore(&self, owner: Option<SceneOwner>) -> Option<SceneOwner> {
        owner.filter(|owner| {
            self.input_activity == InputActivity::Enabled
                && self.eligible_scene_owner(owner)
                && match owner {
                    SceneOwner::Layer(id) => self.layer_accepts_keyboard(id),
                    SceneOwner::Window(_) => true,
                }
        })
    }

    fn begin_agent_popup_grab(
        &mut self,
        space: SpaceId,
        native: PopupSurface,
        seat: WlSeat,
        serial: Serial,
        id: PopupId,
        owner: SceneOwner,
    ) {
        let popup = &self.popups[&id.surface];
        if let Some(grab) = self
            .agent_spaces
            .runtimes
            .get(&space)
            .and_then(|runtime| runtime.popup_grab.as_ref())
            && grab.owner.surface().same_client_as(&id.surface)
            && popup.parent.as_ref().is_none_or(
                |parent| !matches!(parent, Parent::Popup(parent) if *parent == grab.top),
            )
        {
            native.client().xdg_wm_base().post_error(
                xdg_wm_base::Error::NotTheTopmostPopup,
                "a nested grab must extend the topmost grabbing popup",
            );
            return;
        }
        let valid = {
            let Some(runtime) = self.agent_spaces.runtimes.get(&space) else {
                self.dismiss_popup(&id);
                return;
            };
            let seat_matches = Seat::<Self>::from_resource(&seat)
                .is_some_and(|seat| seat == runtime.seat);
            let trigger_matches = runtime.input_serials.delivered(serial, owner.surface()).is_some()
                || (runtime.pointer.has_grab(serial)
                    && runtime.pointer.grab_start_data().is_some_and(|start| {
                        start.focus.as_ref().is_some_and(|(surface, _)| {
                            self.surface_owner(surface).as_ref() == Some(&owner)
                        })
                    }))
                || runtime.popup_grab.as_ref().is_some_and(|grab| {
                    grab.owner == owner
                        && self.popups[&grab.top.surface].grab_serial == Some(serial)
                        && matches!(&popup.parent, Some(Parent::Popup(parent)) if *parent == grab.top)
                });
            seat_matches
                && !self.session_lock.active()
                && self.eligible_scene_owner(&owner)
                && runtime
                    .popup_grab
                    .as_ref()
                    .is_none_or(|grab| grab.owner == owner)
                && trigger_matches
        };
        if !valid {
            self.dismiss_popup(&id);
            return;
        }
        let unset_pointer = {
            let runtime = self.agent_spaces.runtimes.get_mut(&space).unwrap();
            if let Some(grab) = &mut runtime.popup_grab {
                grab.top = id.clone();
                None
            } else {
                runtime.popup_grab = Some(PopupGrab {
                    top: id.clone(),
                    owner,
                    restore: None,
                });
                Some(runtime.pointer.clone())
            }
        };
        if let Some(pointer) = unset_pointer {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        }
        self.popups.get_mut(&id.surface).unwrap().grab_serial = Some(serial);
        self.sync_agent_popup_grab(space);
    }

    pub(in super::super) fn sync_agent_popup_grab(&mut self, space: SpaceId) {
        let Some(mut grab) = self
            .agent_spaces
            .runtimes
            .get_mut(&space)
            .and_then(|runtime| runtime.popup_grab.take())
        else {
            return;
        };
        let mut top = Some(grab.top.clone());
        while let Some(id) = &top {
            let popup = &self.popups[&id.surface];
            if !popup.dismissed
                && popup.native.wl_surface().is_alive()
                && popup.native.xdg_popup().is_alive()
                && self.eligible_scene_owner(&grab.owner)
            {
                break;
            }
            top = match &popup.parent {
                Some(Parent::Popup(parent))
                    if self.popups[&parent.surface].grab_serial.is_some() =>
                {
                    Some(parent.clone())
                }
                _ => None,
            };
        }
        let target = if let Some(top) = top {
            grab.top = top.clone();
            let mut id = top;
            let surface = loop {
                let popup = &self.popups[&id.surface];
                if popup.mapped {
                    break popup.native.wl_surface().clone();
                }
                match &popup.parent {
                    Some(Parent::Popup(parent)) => id = parent.clone(),
                    _ => break self.scene_owner_surface(&grab.owner).unwrap().clone(),
                }
            };
            if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
                runtime.popup_grab = Some(grab);
            }
            Some(surface)
        } else {
            self.agent_spaces
                .runtimes
                .get(&space)
                .and_then(|runtime| runtime.focused_window.as_ref())
                .and_then(|id| self.window(id))
                .filter(|w| w.mapped && w.space == space && w.surface().is_alive())
                .map(|w| w.surface().clone())
        };
        let Some((seat, keyboard)) = self
            .agent_spaces
            .runtimes
            .get(&space)
            .map(|runtime| (runtime.seat.clone(), runtime.keyboard.clone()))
        else {
            return;
        };
        if keyboard.current_focus() != target {
            let client = target.as_ref().and_then(Resource::client);
            set_data_device_focus::<Self>(&self.data_device.display, &seat, client.clone());
            set_primary_focus::<Self>(&self.data_device.display, &seat, client);
            if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
                runtime.input_serials.focus(target.as_ref());
            }
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }

    pub(in super::super) fn dismiss_agent_popup_grab(&mut self, space: SpaceId) {
        let Some(mut root) = self
            .agent_spaces
            .runtimes
            .get(&space)
            .and_then(|runtime| runtime.popup_grab.as_ref())
            .map(|grab| grab.top.clone())
        else {
            return;
        };
        while let Some(Parent::Popup(parent)) = &self.popups[&root.surface].parent {
            root = parent.clone();
        }
        self.dismiss_popup(&root);
    }
}
