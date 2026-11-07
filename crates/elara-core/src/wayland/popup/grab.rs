use smithay::{
    backend::input::InputTime, input::Seat, reexports::wayland_server::protocol::wl_seat::WlSeat,
    utils::SERIAL_COUNTER, wayland::compositor::get_parent,
};

use super::*;

/// One seat's explicit popup chain. Surface trees, mapping and stacking remain
/// owned by the existing popup and window records.
pub(in super::super) struct PopupGrab {
    top: PopupId,
    owner: WindowId,
    restore: Option<WindowId>,
}

impl State {
    fn eligible_grab_window(&self, id: &WindowId) -> bool {
        self.windows.get(&id.surface).is_some_and(|window| {
            window.id == *id
                && window.mapped
                && window.location.is_some()
                && window.native.wl_surface().is_alive()
                && window.native.xdg_toplevel().is_alive()
        })
    }

    fn input_owner(&self, surface: &WlSurface) -> Option<&WindowId> {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.windows
            .get(&root.id())
            .map(|window| &window.id)
            .or_else(|| {
                self.popups
                    .get(&root.id())
                    .and_then(|popup| popup.owner.as_ref())
            })
    }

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
        let owner = popup.owner.clone().expect("eligible popup has an owner");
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
            && grab.owner.surface.same_client_as(&id.surface)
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
        let pointer_action = self.pointer.has_grab(serial)
            && self.pointer.grab_start_data().is_some_and(|start| {
                self.pointer.is_button_pressed(start.button)
                    && start
                        .focus
                        .as_ref()
                        .is_some_and(|(surface, _)| self.input_owner(surface) == Some(&owner))
            });
        let keyboard_action = self.keyboard_trigger.as_ref().is_some_and(|trigger| {
            trigger.serial == serial
                && self.keyboard.current_focus().is_some_and(|surface| {
                    surface.id() == trigger.surface && self.input_owner(&surface) == Some(&owner)
                })
        });
        let inherited = self.popup_grab.as_ref().is_some_and(|grab| {
            grab.owner == owner
                && self.popups[&grab.top.surface].grab_serial == Some(serial)
                && matches!(&popup.parent, Some(Parent::Popup(parent)) if *parent == grab.top)
        });
        if !seat_matches
            || self.keyboard_activity != InputActivity::Enabled
            || self.pointer_activity != InputActivity::Enabled
            || !self.eligible_grab_window(&owner)
            || self.interaction.is_some()
            || !(pointer_action || keyboard_action || inherited)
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
        self.keyboard_trigger = None;
        self.popups.get_mut(&id.surface).unwrap().grab_serial = Some(serial);
        self.sync_popup_grab();
        self.refresh_pointer(InputTime::now());
    }

    pub(in super::super) fn popup_pointer_allowed(&self, surface: &ObjectId) -> bool {
        if self.input_popup_contains(surface) {
            return true;
        }
        self.popup_grab
            .as_ref()
            .is_none_or(|grab| grab.owner.surface.same_client_as(surface))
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
            self.cancel_keyboard();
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
                && self.eligible_grab_window(&grab.owner)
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
            if self.keyboard_activity != InputActivity::Enabled
                || self.pointer_activity != InputActivity::Enabled
            {
                self.popup_grab = Some(grab);
                self.change_keyboard_focus(None);
                return;
            }
            self.change_keyboard_focus(Some(grab.owner.clone()));
            let mut id = top;
            let surface = loop {
                let popup = &self.popups[&id.surface];
                if popup.mapped {
                    break popup.native.wl_surface().clone();
                }
                match &popup.parent {
                    Some(Parent::Popup(parent)) => id = parent.clone(),
                    _ => {
                        break self.windows[&grab.owner.surface]
                            .native
                            .wl_surface()
                            .clone();
                    }
                }
            };
            self.popup_grab = Some(grab);
            Some(surface)
        } else {
            if !self.eligible_grab_window(&grab.owner) {
                self.cancel_keyboard();
            }
            let restore = grab.restore.filter(|id| {
                self.keyboard_activity == InputActivity::Enabled
                    && self.pointer_activity == InputActivity::Enabled
                    && self.eligible_grab_window(id)
            });
            self.change_keyboard_focus(restore.clone());
            restore.map(|id| self.windows[&id.surface].native.wl_surface().clone())
        };
        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != target {
            self.keyboard_trigger = None;
            self.prepare_input_focus_change();
            self.data_device_focus(&self.seat.clone(), target.as_ref());
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }
}
