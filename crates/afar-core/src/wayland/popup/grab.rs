use smithay::{
    backend::input::InputTime, input::Seat, reexports::wayland_server::protocol::wl_seat::WlSeat,
    utils::SERIAL_COUNTER,
};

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

    fn popup_keyboard_restore(&self, owner: Option<SceneOwner>) -> Option<SceneOwner> {
        owner.filter(|owner| {
            self.input_activity == InputActivity::Enabled
                && self.eligible_scene_owner(owner)
                && match owner {
                    SceneOwner::Layer(id) => self.layer_accepts_keyboard(id),
                    SceneOwner::Window(_) => true,
                }
        })
    }
}
