use std::cell::Cell;

use smithay::wayland::{
    compositor::with_states,
    keyboard_shortcuts_inhibit::{
        KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
        KeyboardShortcutsInhibitorSeat,
    },
};

use super::{State, WaylandServer, WlSurface};

impl WaylandServer {
    pub fn keyboard_shortcuts_inhibited(&self) -> bool {
        self.state
            .shortcuts_inhibited(self.state.keyboard.current_focus().as_ref())
    }
}

// The user's decision belongs to the surface, independently of the client's
// inhibitor object. Recreating that object must not undo the decision.
struct UserDisabled(Cell<bool>);

impl State {
    pub(super) fn shortcuts_inhibited(&self, focus: Option<&WlSurface>) -> bool {
        focus
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(surface))
            .is_some_and(|inhibitor| inhibitor.is_active())
    }

    pub(super) fn toggle_shortcut_inhibition(&mut self, focus: &WlSurface) -> bool {
        let Some(inhibitor) = self.seat.keyboard_shortcuts_inhibitor_for_surface(focus) else {
            return false;
        };
        let disabled = inhibitor.is_active();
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
        if disabled {
            inhibitor.inactivate();
        } else {
            inhibitor.activate();
            if self.keyboard.current_focus().as_ref() == Some(inhibitor.wl_surface()) {
                self.key_filter.cancel_press();
            }
        }
        true
    }
}

impl KeyboardShortcutsInhibitHandler for State {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.shortcuts_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        let disabled = with_states(inhibitor.wl_surface(), |states| {
            states
                .data_map
                .get::<UserDisabled>()
                .is_some_and(|disabled| disabled.0.get())
        });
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
