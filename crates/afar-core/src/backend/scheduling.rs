#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Availability {
    Active,
    Suspended,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Requested,
    InFlight,
}

/// Admission and redraw coalescing for one output on the compositor thread.
/// A `true` wake result means the owner must request a host redraw. The owner
/// admits rendering with `begin_frame` and pairs it with `complete_frame` only
/// after the frame's resources can be retired. This does not track presentation.
#[derive(Debug)]
pub struct OutputSchedule {
    availability: Availability,
    phase: Phase,
    dirty: bool,
}

impl Default for OutputSchedule {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputSchedule {
    pub(super) fn frame_requested(&self) -> bool {
        self.phase == Phase::Requested
    }

    pub(super) fn is_active(&self) -> bool {
        self.availability == Availability::Active
    }

    pub fn new() -> Self {
        Self {
            availability: Availability::Active,
            phase: Phase::Idle,
            dirty: false,
        }
    }

    /// Coalesces work while a redraw is queued or GPU work remains in flight.
    #[must_use]
    pub fn request_update(&mut self) -> bool {
        if self.availability == Availability::Closed {
            return false;
        }
        self.dirty = true;
        self.wake_if_ready()
    }

    /// Admits a host redraw, including an unsolicited expose. A redraw arriving
    /// during GPU work stays pending instead of admitting a second frame.
    #[must_use]
    pub fn begin_frame(&mut self) -> bool {
        if self.availability != Availability::Active {
            return false;
        }
        if self.phase == Phase::InFlight {
            self.dirty = true;
            return false;
        }
        self.phase = Phase::InFlight;
        self.dirty = false;
        true
    }

    /// Acknowledges retirement even after suspend or close. Dirty work can wake
    /// an active output once; a late completion cannot reopen a closed output.
    #[must_use]
    pub fn complete_frame(&mut self) -> bool {
        assert_eq!(
            self.phase,
            Phase::InFlight,
            "only an in-flight frame can complete"
        );
        self.phase = Phase::Idle;
        self.wake_if_ready()
    }

    pub fn suspend(&mut self) {
        if self.availability == Availability::Closed {
            return;
        }
        self.availability = Availability::Suspended;
        self.dirty = true;
        if self.phase == Phase::Requested {
            self.phase = Phase::Idle;
        }
    }

    /// Resuming requires a repaint. Existing GPU work still owns admission until
    /// completion; repeated resumes of an active output add no work.
    #[must_use]
    pub fn resume(&mut self) -> bool {
        if self.availability == Availability::Closed {
            return false;
        }
        if self.availability == Availability::Suspended {
            self.availability = Availability::Active;
            self.dirty = true;
        }
        self.wake_if_ready()
    }

    /// Stops new work permanently. Keep completion sources alive to retire any
    /// already admitted frame without blocking the running compositor loop.
    pub fn close(&mut self) {
        self.availability = Availability::Closed;
        self.dirty = false;
        if self.phase == Phase::Requested {
            self.phase = Phase::Idle;
        }
    }

    fn wake_if_ready(&mut self) -> bool {
        if self.availability == Availability::Active && self.phase == Phase::Idle && self.dirty {
            self.phase = Phase::Requested;
            true
        } else {
            false
        }
    }
}
