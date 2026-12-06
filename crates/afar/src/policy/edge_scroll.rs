use std::{
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    time::{Duration, Instant},
};

use afar_core::wayland::SpaceId;
use rustix::{
    io::read,
    time::{
        Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
        timerfd_settime,
    },
};
use smithay::utils::Serial;

const DWELL: Duration = Duration::from_millis(150);
const INTERVAL: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EdgeKey {
    Move(Serial),
    Drag(u64, SpaceId),
}

pub(super) struct EdgeScroll {
    timer: OwnedFd,
    active: Option<Tick>,
}

struct Tick {
    key: EdgeKey,
    velocity: f64,
    last: Option<Instant>,
    remainder: f64,
}

impl EdgeScroll {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            timer: timerfd_create(
                TimerfdClockId::Monotonic,
                TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
            )?,
            active: None,
        })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.timer.as_fd()
    }

    fn arm(&self, delay: Duration) -> io::Result<()> {
        timerfd_settime(
            &self.timer,
            TimerfdTimerFlags::empty(),
            &Itimerspec {
                it_interval: Timespec::default(),
                it_value: Timespec::try_from(delay).unwrap(),
            },
        )?;
        Ok(())
    }

    pub fn step(&mut self, next: Option<(EdgeKey, f64)>) -> io::Result<Option<i32>> {
        let Some((key, velocity)) = next else {
            if self.active.take().is_some() {
                self.arm(Duration::ZERO)?;
                self.drain()?;
            }
            return Ok(None);
        };
        if self
            .active
            .as_ref()
            .is_none_or(|tick| tick.key != key || tick.velocity.signum() != velocity.signum())
        {
            self.arm(Duration::ZERO)?;
            self.drain()?;
            self.active = Some(Tick {
                key,
                velocity,
                last: None,
                remainder: 0.,
            });
            self.arm(DWELL)?;
            return Ok(None);
        }
        self.active.as_mut().unwrap().velocity = velocity;
        if !self.drain()? {
            return Ok(None);
        }
        let now = Instant::now();
        let tick = self.active.as_mut().unwrap();
        // One bounded advance per wake; a stalled loop never replays a backlog.
        let elapsed = tick
            .last
            .map_or(INTERVAL, |last| now.duration_since(last).min(INTERVAL * 2));
        tick.last = Some(now);
        let distance = velocity * elapsed.as_secs_f64() + tick.remainder;
        let pixels = distance.trunc() as i32;
        tick.remainder = distance - f64::from(pixels);
        self.arm(INTERVAL)?;
        Ok(Some(pixels))
    }

    fn drain(&self) -> io::Result<bool> {
        match read(&self.timer, &mut [0u8; 8]) {
            Ok(_) => Ok(true),
            Err(rustix::io::Errno::AGAIN) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}
