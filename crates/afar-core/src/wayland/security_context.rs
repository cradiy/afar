use std::{
    cell::Cell,
    collections::HashSet,
    io,
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use smithay::{
    reexports::{
        calloop::{self, EventLoop, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        wayland_server::{DisplayHandle, backend::ClientId},
    },
    wayland::security_context::{
        SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
        SecurityContextState,
    },
};

use super::{ClientState, ObjectId, Resource, State, WaylandServer};
use smithay::reexports::wayland_protocols::wp::security_context::v1::server::wp_security_context_v1::WpSecurityContextV1;

const MAX_LISTENERS: usize = 64;
type Connections = Vec<(UnixStream, Arc<SecurityContext>)>;

pub(super) struct Contexts {
    _manager: SecurityContextState,
    display: DisplayHandle,
    loop_: Option<EventLoop<'static, Connections>>,
    count: Rc<Cell<usize>>,
    pending: HashSet<ObjectId>,
}

impl Contexts {
    pub(super) fn new(display: &DisplayHandle) -> io::Result<Self> {
        Ok(Self {
            _manager: SecurityContextState::new::<State, _>(display, ClientState::is_unrestricted),
            display: display.clone(),
            loop_: Some(EventLoop::try_new()?),
            count: Rc::new(Cell::new(0)),
            pending: HashSet::new(),
        })
    }
    fn reject(&self, owner: ClientId, message: String) {
        super::post_no_memory(&self.display, owner, message);
    }
    pub(super) fn stop(&mut self, transport: &super::transport::Transport) -> io::Result<()> {
        if let Some(loop_) = self.loop_.take() {
            transport.unwatch(loop_.as_fd())?;
        }
        Ok(())
    }
}
impl AsFd for Contexts {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.loop_
            .as_ref()
            .expect("security context listener loop is active")
            .as_fd()
    }
}

struct Listener {
    source: SecurityContextListenerSource,
    count: Rc<Cell<usize>>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.count.set(self.count.get() - 1);
    }
}
impl EventSource for Listener {
    type Event = UnixStream;
    type Metadata = ();
    type Ret = ();
    type Error = io::Error;
    fn process_events<F: FnMut(UnixStream, &mut ())>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: F,
    ) -> io::Result<PostAction> {
        match self.source.process_events(readiness, token, callback) {
            Ok(action) => Ok(action),
            Err(error) => {
                log::warn!("Security context listener stopped: {error}");
                Ok(PostAction::Remove)
            }
        }
    }
    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.source.register(poll, factory)
    }
    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.source.reregister(poll, factory)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source.unregister(poll)
    }
}

impl SecurityContextHandler for State {
    fn context_pending(&mut self, resource: &WpSecurityContextV1) {
        let contexts = &mut self.security_context;
        if contexts.pending.len() == MAX_LISTENERS {
            contexts.reject(
                resource.client().unwrap().id(),
                "Pending security context capacity exceeded".into(),
            );
        } else {
            contexts.pending.insert(resource.id());
        }
    }
    fn context_destroyed(&mut self, resource: &WpSecurityContextV1) {
        self.security_context.pending.remove(&resource.id());
    }

    fn context_created(
        &mut self,
        resource: &WpSecurityContextV1,
        source: SecurityContextListenerSource,
        context: SecurityContext,
    ) {
        let contexts = &mut self.security_context;
        assert!(contexts.pending.remove(&resource.id()));
        if contexts.count.get() == MAX_LISTENERS {
            contexts.reject(
                context.creator_client_id,
                "Security context listener capacity exceeded".into(),
            );
            return;
        }
        contexts.count.set(contexts.count.get() + 1);
        let listener = Listener {
            source,
            count: contexts.count.clone(),
        };
        let context = Arc::new(context);
        let owner = context.creator_client_id.clone();
        if let Err(error) = contexts
            .loop_
            .as_ref()
            .expect("context creation precedes shutdown")
            .handle()
            .insert_source(listener, move |stream, _, arrivals| {
                arrivals.push((stream, context.clone()));
            })
        {
            contexts.reject(
                owner,
                format!("Cannot register security context listener: {}", error.error),
            );
        }
    }
}

impl WaylandServer {
    pub(super) fn accept_security_context_clients(&mut self) -> io::Result<()> {
        if self.state.security_context.count.get() == 0 {
            return Ok(());
        }
        let mut arrivals = Vec::new();
        self.state
            .security_context
            .loop_
            .as_mut()
            .expect("listeners belong to the active loop")
            .dispatch(Duration::ZERO, &mut arrivals)
            .map_err(io::Error::other)?;
        for (stream, context) in arrivals {
            if let Err(error) = self.insert_client_in_context(stream, Some(context)) {
                log::warn!("Cannot accept sandboxed Wayland connection: {error}");
            }
        }
        Ok(())
    }
}
