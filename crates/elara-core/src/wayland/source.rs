use std::{
    io,
    os::fd::{AsFd, OwnedFd},
};

use smithay::reexports::calloop::{
    self, EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
    generic::Generic,
};

use super::WaylandServer;

/// Owns a Wayland server registered with the compositor's Calloop event loop.
/// Request dispatch and callbacks run on that loop's thread. Outgoing events
/// are flushed after callbacks and before sleeping, without periodic polling.
pub struct WaylandSource {
    readiness: Generic<OwnedFd>,
    server: WaylandServer,
}

impl WaylandSource {
    pub fn new(server: WaylandServer) -> io::Result<Self> {
        // Owning the poll descriptor separately lets Generic manage registration
        // without unsafe mutable access to its registered I/O object.
        let fd = server.as_fd().try_clone_to_owned()?;
        Ok(Self {
            readiness: Generic::new(fd, Interest::READ, Mode::Level),
            server,
        })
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
    /// Number of dispatched requests. Disconnects may generate an event with zero requests.
    type Event = usize;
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
        let server = &mut self.server;
        self.readiness.process_events(readiness, token, |_, _| {
            let dispatched = server.display.dispatch_clients(&mut server.state)?;
            let action = callback(dispatched, server)?;
            server.flush()?;
            Ok(action)
        })
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.readiness.register(poll, factory)
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.readiness.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.readiness.unregister(poll)
    }

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        self.server.flush()?;
        Ok(None)
    }
}
