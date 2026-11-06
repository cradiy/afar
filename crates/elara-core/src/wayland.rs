use std::{
    collections::HashMap,
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex},
};

use smithay::{
    backend::renderer::{
        ImportAll, Renderer,
        element::{Kind, surface::WaylandSurfaceRenderElement},
        utils::{
            Buffer, DamageSnapshot, SurfaceView, on_commit_buffer_handler,
            with_renderer_surface_state,
        },
    },
    delegate_dispatch2,
    reexports::wayland_server::{
        Client, Display, Resource,
        backend::{ClientData, ClientId, DisconnectReason, InitError, ObjectId},
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    utils::{Buffer as BufferCoord, Physical, Point, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState, with_states},
        shm::{ShmHandler, ShmState},
    },
};

/// A coherent metadata snapshot that holds its committed buffer for a consumer.
/// Pixel storage remains shared; this does not copy the image.
#[derive(Debug, Clone)]
pub struct SurfaceContent {
    pub buffer: Buffer,
    pub view: SurfaceView,
    pub buffer_scale: i32,
    pub buffer_transform: Transform,
    /// Buffer-coordinate history, independent of geometry changes. A history miss
    /// requires full damage; its counter is not a general surface revision.
    pub damage: DamageSnapshot<i32, BufferCoord>,
}

/// Owns Wayland connections and live surface identities on the compositor thread.
pub struct WaylandServer {
    display: Display<State>,
    state: State,
    disconnected_client: Arc<Mutex<Option<ClientId>>>,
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
        Ok(Self {
            display,
            state,
            disconnected_client: Arc::new(Mutex::new(None)),
        })
    }

    /// Takes ownership of an already accepted client connection.
    pub fn insert_client(&mut self, stream: UnixStream) -> io::Result<Client> {
        self.display.handle().insert_client(
            stream,
            Arc::new(ClientState {
                compositor: CompositorClientState::default(),
                disconnected_client: self.disconnected_client.clone(),
            }),
        )
    }

    /// Dispatches readable requests and disconnects, then flushes outgoing events.
    pub fn dispatch(&mut self) -> io::Result<usize> {
        let dispatched = self.display.dispatch_clients(&mut self.state)?;
        self.flush()?;
        Ok(dispatched)
    }

    /// Flushes outgoing events and retires clients disconnected outside dispatch.
    pub fn flush(&mut self) -> io::Result<()> {
        self.display.flush_clients()?;
        let disconnected = self.disconnected_client.lock().unwrap().take();
        if let Some(id) = disconnected {
            // Single-client dispatch drains all backend destructors even when no
            // socket is readable. A killed client returns BrokenPipe; an already
            // retired identity returns InvalidInput. Both complete that cleanup.
            match self
                .display
                .backend()
                .dispatch_single_client(&mut self.state, id)
            {
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::InvalidInput
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Resolves a backend identity, including its client and object generation.
    pub fn surface(&self, id: &ObjectId) -> Option<&WlSurface> {
        self.state.surfaces.get(id)
    }

    pub fn surfaces(&self) -> impl ExactSizeIterator<Item = &WlSurface> {
        self.state.surfaces.values()
    }

    /// Reads effective content and geometry together, holding the buffer for use.
    ///
    /// The hold survives content replacement and surface destruction. The last
    /// holder releases the buffer; pending and synchronized cached attachments
    /// are not exposed before they take effect. This does not copy pixel data.
    pub fn surface_content(&self, id: &ObjectId) -> Option<SurfaceContent> {
        with_renderer_surface_state(self.surface(id)?, |state| {
            Some(SurfaceContent {
                buffer: state.buffer()?.clone(),
                view: state.view().expect("committed buffers have a surface view"),
                buffer_scale: state.buffer_scale(),
                buffer_transform: state.buffer_transform(),
                damage: state.damage(),
            })
        })
        .flatten()
    }

    /// Imports effective content for rendering, retaining its buffer until the
    /// element is dropped. The location is in output-physical coordinates.
    /// Import failure is returned to the caller; this does not signal presentation.
    pub fn surface_render_element<R>(
        &self,
        id: &ObjectId,
        renderer: &mut R,
        location: Point<f64, Physical>,
    ) -> Result<Option<WaylandSurfaceRenderElement<R>>, R::Error>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        let Some(surface) = self.surface(id) else {
            return Ok(None);
        };
        with_states(surface, |states| {
            WaylandSurfaceRenderElement::from_surface(
                renderer,
                surface,
                states,
                location,
                1.0,
                Kind::Unspecified,
            )
        })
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

struct ClientState {
    compositor: CompositorClientState,
    disconnected_client: Arc<Mutex<Option<ClientId>>>,
}

impl ClientData for ClientState {
    fn disconnected(&self, id: ClientId, _reason: DisconnectReason) {
        // One notification is sufficient: dispatch drains all retired clients.
        self.disconnected_client.lock().unwrap().get_or_insert(id);
    }
}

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
