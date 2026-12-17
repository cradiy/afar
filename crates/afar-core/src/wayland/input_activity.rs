use std::time::Instant;

use smithay::{backend::input::InputTime, utils::Serial};

use super::{InputActivity, ObjectId, Resource, State, WaylandServer, WlSurface};

/// A delivered press and the latest release in the same surface focus. Popup
/// admission consumes both; window move/resize still requires the press serial.
pub(super) struct Trigger {
    pub serial: Serial,
    pub release: Option<Serial>,
    pub surface: ObjectId,
}

impl Trigger {
    pub fn matches(&self, serial: Serial) -> bool {
        self.serial == serial || self.release == Some(serial)
    }
}

struct DeliveredInput {
    serial: Serial,
    surface: ObjectId,
    when: Instant,
}

/// Latest delivered keyboard/pointer/touch press and release. Client focus changes
/// retire authority; same-client popup transitions retain it. Timestamps keep
/// repeated token requests from renewing an old input event.
#[derive(Default)]
pub(super) struct InputSerials([Option<DeliveredInput>; 8]);

impl InputSerials {
    pub fn clear(&mut self) {
        self.0 = Default::default();
    }

    pub fn record(&mut self, index: usize, serial: Serial, surface: ObjectId) {
        self.0[index] = Some(DeliveredInput {
            serial,
            surface,
            when: Instant::now(),
        });
    }

    pub fn focus(&mut self, surface: Option<&WlSurface>) {
        for record in &mut self.0 {
            if record.as_ref().is_some_and(|old| {
                surface.is_none_or(|surface| !surface.id().same_client_as(&old.surface))
            }) {
                *record = None;
            }
        }
    }

    pub fn delivered(&self, serial: Serial, surface: &ObjectId) -> Option<Instant> {
        self.0.iter().flatten().find_map(|record| {
            (record.serial == serial && surface.same_client_as(&record.surface))
                .then_some(record.when)
        })
    }

    pub fn pointer_or_touch(&self, serial: Serial) -> Option<(&ObjectId, Instant)> {
        self.0[2..6]
            .iter()
            .flatten()
            .find(|record| record.serial == serial)
            .map(|record| (&record.surface, record.when))
    }
}

impl WaylandServer {
    /// Whether the owner seat currently accepts physical input.
    pub fn input_active(&self) -> bool {
        self.state.input_activity == InputActivity::Enabled
    }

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
            for output in self.state.outputs.iter_mut() {
                output.invalidate_frames();
            }
            self.state.invalidate_lock_frames();
            self.state.suspend_gamma();
            self.state.idle.clear_visibility();
            self.state.cancel_input();
        } else {
            self.state.resume_gamma();
        }
    }

    /// Permanently disables this seat and retires its active input state.
    /// Repeated close and later activation notifications cannot reenable it.
    pub fn close_input(&mut self) {
        if self.state.input_activity == InputActivity::Closed {
            return;
        }
        self.state.input_activity = InputActivity::Closed;
        self.state.suspend_gamma();
        self.state.idle.clear_visibility();
        self.state.cancel_input();
    }
}

impl State {
    pub(super) fn cancel_input(&mut self) {
        self.cancel_screenshot();
        self.output_update |= self.snap_overlay.clear();
        self.activation.clear();
        self.input_serials.clear();
        self.cancel_window_interaction(InputTime::now());
        self.deactivate_text_input_v1(true);
        self.cancel_keyboard();
        self.cancel_touch();
        self.cancel_tablets();
        self.suspend_popup_grab();
        self.clear_focus_grab(false);
        self.cancel_transient_seats_input();
        self.cancel_pointer(InputTime::now());
        self.finish_motion();
        self.refresh_window_suspensions();
    }
}
