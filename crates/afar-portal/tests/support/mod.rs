pub mod video;

use afar_core::{
    backend::{DeviceRenderer, OutputCapture},
    wayland::{OutputConfiguration, OutputDescription, WaylandServer},
};
use rustix::event::{PollFd, PollFlags, poll};
use smithay::{
    backend::renderer::{Color32F, sync::SyncPoint},
    utils::DeviceFd,
};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::Path,
    thread,
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

pub struct Server {
    stop: Option<UnixStream>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.take();
        self.thread.take().unwrap().join().unwrap();
    }
}
impl Server {
    pub fn new(path: &Path) -> Self {
        let path = path.to_owned();
        let (stop, control) = UnixStream::pair().unwrap();
        let (ready, receive) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || {
            let node = std::env::var_os("AFAR_TEST_RENDER_NODE")
                .expect("AFAR_TEST_RENDER_NODE is required");
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(node)
                .unwrap();
            let mut graphics = DeviceRenderer::new(DeviceFd::from(OwnedFd::from(file))).unwrap();
            let mut server = WaylandServer::new().unwrap();
            server.publish_output(
                OutputDescription::nested(),
                OutputConfiguration {
                    transform: smithay::utils::Transform::Normal,
                    size: (8, 6).into(),
                    scale: 1.,
                    location: (0, 0).into(),
                    refresh_millihertz: 60_000,
                },
            );
            server.enable_output_capture();
            let listener = UnixListener::bind(path).unwrap();
            listener.set_nonblocking(true).unwrap();
            ready.send(()).unwrap();
            loop {
                let fd = server.as_fd();
                let mut fds = [
                    PollFd::new(&control, PollFlags::IN),
                    PollFd::new(&listener, PollFlags::IN),
                    PollFd::new(&fd, PollFlags::IN),
                ];
                poll(&mut fds, None).unwrap();
                if !fds[0].revents().is_empty() {
                    break;
                }
                let accept = !fds[1].revents().is_empty();
                if accept {
                    server.insert_client(listener.accept().unwrap().0).unwrap();
                }
                server.dispatch().unwrap();
                let unplaced: Vec<_> = server
                    .windows()
                    .filter(|window| window.is_mapped() && window.location().is_none())
                    .map(|window| window.id().clone())
                    .collect();
                for id in unplaced {
                    server.place_window(&id, (0, 0).into());
                }
                let capture_output = server.output_identity().unwrap();
                let renderer = graphics.renderer();
                let elements = server
                    .scene_render_elements(
                        renderer,
                        Some(&capture_output),
                        (0, 0).into(),
                        1.0.into(),
                    )
                    .unwrap();
                let clear = Color32F::new(0., 0., 0., 1.);
                server.update_capture_damage(&capture_output, &elements, clear);
                let windows = server.sample_window_captures(&capture_output, renderer, None);
                if server.output_capture_pending(&capture_output) {
                    let mut sync = SyncPoint::signaled();
                    let mut capture = OutputCapture::prepare(
                        &mut server,
                        &capture_output,
                        renderer,
                        clear,
                        windows,
                        afar_core::backend::CursorScene {
                            named: None,
                            tablets: &[],
                            image: None,
                        },
                        &mut sync,
                    )
                    .unwrap();
                    sync.wait().unwrap();
                    capture.gpu_ready();
                    let stamp = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
                    assert!(
                        capture
                            .completed(
                                &mut server,
                                renderer,
                                Duration::new(stamp.tv_sec as u64, stamp.tv_nsec as u32)
                            )
                            .is_none()
                    );
                    server.flush().unwrap();
                }
            }
        });
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

#[derive(Default)]
struct Probe {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    serial: Option<u32>,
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
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()))
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, version.min(7), qh, ())),
                _ => (),
            }
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Probe {
    fn event(
        _: &mut Self,
        object: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            object.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.serial = Some(serial);
        }
    }
}
delegate_noop!(Probe: wl_compositor::WlCompositor);
delegate_noop!(Probe: ignore wl_shm::WlShm);
delegate_noop!(Probe: wl_shm_pool::WlShmPool);
delegate_noop!(Probe: ignore wl_surface::WlSurface);
delegate_noop!(Probe: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Probe: ignore wl_buffer::WlBuffer);

pub struct Window {
    _connection: Connection,
    queue: EventQueue<Probe>,
    state: Probe,
    surface: wl_surface::WlSurface,
    buffer: wl_buffer::WlBuffer,
    file: File,
}
impl Window {
    pub fn new(path: &Path) -> Self {
        let connection = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
        let mut queue = connection.new_event_queue();
        let mut state = Probe::default();
        connection.display().get_registry(&queue.handle(), ());
        queue.roundtrip(&mut state).unwrap();
        queue.roundtrip(&mut state).unwrap();
        let surface = state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&queue.handle(), ());
        let xdg = state
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &queue.handle(), ());
        let top = xdg.get_toplevel(&queue.handle(), ());
        top.set_title("Selected window".into());
        top.set_app_id("org.afar.PortalTest".into());
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        xdg.ack_configure(state.serial.unwrap());
        let mut file = File::from(
            rustix::fs::memfd_create(c"afar-portal-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(32).unwrap();
        file.write_all(&Self::pixels()).unwrap();
        let pool = state
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), 32, &queue.handle(), ());
        let buffer = pool.create_buffer(0, 4, 2, 16, wl_shm::Format::Argb8888, &queue.handle(), ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 4, 2);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        Self {
            _connection: connection,
            queue,
            state,
            surface,
            buffer,
            file,
        }
    }
    pub fn paint(&mut self, size: (i32, i32), pixels: &[u8]) {
        let bytes = size.0 * size.1 * 4;
        assert_eq!(pixels.len(), bytes as usize);
        let mut file = File::from(
            rustix::fs::memfd_create(c"afar-portal-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(bytes as u64).unwrap();
        file.write_all(pixels).unwrap();
        let pool = self.state.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            bytes,
            &self.queue.handle(),
            (),
        );
        let buffer = pool.create_buffer(
            0,
            size.0,
            size.1,
            size.0 * 4,
            wl_shm::Format::Argb8888,
            &self.queue.handle(),
            (),
        );
        pool.destroy();
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, size.0, size.1);
        self.surface.commit();
        self.queue.roundtrip(&mut self.state).unwrap();
        self.buffer.destroy();
        self.buffer = buffer;
        self.file = file;
    }
    pub fn pixels() -> Vec<u8> {
        [
            0xffff0000u32,
            0xff00ff00,
            0xff0000ff,
            0xffffffff,
            0xff000000,
            0xffffff00,
            0xffff00ff,
            0xff00ffff,
        ]
        .map(u32::to_ne_bytes)
        .concat()
    }
}

pub fn isolated(test: &str) -> bool {
    if std::env::var_os("AFAR_PORTAL_TEST_CHILD").is_some() {
        return false;
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/portal-tests");
    std::fs::create_dir_all(&target).unwrap();
    let root = tempfile::Builder::new()
        .prefix("session-")
        .tempdir_in(target)
        .unwrap();
    let root = root.keep().canonicalize().unwrap();
    let runtime = root.join("runtime");
    let config = root.join("config/xdg-desktop-portal");
    let portals = root.join("data/xdg-desktop-portal/portals");
    for dir in [&runtime, &config, &portals] {
        std::fs::create_dir_all(dir).unwrap();
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let preferences = "[preferred]\ndefault=afar-screencast\norg.freedesktop.impl.portal.ScreenCast=afar-screencast\norg.freedesktop.impl.portal.Access=test-access\n";
    std::fs::write(config.join("afar-portals.conf"), preferences).unwrap();
    std::fs::write(portals.join("afar-portals.conf"), preferences).unwrap();
    std::fs::write(
        portals.join("afar-screencast.portal"),
        include_str!("../../../../data/afar-screencast.portal"),
    )
    .unwrap();
    std::fs::write(portals.join("test-access.portal"), "[portal]\nDBusName=org.afar.TestAccess\nInterfaces=org.freedesktop.impl.portal.Access;\nUseIn=afar;\n").unwrap();
    let status = std::process::Command::new("timeout")
        .args(["35s", "dbus-run-session", "--"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env("AFAR_PORTAL_TEST_CHILD", "1")
        .env("AFAR_PORTAL_TEST_ROOT", &root)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("PIPEWIRE_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CONFIG_DIRS", root.join("empty-config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_DATA_DIRS", root.join("empty-data"))
        .env("XDG_DESKTOP_PORTAL_DIR", &portals)
        .env("XDG_CURRENT_DESKTOP", "afar")
        .env("GSETTINGS_SCHEMA_DIR", "/usr/share/glib-2.0/schemas")
        .env("GIO_USE_VFS", "local")
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_STATE_HOME", root.join("state"))
        .status()
        .unwrap();
    assert!(
        status.success(),
        "private portal test failed; logs: {}",
        root.display()
    );
    true
}
