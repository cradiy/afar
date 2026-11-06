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
    delegate_compositor,
    reexports::wayland_server::{
        Client, Display, Resource,
        backend::{ClientData, InitError, ObjectId},
        protocol::wl_surface::WlSurface,
    },
    wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState},
};

/// Owns Wayland connections and live surface identities on the compositor thread.
pub struct WaylandServer {
    display: Display<State>,
    state: State,
}

impl WaylandServer {
    /// Registers the standard compositor v5 and subcompositor v1 globals.
    pub fn new() -> Result<Self, InitError> {
        let display = Display::new()?;
        let state = State {
            compositor: CompositorState::new::<State>(&display.handle()),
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
        self.display.flush_clients()?;
        Ok(dispatched)
    }

    /// Resolves a backend identity, including its client and object generation.
    pub fn surface(&self, id: &ObjectId) -> Option<&WlSurface> {
        self.state.surfaces.get(id)
    }

    pub fn surfaces(&self) -> impl ExactSizeIterator<Item = &WlSurface> {
        self.state.surfaces.values()
    }
}

impl AsFd for WaylandServer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.display.as_fd()
    }
}

struct State {
    compositor: CompositorState,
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

    fn commit(&mut self, _surface: &WlSurface) {}

    fn destroyed(&mut self, surface: &WlSurface) {
        self.surfaces.remove(&surface.id());
    }
}

delegate_compositor!(State);

#[cfg(test)]
mod tests;
