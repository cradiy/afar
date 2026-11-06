use std::{
    fs::File,
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use elara_core::{
    backend::NestedOutput,
    composition::{OutputCompositor, OutputGeometry},
    wayland::WaylandServer,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, ExportMem, Offscreen,
            element::{Element, surface::WaylandSurfaceRenderElement},
            gles::{GlesRenderer, GlesTexture},
        },
        winit::WinitEvent,
    },
    reexports::{
        calloop::EventLoop,
        wayland_server::Resource,
        winit::{dpi::PhysicalSize, window::WindowAttributes},
    },
    utils::{Rectangle, Transform},
};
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
}

struct Client {
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
}

impl Client {
    fn connect(server: &mut WaylandServer) -> Self {
        let (server_socket, client_socket) = UnixStream::pair().unwrap();
        server.insert_client(server_socket).unwrap();
        let connection = Connection::from_socket(client_socket).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            connection,
            queue,
            probe: Probe::default(),
        };
        client.sync(server);
        client
    }

    fn sync(&mut self, server: &mut WaylandServer) {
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
                let fd = read.connection_fd();
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .expect("client roundtrip timed out");
                assert_ne!(
                    poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())).unwrap(),
                    0
                );
                read.read().unwrap();
            }
        }
    }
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
                _ => {}
            }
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

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicUsize>> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        releases: &Arc<AtomicUsize>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        releases.fetch_add(1, Ordering::Relaxed);
    }
}

delegate_noop!(Probe: wl_compositor::WlCompositor);
delegate_noop!(Probe: ignore wl_shm::WlShm);
delegate_noop!(Probe: wl_shm_pool::WlShmPool);
delegate_noop!(Probe: wl_surface::WlSurface);

fn check_gpu_pixels(
    renderer: &mut GlesRenderer,
    elements: &[WaylandSurfaceRenderElement<GlesRenderer>],
) {
    let mut texture: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, (4, 1).into())
        .unwrap();
    let mut target = renderer.bind(&mut texture).unwrap();
    let mut compositor = OutputCompositor::new(OutputGeometry {
        size: (4, 1).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    compositor
        .render(
            renderer,
            &mut target,
            0,
            elements,
            Color32F::new(0.0, 0.0, 0.0, 1.0),
        )
        .unwrap()
        .sync
        .wait()
        .unwrap();
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size((4, 1).into()),
            Fourcc::Abgr8888,
        )
        .unwrap();
    let pixels: Vec<_> = renderer
        .map_texture(&mapping)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_ne_bytes)
        .collect();
    assert_eq!(pixels, [0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff]);
}

fn main() {
    // This target runs on the main thread and requires an explicit Wayland/EGL
    // session. It is opt-in so ordinary tests never open a host window.
    let (mut output, events) = NestedOutput::new(
        WindowAttributes::default()
            .with_title("Elara nested output test")
            .with_surface_size(PhysicalSize::new(320, 240))
            .with_resizable(false),
    )
    .unwrap();
    let mut event_loop = EventLoop::<usize>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(events, |event, _, redraws| {
            if matches!(event, WinitEvent::Redraw) {
                *redraws += 1;
            }
        })
        .unwrap();
    let mut redraws = 0;
    event_loop.dispatch(Duration::ZERO, &mut redraws).unwrap();
    let mut server = WaylandServer::new().unwrap();
    let mut client = Client::connect(&mut server);
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let file = File::from(memfd_create(c"elara-nested-test", MemfdFlags::CLOEXEC).unwrap());
    file.set_len(16).unwrap();
    let pixels: Vec<_> = [0xffff0000_u32, 0xff00ff00, 0xff0000ff, 0xffffffff]
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .collect();
    file.write_all_at(&pixels, 0).unwrap();
    let pool = client.probe.shm.as_ref().unwrap().create_pool(
        file.as_fd(),
        16,
        &client.queue.handle(),
        (),
    );
    let releases = Arc::new(AtomicUsize::new(0));
    let buffer = pool.create_buffer(
        0,
        4,
        1,
        16,
        wl_shm::Format::Xrgb8888,
        &client.queue.handle(),
        releases.clone(),
    );
    pool.destroy();
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 4, 1);
    surface.commit();
    client.sync(&mut server);
    let id = server.surfaces().next().unwrap().id();
    let elements = server
        .surface_tree_render_elements(&id, output.renderer(), (0.0, 0.0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(output.renderer(), &elements);

    let clear = Color32F::new(0.0, 0.0, 0.0, 1.0);
    let first = output.render(&elements, clear).unwrap().unwrap();
    first.sync.wait().unwrap();
    assert!(first.submitted);
    assert!(first.states.element_was_presented(elements[0].id().clone()));
    let mut idle = false;
    for _ in 0..8 {
        event_loop
            .dispatch(Duration::from_millis(100), &mut redraws)
            .unwrap();
        let frame = output.render(&elements, clear).unwrap().unwrap();
        frame.sync.wait().unwrap();
        if !frame.submitted {
            idle = true;
            break;
        }
    }
    assert!(
        idle,
        "unchanged output did not stop submitting with buffer age"
    );
    let before_idle = redraws;
    event_loop
        .dispatch(Duration::from_millis(50), &mut redraws)
        .unwrap();
    assert_eq!(redraws, before_idle, "idle output kept requesting redraws");
    output.invalidate();
    let repaint = output.render(&elements, clear).unwrap().unwrap();
    repaint.sync.wait().unwrap();
    assert!(repaint.submitted);

    surface.attach(None, 0, 0);
    surface.commit();
    client.sync(&mut server);
    assert!(server.surface_content(&id).is_none());
    assert_eq!(releases.load(Ordering::Relaxed), 0);
    let empty = server
        .surface_tree_render_elements(&id, output.renderer(), (0.0, 0.0).into(), 1.0.into())
        .unwrap();
    let unmapped = output.render(&empty, clear).unwrap().unwrap();
    unmapped.sync.wait().unwrap();
    assert!(unmapped.submitted);
    drop(elements);
    client.sync(&mut server);
    assert_eq!(releases.load(Ordering::Relaxed), 1);
    surface.destroy();
    buffer.destroy();
    client.sync(&mut server);
    assert_eq!(server.surfaces().len(), 0);
    server.shutdown().unwrap();
    drop(event_loop);
    drop(output);
    println!("passed: SHM GPU pixels, host submission, idle, invalidation, unmap and teardown");
}
