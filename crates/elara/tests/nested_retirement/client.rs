use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
};

use elara_core::wayland::WaylandServer;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};

#[derive(Default)]
struct Probe {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    done: bool,
    releases: usize,
    frames: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 6, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 2, qh, ())),
                _ => (),
            }
        }
    }
}
impl Dispatch<wl_callback::WlCallback, bool> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        frame: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *frame {
            state.frames += 1;
        } else {
            state.done = true;
        }
    }
}
impl Dispatch<wl_buffer::WlBuffer, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.releases += 1;
    }
}
delegate_noop!(Probe: ignore wl_compositor::WlCompositor);
delegate_noop!(Probe: ignore wl_shm::WlShm);
delegate_noop!(Probe: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Probe: ignore wl_surface::WlSurface);

pub(super) struct Client {
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
    surface: Option<wl_surface::WlSurface>,
    _buffer: Option<wl_buffer::WlBuffer>,
}

impl Client {
    pub(super) fn new(server: &mut WaylandServer) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        server.insert_client(server_socket).unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            connection,
            queue,
            probe: Probe::default(),
            surface: None,
            _buffer: None,
        };
        client.sync(server);
        client.sync(server);
        let qh = client.queue.handle();
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let mut file = File::from(memfd_create("nested-retirement", MemfdFlags::CLOEXEC).unwrap());
        let pixels: Vec<_> = std::iter::repeat_n(0xff2080c0u32.to_ne_bytes(), 64 * 64)
            .flatten()
            .collect();
        file.write_all(&pixels).unwrap();
        let pool = client.probe.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &qh,
            (),
        );
        let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        pool.destroy();
        client.surface = Some(surface);
        client._buffer = Some(buffer);
        client.sync(server);
        client
    }

    pub(super) fn sync(&mut self, server: &mut WaylandServer) {
        self.probe.done = false;
        self.connection.display().sync(&self.queue.handle(), false);
        while !self.probe.done {
            self.connection.flush().unwrap();
            server.dispatch().unwrap();
            server.flush().unwrap();
            self.queue.blocking_dispatch(&mut self.probe).unwrap();
        }
    }

    pub(super) fn destroy_surface(&mut self, server: &mut WaylandServer) {
        self.surface.take().unwrap().destroy();
        self.sync(server);
    }

    pub(super) fn request_frame(&mut self, server: &mut WaylandServer) {
        let surface = self.surface.as_ref().unwrap();
        surface.frame(&self.queue.handle(), true);
        surface.commit();
        self.sync(server);
    }

    pub(super) fn frames(&self) -> usize {
        self.probe.frames
    }

    pub(super) fn releases(&self) -> usize {
        self.probe.releases
    }
}
