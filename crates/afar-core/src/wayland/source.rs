use std::{
    fs, io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::FileTypeExt, net::UnixStream},
    },
    path::{Path, PathBuf},
};

use rustix::fs::{FlockOperation, flock};
use smithay::reexports::{
    calloop::{
        self, EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
        generic::Generic,
    },
    wayland_server::{BindError, ListeningSocket},
};

use super::WaylandServer;

/// Coalesced work from one dispatch. Output updates reflect effective commits
/// and removal, rather than the number of protocol requests received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaylandEvent {
    pub requests: usize,
    pub output_update: bool,
    /// Mapping, removal, output bounds, focus loss, validated activation and
    /// completed interactions require the owner's placement/focus policy to reconsider desktop state.
    /// Ordinary pixel commits, cursor changes and pointer motion do not.
    pub placement_update: bool,
    pub xwayland_update: bool,
}

/// Owns a Wayland server registered with the compositor's Calloop event loop.
/// Request dispatch and callbacks run on that loop's thread. Outgoing events
/// are flushed after callbacks and before sleeping, without periodic polling.
pub struct WaylandSource {
    readiness: Generic<OwnedFd>,
    server: WaylandServer,
    output_token: Option<Token>,
}

impl WaylandSource {
    pub fn new(server: WaylandServer) -> io::Result<Self> {
        // Owning the poll descriptor separately lets Generic manage registration
        // without unsafe mutable access to its registered I/O object.
        let fd = server.as_fd().try_clone_to_owned()?;
        Ok(Self {
            readiness: Generic::new(fd, Interest::READ, Mode::Level),
            server,
            output_token: None,
        })
    }

    /// Binds an explicit absolute endpoint without changing the process environment.
    /// Existing paths are rejected, including stale sockets; they are never reclaimed.
    /// The server owns the listener and removes its socket and lock on shutdown.
    pub fn bind_absolute(server: WaylandServer, path: PathBuf) -> Result<Self, BindError> {
        if !path.is_absolute() {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Wayland socket path must be absolute",
            )));
        }
        if !server.accepting_clients {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::NotConnected,
                "Wayland server has shut down",
            )));
        }
        // ListeningSocket reclaims existing paths under its lock. Do not let
        // that recovery policy unlink a file or another compositor's endpoint.
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err(BindError::AlreadyInUse),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(BindError::Io(error)),
        }
        let mut source = Self::new(server).map_err(BindError::Io)?;
        source.server.listener = Some(Generic::new(
            ListeningSocket::bind_absolute(path)?,
            Interest::READ,
            Mode::Level,
        ));
        Ok(source)
    }

    /// Binds an automatic `{directory}/{prefix}-{n}` endpoint for `n` in `0..=32`,
    /// reclaiming only stale sockets while preserving live listeners and other files.
    pub fn bind_auto(
        server: WaylandServer,
        directory: &Path,
        prefix: &str,
    ) -> Result<(Self, PathBuf), BindError> {
        if !directory.is_absolute() {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Wayland socket directory must be absolute",
            )));
        }
        if prefix.is_empty() || prefix.contains('/') || prefix.contains('\0') {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Wayland socket prefix must be a single path segment",
            )));
        }
        if !server.accepting_clients {
            return Err(BindError::Io(io::Error::new(
                io::ErrorKind::NotConnected,
                "Wayland server has shut down",
            )));
        }
        for index in 0..=32usize {
            let path = directory.join(format!("{prefix}-{index}"));
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    if !metadata.file_type().is_socket() || !is_stale_unix_socket(&path) {
                        continue;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(BindError::Io(error)),
            }
            match ListeningSocket::bind_absolute(path.clone()) {
                Ok(listener) => {
                    let mut source = Self::new(server).map_err(BindError::Io)?;
                    source.server.listener = Some(Generic::new(
                        listener,
                        Interest::READ,
                        Mode::Level,
                    ));
                    return Ok((source, path));
                }
                Err(BindError::AlreadyInUse) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(BindError::AlreadyInUse)
    }

    pub fn server(&self) -> &WaylandServer {
        &self.server
    }

    /// Mutates server state. Keep the same server instance while this source owns
    /// its poll descriptor; replacing the instance requires a new source.
    pub fn server_mut(&mut self) -> &mut WaylandServer {
        &mut self.server
    }
}

impl EventSource for WaylandSource {
    /// Disconnects and updates during flush may have zero requests.
    type Event = WaylandEvent;
    /// Mutable access to the owned server; keep its identity while registered.
    type Metadata = WaylandServer;
    type Ret = io::Result<PostAction>;
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        if self.output_token == Some(token) {
            let output_update = self.server.take_output_update();
            let placement_update = self.server.take_placement_update();
            let xwayland_update = std::mem::take(&mut self.server.xwayland.update);
            if !output_update && !placement_update && !xwayland_update {
                return Ok(PostAction::Continue);
            }
            let action = callback(
                WaylandEvent {
                    requests: 0,
                    output_update,
                    placement_update,
                    xwayland_update,
                },
                &mut self.server,
            )?;
            self.server.flush()?;
            return Ok(action);
        }
        let mut connection = None;
        if let Some(listener) = &mut self.server.listener {
            listener.process_events(readiness, token, |_, socket| {
                // Accept one client per readiness event so connection bursts
                // cannot starve existing clients or other compositor sources.
                connection = socket.accept()?;
                Ok(PostAction::Continue)
            })?;
        }
        if let Some(connection) = connection {
            self.server.insert_client(connection)?;
        }
        let server = &mut self.server;
        self.readiness.process_events(readiness, token, |_, _| {
            server.accept_security_context_clients()?;
            server.accept_agent_space_clients()?;
            let dispatched = server.display.dispatch_clients(&mut server.state)?;
            server.drive_xwayland()?;
            server.resolve_acquires()?;
            server.resolve_timed_commits()?;
            server.resolve_fifos();
            let event = WaylandEvent {
                requests: dispatched,
                output_update: server.take_output_update(),
                placement_update: server.take_placement_update(),
                xwayland_update: std::mem::take(&mut server.xwayland.update),
            };
            let action = callback(event, server)?;
            server.flush()?;
            Ok(action)
        })
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.output_token = Some(factory.token());
        self.readiness.register(poll, factory)?;
        if let Some(listener) = &mut self.server.listener
            && let Err(error) = listener.register(poll, factory)
        {
            self.readiness.unregister(poll)?;
            return Err(error);
        }
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.output_token = Some(factory.token());
        self.readiness.reregister(poll, factory)?;
        if let Some(listener) = &mut self.server.listener {
            listener.reregister(poll, factory)?;
        }
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.readiness.unregister(poll)?;
        if let Some(listener) = &mut self.server.listener {
            listener.unregister(poll)?;
        }
        self.output_token = None;
        Ok(())
    }

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        self.server.flush()?;
        // Flush or another source can retire surfaces without incoming requests.
        // Deliver their update through Calloop before it blocks on socket I/O.
        Ok((self.server.state.output_update
            || self.server.state.placement_update
            || self.server.xwayland.update)
            .then(|| {
                (
                    Readiness::EMPTY,
                    self.output_token
                        .expect("registered Wayland source has an output token"),
                )
            }))
    }
}

fn is_stale_unix_socket(path: &Path) -> bool {
    let lock_path = path.with_extension("lock");
    if let Ok(lock_file) = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        && flock(&lock_file, FlockOperation::NonBlockingLockExclusive)
            == Err(rustix::io::Errno::WOULDBLOCK)
    {
        return false;
    }
    matches!(
        UnixStream::connect(path),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused
    )
}
