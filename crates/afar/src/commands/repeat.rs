use std::{
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    time::Duration,
};

use afar_core::wayland::{KeyboardPress, WindowMode};
use rustix::{
    io::read,
    time::{
        Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
        timerfd_settime,
    },
};

use super::{Invocation, Shortcut, WaylandServer};

const DELAY: Duration = Duration::from_millis(600);
const INTERVAL: Duration = Duration::from_millis(40);

pub(super) struct Repeat {
    timer: OwnedFd,
    active: Option<Active>,
}

struct Active {
    press: KeyboardPress,
    invocation: Invocation,
}

impl Active {
    fn valid(&self, server: &WaylandServer) -> bool {
        if let Invocation::Switch { origin, .. } = &self.invocation {
            return server.keyboard_shortcut_held(self.press)
                && server.input_active()
                && !server.session_locked()
                && !server.pointer_grabbed()
                && !server.touch_grabbed()
                && server.keyboard_focus() == origin.as_ref();
        }
        let Invocation::Window {
            operation, target, ..
        } = &self.invocation
        else {
            unreachable!()
        };
        server.keyboard_shortcut_held(self.press)
            && server.keyboard_focus() == Some(target)
            && (matches!(operation, Shortcut::KeyboardStep(_))
                || !server.keyboard_shortcuts_inhibited())
            && !server.pointer_grabbed()
            && !server.touch_grabbed()
            && if matches!(operation, Shortcut::KeyboardStep(_)) {
                server
                    .keyboard_window_interaction()
                    .is_some_and(|(id, _)| id == target)
            } else {
                !server.window_interacting()
            }
            && server.output_work_area().is_some()
            && server.window(target).is_some_and(|window| {
                window.is_mapped()
                    && window.location().is_some()
                    && !window.is_minimized()
                    && (matches!(operation, Shortcut::KeyboardStep(_))
                        || (window.mode() == WindowMode::Normal
                            && (window.tiled_geometry().is_none()
                                || matches!(operation, Shortcut::Resize(_)))
                            && !window.is_changing_mode()))
                    && (!matches!(operation, Shortcut::Move(_)) || !window.is_resizing())
            })
    }
}

impl Repeat {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            timer: timerfd_create(
                TimerfdClockId::Monotonic,
                TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
            )?,
            active: None,
        })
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

    pub fn start(&mut self, server: &WaylandServer, invocation: &Invocation) -> io::Result<()> {
        let next = match invocation {
            Invocation::Window {
                operation: Shortcut::Move(_) | Shortcut::Resize(_) | Shortcut::KeyboardStep(_),
                key,
                ..
            } => server
                .keyboard_shortcut_press(*key)
                .map(|press| Active {
                    press,
                    invocation: invocation.clone(),
                })
                .filter(|active| active.valid(server)),
            Invocation::Switch { key: Some(key), .. } => server
                .keyboard_shortcut_press(*key)
                .map(|press| Active {
                    press,
                    invocation: invocation.clone(),
                })
                .filter(|active| active.valid(server)),
            _ => None,
        };
        if next.is_some() || self.active.is_some() {
            self.arm(if next.is_some() {
                DELAY
            } else {
                Duration::ZERO
            })?;
        }
        self.active = next;
        Ok(())
    }

    pub fn reset(&mut self) -> io::Result<()> {
        self.arm(Duration::ZERO)?;
        self.active = None;
        match read(&self.timer, &mut [0u8; 8]) {
            Ok(_) | Err(rustix::io::Errno::AGAIN) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn poll(
        &mut self,
        server: &WaylandServer,
        steps: crate::config::Steps,
    ) -> io::Result<Option<Invocation>> {
        let Some(active) = &self.active else {
            return Ok(None);
        };
        if !active.valid(server) {
            self.arm(Duration::ZERO)?;
            self.active = None;
            return Ok(None);
        }
        match read(&self.timer, &mut [0u8; 8]) {
            Ok(_) => {
                // One command per wake: a busy event loop never replays a backlog.
                self.arm(INTERVAL)?;
                let mut invocation = active.invocation.clone();
                if let Invocation::Window {
                    operation: Shortcut::KeyboardStep(delta),
                    ..
                } = &mut invocation
                {
                    let step = steps.size(&server.physical_keyboard_modifiers());
                    *delta = (delta.x.signum() * step, delta.y.signum() * step).into();
                }
                Ok(Some(invocation))
            }
            Err(rustix::io::Errno::AGAIN) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

impl AsFd for Repeat {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.timer.as_fd()
    }
}
