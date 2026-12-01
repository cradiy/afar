use std::cell::{Cell, RefCell};

use smithay::{
    input::Seat,
    reexports::{
        wayland_protocols::xwayland::keyboard_grab::zv1::server::zwp_xwayland_keyboard_grab_v1::ZwpXwaylandKeyboardGrabV1,
        wayland_server::Resource,
    },
    wayland::{
        compositor::with_states,
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor, KeyboardShortcutsInhibitorSeat,
        },
        xwayland_keyboard_grab::{XWaylandKeyboardGrab, XWaylandKeyboardGrabHandler},
    },
};

use super::{State, WaylandServer, WlSurface};

impl WaylandServer {
    pub fn keyboard_shortcuts_inhibited(&self) -> bool {
        !self.state.session_lock.active()
            && self
                .state
                .shortcuts_inhibited(self.state.keyboard.current_focus().as_ref())
    }
}

// The user's decision belongs to the surface, independently of the client's
// inhibitor or XWayland grab object. Recreating that object must not undo the decision.
struct UserDisabled(Cell<bool>);
struct X11KeyboardGrabs(RefCell<Vec<ZwpXwaylandKeyboardGrabV1>>);

fn user_disabled(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<UserDisabled>()
            .is_some_and(|disabled| disabled.0.get())
    })
}

fn has_live_x11_keyboard_grab(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<X11KeyboardGrabs>()
            .is_some_and(|grabs| grabs.0.borrow().iter().any(Resource::is_alive))
    })
}

impl State {
    pub(super) fn shortcuts_inhibited(&self, focus: Option<&WlSurface>) -> bool {
        focus.is_some_and(|surface| {
            self.seat
                .keyboard_shortcuts_inhibitor_for_surface(surface)
                .is_some_and(|inhibitor| inhibitor.is_active())
                || (has_live_x11_keyboard_grab(surface) && !user_disabled(surface))
        })
    }

    pub(super) fn toggle_shortcut_inhibition(&mut self, focus: &WlSurface) -> bool {
        let inhibitor = self.seat.keyboard_shortcuts_inhibitor_for_surface(focus);
        let has_x11_grab = has_live_x11_keyboard_grab(focus);
        if inhibitor.is_none() && !has_x11_grab {
            return false;
        }
        let disabled = self.shortcuts_inhibited(Some(focus));
        with_states(focus, |states| {
            states
                .data_map
                .insert_if_missing(|| UserDisabled(Cell::new(disabled)));
            states
                .data_map
                .get::<UserDisabled>()
                .unwrap()
                .0
                .set(disabled);
        });
        if let Some(inhibitor) = inhibitor {
            if disabled {
                inhibitor.inactivate();
            } else {
                inhibitor.activate();
            }
        }
        if !disabled && self.keyboard.current_focus().as_ref() == Some(focus) {
            self.key_filter.cancel_press();
        }
        true
    }
}

impl KeyboardShortcutsInhibitHandler for State {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.shortcuts_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        let disabled = user_disabled(inhibitor.wl_surface());
        if disabled {
            inhibitor.inactivate();
        } else {
            inhibitor.activate();
            if self.keyboard.current_focus().as_ref() == Some(inhibitor.wl_surface()) {
                self.key_filter.cancel_press();
            }
        }
    }
}

impl XWaylandKeyboardGrabHandler for State {
    fn grab(
        &mut self,
        surface: WlSurface,
        seat: Seat<Self>,
        grab: XWaylandKeyboardGrab<Self>,
    ) {
        if seat != self.seat {
            return;
        }
        with_states(&surface, |states| {
            states
                .data_map
                .insert_if_missing(|| X11KeyboardGrabs(RefCell::new(Vec::new())));
            let mut grabs = states.data_map.get::<X11KeyboardGrabs>().unwrap().0.borrow_mut();
            grabs.retain(Resource::is_alive);
            grabs.push(grab.grab().clone());
        });
        if !user_disabled(&surface)
            && !self.session_lock.active()
            && self.keyboard.current_focus().as_ref() == Some(&surface)
        {
            self.key_filter.cancel_press();
        }
    }

    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        self.xwayland_client
            .as_ref()
            .is_some_and(|client| surface.client().as_ref() == Some(client))
            .then(|| surface.clone())
    }
}
