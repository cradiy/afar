use std::{
    cell::Cell,
    fmt, io,
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender},
};

use rustix::{fs::OFlags, io::Errno};
use smithay::{
    backend::session::{
        Event as SeatEvent, Session,
        libseat::{Error as SessionError, LibSeatSession, LibSeatSessionNotifier},
    },
    reexports::calloop::{
        self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory,
        ping::{Ping, PingSource, make_ping},
    },
    utils::DeviceFd,
};

#[derive(Debug)]
pub enum SeatError {
    Session(SessionError),
    Io(io::Error),
    Inactive,
    Closed,
}

impl fmt::Display for SeatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(f, "seat operation failed: {error}"),
            Self::Io(error) => write!(f, "seat device or event source failed: {error}"),
            Self::Inactive => f.write_str("seat is inactive"),
            Self::Closed => f.write_str("seat access is closed"),
        }
    }
}

impl std::error::Error for SeatError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Inactive | Self::Closed => None,
        }
    }
}

/// Device access belongs to the compositor's event loop. Shared graphics FDs
/// can cross threads; their original seat leases return through SeatSource.
#[derive(Debug, Clone)]
pub struct SeatSession {
    session: LibSeatSession,
    releases: Sender<OwnedFd>,
    wake: Ping,
    closed: Rc<Cell<bool>>,
    leases: Rc<Cell<usize>>,
}

/// Keeps the seat connection alive and returns retired devices on its owner
/// thread. Dropping this source closes access for every SeatSession clone.
#[derive(Debug)]
pub struct SeatSource {
    notifier: LibSeatSessionNotifier,
    session: SeatSession,
    releases: Receiver<OwnedFd>,
    wake: PingSource,
}

struct DeviceLease {
    fd: Option<OwnedFd>,
    releases: Sender<OwnedFd>,
    wake: Ping,
}

impl Drop for DeviceLease {
    fn drop(&mut self) {
        // If the receiver is gone, the seat connection has already retired its
        // provider leases. SendError drops the remaining kernel descriptor.
        if self.releases.send(self.fd.take().unwrap()).is_ok() {
            self.wake.ping();
        }
    }
}

impl SeatSession {
    pub fn new() -> Result<(Self, SeatSource), SeatError> {
        let (session, notifier) = LibSeatSession::new().map_err(SeatError::Session)?;
        let (releases, receiver) = mpsc::channel();
        let (wake, wake_source) = make_ping().map_err(SeatError::Io)?;
        let session = Self {
            session,
            releases,
            wake,
            closed: Rc::new(Cell::new(false)),
            leases: Rc::new(Cell::new(0)),
        };
        let source = SeatSource {
            notifier,
            session: session.clone(),
            releases: receiver,
            wake: wake_source,
        };
        Ok((session, source))
    }

    pub fn seat(&self) -> String {
        self.session.seat()
    }

    pub fn is_active(&self) -> bool {
        !self.closed.get() && self.session.is_active()
    }

    /// Dispatch SeatSource until all asynchronous device owners have returned
    /// their leases, or until the provider connection has failed.
    pub fn needs_device_retirement(&self) -> bool {
        !self.closed.get() && self.leases.get() > 0
    }

    pub fn change_vt(&mut self, vt: i32) -> Result<(), SeatError> {
        if self.closed.get() {
            return Err(SeatError::Closed);
        }
        if !self.is_active() {
            return Err(SeatError::Inactive);
        }
        self.session.change_vt(vt).map_err(SeatError::Session)
    }

    /// The source must remain registered until graphics resources have retired.
    /// Cloning DeviceFd preserves its lease; extracting an OwnedFd is disallowed.
    pub fn open_device(&mut self, path: &Path) -> Result<DeviceFd, SeatError> {
        if self.closed.get() {
            return Err(SeatError::Closed);
        }
        if !self.session.is_active() {
            return Err(SeatError::Inactive);
        }
        let fd = self
            .session
            .open(
                path,
                OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
            )
            .map_err(SeatError::Session)?;
        self.leases.set(self.leases.get() + 1);
        log::debug!(
            "Opened seat device {} as fd {}: {} outstanding device leases",
            path.display(),
            fd.as_raw_fd(),
            self.leases.get()
        );
        let lease = DeviceLease {
            fd: Some(fd),
            releases: self.releases.clone(),
            wake: self.wake.clone(),
        };
        let shared = lease
            .fd
            .as_ref()
            .unwrap()
            .try_clone()
            .map_err(SeatError::Io)?;
        Ok(DeviceFd::with_owner(shared, lease))
    }
}

fn close_device(session: &mut SeatSession, fd: OwnedFd) -> Result<(), SeatError> {
    let descriptor = fd.as_raw_fd();
    match session.session.close(fd) {
        // The notifier reports terminal seat loss. Consuming fd still closes
        // the kernel handle when its provider lease has already disappeared.
        Ok(()) | Err(SessionError::SessionLost) => {
            session.leases.set(session.leases.get() - 1);
            log::debug!(
                "Retired seat device fd {descriptor}: {} outstanding device leases",
                session.leases.get()
            );
            Ok(())
        }
        // Hot-unplugged devices (for example USB mice or keyboards) can be
        // evicted from systemd-logind's session table before libinput handles
        // the udev removal and releases its fd, causing ReleaseDevice to fail
        // with EINVAL/ENOENT/ENODEV. Smithay has already removed the device
        // entry and closed the fd, so retire the lease without closing the seat.
        Err(SessionError::FailedToCloseDevice(errno))
            if matches!(errno, Errno::INVAL | Errno::NOENT | Errno::NODEV) =>
        {
            session.leases.set(session.leases.get() - 1);
            log::warn!(
                "Seat device fd {descriptor} was already removed by seat provider ({errno}); \
                 retired lease ({} outstanding device leases)",
                session.leases.get()
            );
            Ok(())
        }
        Err(error) => Err(SeatError::Session(error)),
    }
}

fn close_pending(session: &mut SeatSession, releases: &Receiver<OwnedFd>) -> Result<(), SeatError> {
    while let Ok(fd) = releases.try_recv() {
        close_device(session, fd)?;
    }
    Ok(())
}

impl SeatSource {
    fn fail<F>(&mut self, error: SeatError, callback: &mut F) -> SeatError
    where
        F: FnMut(SeatEvent, &mut SeatSession),
    {
        let active = self.session.is_active();
        self.session.closed.set(true);
        if active {
            callback(SeatEvent::PauseSession, &mut self.session);
        }
        error
    }
}

impl EventSource for SeatSource {
    type Event = SeatEvent;
    type Metadata = SeatSession;
    type Ret = ();
    type Error = SeatError;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, SeatError>
    where
        F: FnMut(SeatEvent, &mut SeatSession),
    {
        if self.session.closed.get() {
            return Err(SeatError::Closed);
        }
        let mut released = false;
        let action = self
            .wake
            .process_events(readiness, token, |(), _| released = true)
            .map_err(|error| SeatError::Io(io::Error::other(error)));
        let action = match action {
            Ok(action) => action,
            Err(error) => return Err(self.fail(error, &mut callback)),
        };
        if released {
            return match close_pending(&mut self.session, &self.releases) {
                Ok(()) => Ok(action),
                Err(error) => Err(self.fail(error, &mut callback)),
            };
        }

        let mut failure = None;
        let result = self.notifier.process_events(readiness, token, |event, _| {
            callback(event, &mut self.session);
            if matches!(event, SeatEvent::PauseSession)
                && let Err(error) = close_pending(&mut self.session, &self.releases)
            {
                failure = Some(error);
            }
        });
        let result = result.map_err(SeatError::Session);
        match failure.map_or(result, Err) {
            Ok(action) => Ok(action),
            Err(error) => Err(self.fail(error, &mut callback)),
        }
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.notifier.register(poll, factory)?;
        if let Err(error) = self.wake.register(poll, factory) {
            self.notifier.unregister(poll)?;
            return Err(error);
        }
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.notifier.reregister(poll, factory)?;
        self.wake.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        let notifier = self.notifier.unregister(poll);
        let wake = self.wake.unregister(poll);
        notifier.and(wake)
    }
}

impl Drop for SeatSource {
    fn drop(&mut self) {
        self.session.closed.set(true);
    }
}

#[cfg(test)]
mod tests;
