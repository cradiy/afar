use smithay::backend::input::InputTime;

use super::{InputActivity, State, WaylandServer};

impl WaylandServer {
    /// Enables or suspends the owner's complete seat input. Suspension disables
    /// physical and virtual input before releasing held keys/buttons, cancelling
    /// grabs and drag state, and clearing keyboard/pointer focus. Resuming does
    /// not select a client or restore held input. A closed seat cannot resume.
    pub fn set_input_active(&mut self, active: bool) {
        let activity = if active {
            InputActivity::Enabled
        } else {
            InputActivity::Suspended
        };
        if self.state.input_activity == InputActivity::Closed
            || self.state.input_activity == activity
        {
            return;
        }
        self.state.input_activity = activity;
        if !active {
            self.state.cancel_input();
        }
    }

    /// Permanently disables this seat and retires its active input state.
    /// Repeated close and later activation notifications cannot reenable it.
    pub fn close_input(&mut self) {
        if self.state.input_activity == InputActivity::Closed {
            return;
        }
        self.state.input_activity = InputActivity::Closed;
        self.state.cancel_input();
    }
}

impl State {
    fn cancel_input(&mut self) {
        self.cancel_keyboard();
        self.suspend_popup_grab();
        self.cancel_pointer(InputTime::now());
    }
}
