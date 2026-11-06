use std::{
    collections::HashMap,
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

use smithay::{
    backend::renderer::utils::{Buffer, on_commit_buffer_handler, with_renderer_surface_state},
    delegate_dispatch2,
    reexports::wayland_server::{
        Client, Display, Resource,
        backend::{ClientData, InitError, ObjectId},
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        shm::{ShmHandler, ShmState},
    },
};

/// Owns Wayland connections and live surface identities on the compositor thread.
pub struct WaylandServer {
    display: Display<State>,
    state: State,
}

impl WaylandServer {
    /// Registers compositor v5, subcompositor v1, and SHM v2 with the two required formats.
    pub fn new() -> Result<Self, InitError> {
        let display = Display::new()?;
        let state = State {
            compositor: CompositorState::new::<State>(&display.handle()),
            shm: ShmState::new::<State>(&display.handle(), []),
            surfaces: HashMap::new(),
        };
        Ok(Self { display, state })
    }

    /// Takes ownership of an already accepted client connection.
    pub fn insert_client(&mut self, stream: UnixStream) -> io::Result<Client> {
        self.display
            .handle()
            .insert_client(stream, Arc::new(ClientState::default()))
    }

    /// Dispatches readable requests and disconnects, then flushes outgoing events.
    pub fn dispatch(&mut self) -> io::Result<usize> {
        let dispatched = self.display.dispatch_clients(&mut self.state)?;
        self.flush()?;
        Ok(dispatched)
    }

    /// Flushes events queued by buffer releases outside request dispatch.
    pub fn flush(&mut self) -> io::Result<()> {
        self.display.flush_clients()
    }

    /// Resolves a backend identity, including its client and object generation.
    pub fn surface(&self, id: &ObjectId) -> Option<&WlSurface> {
        self.state.surfaces.get(id)
    }

    pub fn surfaces(&self) -> impl ExactSizeIterator<Item = &WlSurface> {
        self.state.surfaces.values()
    }

    /// Holds the current committed buffer until the caller finishes using it.
    ///
    /// The hold survives content replacement and surface destruction. The last
    /// holder releases the buffer; pending and synchronized cached attachments
    /// are not exposed before they take effect. This does not copy pixel data.
    pub fn surface_buffer(&self, id: &ObjectId) -> Option<Buffer> {
        with_renderer_surface_state(self.surface(id)?, |state| state.buffer().cloned()).flatten()
    }
}

impl AsFd for WaylandServer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.display.as_fd()
    }
}

struct State {
    compositor: CompositorState,
    shm: ShmState,
    surfaces: HashMap<ObjectId, WlSurface>,
}

#[derive(Default)]
struct ClientState {
    compositor: CompositorClientState,
}

impl ClientData for ClientState {}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("all clients are inserted with ClientState")
            .compositor
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        self.surfaces.insert(surface.id(), surface.clone());
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.surfaces.remove(&surface.id());
    }
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

delegate_dispatch2!(State);

#[cfg(test)]
mod tests;
