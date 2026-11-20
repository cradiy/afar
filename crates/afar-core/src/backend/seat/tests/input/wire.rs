use std::{
    fs::File,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::wayland::{OutputConfiguration, OutputDescription, WaylandServer, WindowId};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat,
        wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
pub(super) struct Probe {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    pub focus: Option<u32>,
    pub enters: Vec<(u32, Vec<u32>)>,
    pub keys: Vec<(u32, u32, wl_keyboard::KeyState)>,
    pub buttons: Vec<(Option<u32>, u32, wl_pointer::ButtonState)>,
    pub closed: Vec<u32>,
    pub v120: Vec<(wl_pointer::Axis, i32)>,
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
                "wl_compositor" => state.compositor = Some(registry.bind(name, 5, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 2, qh, ())),
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, 7, qh, ())),
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, 9, qh, ());
                    seat.get_keyboard(qh, ());
                    seat.get_pointer(qh, ());
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                let surface = surface.id().protocol_id();
                state.focus = Some(surface);
                state.enters.push((
                    surface,
                    keys.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|bytes| u32::from_ne_bytes(*bytes))
                        .collect(),
                ));
            }
            wl_keyboard::Event::Leave { .. } => state.focus = None,
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                state.keys.push((
                    state.focus.expect("key delivered without keyboard focus"),
                    key,
                    key_state.into_result().unwrap(),
                ));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Button {
                button,
                state: pressed,
                ..
            } => {
                state
                    .buttons
                    .push((state.focus, button, pressed.into_result().unwrap()));
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                state.v120.push((axis.into_result().unwrap(), value120));
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Probe {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Probe {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, u32> for Probe {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        surface: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            state.closed.push(*surface);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        done.store(true, Ordering::Relaxed);
    }
}

delegate_noop!(Probe: ignore wl_seat::WlSeat);
delegate_noop!(Probe: ignore wl_surface::WlSurface);
delegate_noop!(Probe: ignore wl_shm::WlShm);
delegate_noop!(Probe: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Probe: ignore wl_buffer::WlBuffer);
delegate_noop!(Probe: ignore wl_compositor::WlCompositor);

pub(super) struct Window {
    pub surface: wl_surface::WlSurface,
    pub id: WindowId,
    _xdg: xdg_surface::XdgSurface,
    _top: xdg_toplevel::XdgToplevel,
    _buffer: wl_buffer::WlBuffer,
}

pub(super) struct Wire {
    connection: Connection,
    queue: EventQueue<Probe>,
    pub probe: Probe,
    pub windows: Vec<Window>,
}

impl Wire {
    pub fn new(server: &mut WaylandServer) -> Self {
        assert!(server.publish_output(
            OutputDescription::nested(),
            OutputConfiguration {
                transform: smithay::utils::Transform::Normal,
                size: (85, 61).into(),
                refresh_millihertz: 0,
                scale: 1.5,
                location: (10, 20).into(),
            }
        ));
        let (server_socket, socket) = UnixStream::pair().unwrap();
        server.insert_client(server_socket).unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut wire = Self {
            connection,
            queue,
            probe: Probe::default(),
            windows: Vec::new(),
        };
        wire.sync(server);
        wire.sync(server);
        for _ in 0..2 {
            let qh = wire.queue.handle();
            let surface = wire
                .probe
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&qh, ());
            let xdg = wire
                .probe
                .xdg
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, surface.id().protocol_id());
            surface.commit();
            wire.sync(server);
            let file = File::from(memfd_create(c"afar-input-window", MemfdFlags::CLOEXEC).unwrap());
            file.set_len(64 * 64 * 4).unwrap();
            let pool =
                wire.probe
                    .shm
                    .as_ref()
                    .unwrap()
                    .create_pool(file.as_fd(), 64 * 64 * 4, &qh, ());
            let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Xrgb8888, &qh, ());
            pool.destroy();
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            wire.sync(server);
            let id = server
                .windows()
                .find(|window| window.surface_id().protocol_id() == surface.id().protocol_id())
                .unwrap()
                .id()
                .clone();
            server.place_window(&id, (10, 20).into());
            wire.windows.push(Window {
                surface,
                id,
                _xdg: xdg,
                _top: top,
                _buffer: buffer,
            });
        }
        assert!(server.set_keyboard_focus(Some(&wire.windows[0].id)));
        wire.sync(server);
        wire
    }

    pub fn sync(&mut self, server: &mut WaylandServer) {
        let done = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.queue.handle(), done.clone());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::Relaxed) {
            self.connection.flush().unwrap();
            server.dispatch().unwrap();
            self.queue.dispatch_pending(&mut self.probe).unwrap();
            if done.load(Ordering::Relaxed) {
                break;
            }
            if let Some(read) = self.queue.prepare_read() {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .expect("input client roundtrip timed out");
                assert_ne!(
                    poll(
                        &mut [PollFd::new(&read.connection_fd(), PollFlags::IN)],
                        Some(&Timespec::try_from(remaining).unwrap())
                    )
                    .unwrap(),
                    0
                );
                read.read().unwrap();
            }
        }
    }
}
