use std::{io, os::fd::OwnedFd, time::Duration};

use rustix::time::{
    ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime,
    timerfd_create, timerfd_settime,
};
use smithay::{
    reexports::wayland_server::{Client, DisplayHandle, Weak},
    wayland::{
        commit_timing::{CommitTimerStateUserData, CommitTimingManagerState},
        compositor::{Barrier, add_blocker, with_states},
    },
};

use super::{Resource, State, WaylandServer, WlSurface};

const MAX_WAITS: usize = 128;
const MAX_CLIENT_WAITS: usize = 64;

pub(super) struct Timing {
    pub timer: OwnedFd,
    protocol: Option<CommitTimingManagerState>,
    waits: Vec<Wait>,
    retired: Vec<Wait>,
    armed: Option<Duration>,
}

struct Wait {
    surface: Weak<WlSurface>,
    client: Client,
    deadline: Duration,
    barrier: Barrier,
}

fn now() -> Duration {
    let time = clock_gettime(ClockId::Monotonic);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

impl Timing {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            timer: timerfd_create(
                TimerfdClockId::Monotonic,
                TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
            )?,
            protocol: None,
            waits: Vec::new(),
            retired: Vec::new(),
            armed: None,
        })
    }

    pub fn enable(&mut self, display: &DisplayHandle) {
        self.protocol = Some(CommitTimingManagerState::unmanaged::<State>(display));
    }

    pub fn retire_surface(&mut self, surface: &WlSurface) {
        self.retired.extend(
            self.waits
                .extract_if(.., |wait| wait.surface == surface.downgrade()),
        );
    }

    fn arm(&mut self) -> io::Result<()> {
        let next = self.waits.iter().map(|wait| wait.deadline).min();
        if self.armed == next {
            return Ok(());
        }
        // Wire timestamps have unsigned 64-bit seconds. Preserve their ordering;
        // a deadline beyond timerfd's signed range remains in the distant future.
        let time = next.map_or(Timespec::default(), |deadline| Timespec {
            tv_sec: deadline.as_secs().min(i64::MAX as u64) as i64,
            tv_nsec: deadline.subsec_nanos().into(),
        });
        timerfd_settime(
            &self.timer,
            TimerfdTimerFlags::ABSTIME,
            &Itimerspec {
                it_interval: Timespec::default(),
                it_value: time,
            },
        )
        .map_err(|error| io::Error::other(format!("cannot arm surface commit timer: {error}")))?;
        self.armed = next;
        Ok(())
    }
}

impl WaylandServer {
    pub(super) fn resolve_timed_commits(&mut self) -> io::Result<()> {
        if self.state.commit_timing.waits.is_empty() && self.state.commit_timing.retired.is_empty()
        {
            return self.state.commit_timing.arm();
        }
        let time = now();
        let timing = &mut self.state.commit_timing;
        let mut ready = std::mem::take(&mut timing.retired);
        ready.extend(timing.waits.extract_if(.., |wait| wait.deadline <= time));
        let mut clients = std::collections::HashMap::new();
        for wait in ready {
            wait.barrier.signal();
            clients.insert(wait.client.id(), wait.client);
        }
        for client in clients.into_values() {
            super::xwayland::compositor_state(&client)
                .blocker_cleared(&mut self.state, &self.display.handle());
        }
        self.state.commit_timing.arm()
    }
}

pub(super) fn block_timestamp(state: &mut State, display: &DisplayHandle, surface: &WlSurface) {
    let timestamp = with_states(surface, |states| {
        states
            .data_map
            .get::<CommitTimerStateUserData>()
            .and_then(|timer| timer.borrow_mut().timestamp.take())
    });
    let Some(timestamp) = timestamp else {
        return;
    };
    let deadline = Duration::from(timestamp);
    if deadline <= now() {
        return;
    }
    let client = surface.client().unwrap();
    let timing = &mut state.commit_timing;
    if timing.waits.len() + timing.retired.len() >= MAX_WAITS
        || timing
            .waits
            .iter()
            .chain(&timing.retired)
            .filter(|wait| wait.client == client)
            .count()
            >= MAX_CLIENT_WAITS
    {
        super::post_no_memory(
            display,
            client.id(),
            "surface commit timer queue is full".into(),
        );
        return;
    }
    let barrier = Barrier::new(false);
    add_blocker(surface, barrier.clone());
    timing.waits.push(Wait {
        surface: surface.downgrade(),
        client,
        deadline,
        barrier,
    });
}
