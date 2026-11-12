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

use afar_core::{
    backend::{FrameCompletion, NestedFrame, NestedOutput, NestedRenderError, OutputSchedule},
    composition::{OutputCompositor, OutputGeometry},
    wayland::{OutputConfiguration, OutputDescription, SceneElement, WaylandServer, WaylandSource},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, ExportMem, Offscreen, Renderer,
            damage::Error as DamageError,
            element::{Element, Id, RenderElement},
            gles::{GlesError, GlesFrame, GlesRenderer, GlesTexture},
            pixman::PixmanRenderer,
            sync::SyncPoint,
            utils::{CommitCounter, with_renderer_surface_state},
        },
        winit::WinitEvent,
    },
    reexports::{
        calloop::{Dispatcher, EventLoop, PostAction},
        wayland_server::Resource,
        winit::{dpi::PhysicalSize, window::WindowAttributes},
    },
    utils::{Buffer, Physical, Rectangle, Scale, Transform, user_data::UserDataMap},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[path = "nested_output/appearance.rs"]
mod appearance;
#[path = "nested_output/data_device.rs"]
mod data_device;
#[path = "nested_output/dmabuf.rs"]
mod dmabuf;
#[path = "nested_output/framebuffer.rs"]
mod framebuffer;
#[path = "nested_output/input_method.rs"]
mod input_method;
#[path = "nested_output/interaction.rs"]
mod interaction;
#[path = "nested_output/keyboard.rs"]
mod keyboard;
#[path = "nested_output/native_client.rs"]
mod native_client;
#[path = "nested_output/output.rs"]
mod output;
#[path = "nested_output/pointer.rs"]
mod pointer;
#[path = "nested_output/popup.rs"]
mod popup;
#[path = "nested_output/scaling.rs"]
mod scaling;
#[path = "nested_output/syncobj.rs"]
mod syncobj;
#[path = "nested_output/window_mode.rs"]
mod window_mode;
#[path = "nested_output/x11_client.rs"]
mod x11_client;

#[derive(Default)]
struct Probe {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    configures: Vec<u32>,
    closed: bool,
    active: bool,
    resizing: bool,
    size: (i32, i32),
    scaling: scaling::ScaleProbe,
    dmabuf: dmabuf::DmaProbe,
    syncobj: Option<syncobj::manager::WpLinuxDrmSyncobjManagerV1>,
    keyboard: keyboard::KeyboardProbe,
    pointer: pointer::PointerProbe,
    output: output::OutputProbe,
    input_method: input_method::ImeProbe,
    data_device: data_device::DataProbe,
}

struct Client {
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
    socket: UnixStream,
    server_id: smithay::reexports::wayland_server::backend::ClientId,
}

impl Client {
    fn connect(server: &mut WaylandServer) -> Self {
        Self::connect_role(server, false)
    }

    fn connect_role(server: &mut WaylandServer, input_method: bool) -> Self {
        let (server_socket, client_socket) = UnixStream::pair().unwrap();
        let server_id = if input_method {
            server.insert_input_method_client(server_socket)
        } else {
            server.insert_client(server_socket)
        }
        .unwrap()
        .id();
        let connection = Connection::from_socket(client_socket.try_clone().unwrap()).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            connection,
            queue,
            probe: Probe::default(),
            socket: client_socket,
            server_id,
        };
        client.sync(server);
        client
    }

    fn sync(&mut self, server: &mut WaylandServer) {
        self.sync_with(|| {
            server.dispatch().unwrap();
        });
    }

    fn sync_with(&mut self, mut dispatch: impl FnMut()) {
        let done = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.queue.handle(), done.clone());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::Relaxed) {
            self.connection.flush().unwrap();
            dispatch();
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
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 5, qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wp_linux_drm_syncobj_manager_v1" => {
                    assert_eq!(version, 1);
                    state.syncobj = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_data_device_manager" => {
                    assert_eq!(version, 3);
                    state.data_device.manager = Some(registry.bind(name, 3, qh, ()));
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 2, qh, ())),
                "zwp_linux_dmabuf_v1" => {
                    assert_eq!(version, 6);
                    state.dmabuf.manager = Some(registry.bind(name, 6, qh, ()));
                }
                "wp_viewporter" => {
                    assert_eq!(version, 1);
                    state.scaling.viewporter = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    assert_eq!(version, 1);
                    state.scaling.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, 7, qh, ())),
                "wl_seat" => state.keyboard.seat = Some(registry.bind(name, 9, qh, ())),
                "zwp_text_input_manager_v3" => {
                    state.input_method.text_manager = Some(registry.bind(name, 1, qh, ()))
                }
                "zwp_input_method_manager_v2" => {
                    state.input_method.method_manager = Some(registry.bind(name, 1, qh, ()))
                }
                "wl_output" => {
                    assert_eq!(version, 4);
                    state
                        .output
                        .replace_output(registry.bind(name, 4, qh, ()), qh);
                }
                "zxdg_output_manager_v1" => {
                    assert_eq!(version, 3);
                    state.output.manager = Some(registry.bind(name, 3, qh, ()));
                    state.output.bind_xdg(qh);
                }
                _ => {}
            }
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
        probe: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            probe.configures.push(serial);
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                assert!(
                    states
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|state| matches!(u32::from_ne_bytes(*state), 1..=4 | 9))
                );
                probe.active = states.as_chunks::<4>().0.iter().any(|state| {
                    u32::from_ne_bytes(*state) == xdg_toplevel::State::Activated as u32
                });
                probe.resizing = states.as_chunks::<4>().0.iter().any(|state| {
                    u32::from_ne_bytes(*state) == xdg_toplevel::State::Resizing as u32
                });
                probe.size = (width, height);
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                let mut capabilities: Vec<_> = capabilities
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_ne_bytes(*bytes))
                    .collect();
                capabilities.sort_unstable();
                assert_eq!(capabilities, [2, 3, 4]);
            }
            xdg_toplevel::Event::Close => probe.closed = true,
            xdg_toplevel::Event::ConfigureBounds { .. } => (),
            _ => panic!("unexpected toplevel event"),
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

const RGBW: [u32; 4] = [0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff];

fn check_gpu_pixels(
    renderer: &mut GlesRenderer,
    elements: &[SceneElement<GlesRenderer>],
    expected: [u32; 4],
) {
    check_gpu_pixels_with_clear(
        renderer,
        elements,
        expected,
        Color32F::new(0.0, 0.0, 0.0, 1.0),
    );
}

fn check_gpu_pixels_with_clear(
    renderer: &mut GlesRenderer,
    elements: &[SceneElement<GlesRenderer>],
    expected: [u32; 4],
    clear: Color32F,
) {
    assert_eq!(gpu_pixels(renderer, elements, clear), expected);
}

fn gpu_pixels(
    renderer: &mut GlesRenderer,
    elements: &[SceneElement<GlesRenderer>],
    clear: Color32F,
) -> [u32; 4] {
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
        .render(renderer, &mut target, 0, elements, clear)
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
    pixels.try_into().unwrap()
}

struct Runtime {
    output: NestedOutput,
    redraws: usize,
    resize_events: usize,
    output_updates: usize,
    completed_scene: Option<Vec<SceneElement<GlesRenderer>>>,
    schedule: OutputSchedule,
    wayland: Option<Dispatcher<'static, WaylandSource, Self>>,
    validate_dmabuf: bool,
    host_focused: bool,
    // Automated seat checks inject their own input independently of the host.
    host_input: bool,
    host_cursor_visible: bool,
}

impl Runtime {
    fn host_event(&mut self, event: WinitEvent) {
        if let Some(wayland) = &self.wayland {
            let mut source = wayland.as_source_mut();
            let server = source.server_mut();
            match &event {
                WinitEvent::Focus(active) if self.host_input => server.set_input_active(*active),
                WinitEvent::CloseRequested => server.close_input(),
                _ => (),
            }
            if self.host_input {
                server.handle_keyboard_event(&event);
                server.handle_pointer_event(&event, (0, 0).into(), self.output.geometry().scale);
            }
            server.handle_output_event(&event, (0, 0).into());
        }
        if let WinitEvent::Focus(focused) = event {
            self.host_focused = focused;
        }
        self.output.handle_event(&event, &mut self.schedule);
        if matches!(event, WinitEvent::Redraw) {
            self.redraws += 1;
        }
        if matches!(event, WinitEvent::Resized { .. }) {
            self.resize_events += 1;
        }
    }
}

// Enqueue a real client texture draw before injecting failure. The damage
// tracker must finish the frame explicitly and return its completion fence.
struct FailAfterDraw<'a>(&'a SceneElement<GlesRenderer>);

impl Element for FailAfterDraw<'_> {
    fn id(&self) -> &Id {
        self.0.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.0.current_commit()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.0.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.0.geometry(scale)
    }
}

impl RenderElement<GlesRenderer> for FailAfterDraw<'_> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        self.0
            .draw(frame, src, dst, damage, opaque_regions, cache)?;
        Err(GlesError::MappingError)
    }
}

fn render_scene(
    runtime: &mut Runtime,
    elements: &[SceneElement<GlesRenderer>],
    clear: Color32F,
) -> NestedFrame {
    assert!(
        runtime.schedule.begin_frame(),
        "output did not admit the frame"
    );
    runtime.output.render(elements, clear).unwrap().unwrap()
}

fn wait_for_redraw(event_loop: &mut EventLoop<Runtime>, runtime: &mut Runtime, previous: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.redraws == previous {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("output update did not wake host redraw");
        event_loop.dispatch(remaining, runtime).unwrap();
    }
}

fn resize_output(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    elements: &[SceneElement<GlesRenderer>],
    clear: Color32F,
) -> NestedFrame {
    let previous = runtime.output.geometry();
    let previous_events = runtime.resize_events;
    let window = runtime.output.window();
    window.set_resizable(true);
    window.set_min_surface_size(None);
    window.set_max_surface_size(None);
    window.set_maximized(true);
    // Submit the relaxed size hints and keep this frame admitted while the
    // host responds to the maximize request with its chosen geometry.
    let frame = render_scene(runtime, elements, clear);
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.resize_events == previous_events || runtime.output.geometry() == previous {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!(
                "window resize did not reach the host event source: {previous:?} -> {:?}, events {previous_events} -> {}",
                runtime.output.geometry(), runtime.resize_events,
            ));
        event_loop.dispatch(remaining, runtime).unwrap();
    }
    frame
}

fn retire_scene(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    sync: SyncPoint,
    elements: Vec<SceneElement<GlesRenderer>>,
) -> Vec<SceneElement<GlesRenderer>> {
    // Keep one frame in flight. The loop remains available for protocol and
    // host events while its completion source owns the scene snapshot.
    assert!(runtime.completed_scene.is_none());
    event_loop
        .handle()
        .insert_source(
            FrameCompletion::new(sync, elements).unwrap(),
            |(resources, result), _, runtime| {
                result.unwrap();
                assert!(runtime.completed_scene.replace(resources).is_none());
                if runtime.schedule.complete_frame() {
                    runtime.output.window().request_redraw();
                }
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.completed_scene.is_none() {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("GPU frame did not complete");
        event_loop.dispatch(remaining, runtime).unwrap();
    }
    runtime.completed_scene.take().unwrap()
}

fn settle_output(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    mut elements: Vec<SceneElement<GlesRenderer>>,
    clear: Color32F,
) -> Vec<SceneElement<GlesRenderer>> {
    for _ in 0..8 {
        event_loop
            .dispatch(Duration::from_millis(100), runtime)
            .unwrap();
        let frame = render_scene(runtime, &elements, clear);
        elements = retire_scene(event_loop, runtime, frame.sync, elements);
        if !frame.submitted {
            return elements;
        }
    }
    panic!("unchanged output did not stop submitting with buffer age");
}

fn compose_callbacks(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    surface: &smithay::reexports::wayland_server::backend::ObjectId,
) -> afar_core::wayland::FrameCallbacks {
    let scale = runtime.output.geometry().scale;
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), scale)
        .unwrap();
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(runtime, &elements, Color32F::new(0.0, 0.0, 0.0, 1.0));
    let callbacks = dispatcher
        .as_source_ref()
        .server()
        .capture_frame_callbacks(surface, &frame.states);
    drop(retire_scene(loop_, runtime, frame.sync, elements));
    callbacks
}
fn main() {
    // This target runs on the main thread and requires an explicit Wayland/EGL
    // session. It is opt-in so ordinary tests never open a host window.
    let (output, events) = NestedOutput::new(
        WindowAttributes::default()
            .with_title("Afar nested output test")
            .with_surface_size(PhysicalSize::new(320, 240))
            .with_resizable(false),
    )
    .unwrap();
    let mut event_loop = EventLoop::<Runtime>::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(events, |event, _, runtime| runtime.host_event(event))
        .unwrap();
    let mut runtime = Runtime {
        output,
        redraws: 0,
        resize_events: 0,
        output_updates: 0,
        completed_scene: None,
        schedule: OutputSchedule::new(),
        wayland: None,
        validate_dmabuf: true,
        host_focused: false,
        host_input: [
            "AFAR_TEST_KEYBOARD_INPUT",
            "AFAR_TEST_POINTER_INPUT",
            "AFAR_TEST_POPUP_INPUT",
            "AFAR_TEST_INTERACTION_INPUT",
            "AFAR_TEST_DATA_DEVICE_INPUT",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some()),
        host_cursor_visible: true,
    };
    event_loop.dispatch(Duration::ZERO, &mut runtime).unwrap();
    if std::env::var_os("AFAR_TEST_FRAMEBUFFER_ONLY").is_some() {
        framebuffer::check(&mut runtime.output);
        return;
    }
    let mut server = WaylandServer::new().unwrap();
    let geometry = runtime.output.geometry();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            refresh_millihertz: 0,
            size: geometry.size,
            scale: geometry.scale.x,
            location: (0, 0).into(),
        },
    );
    let capabilities = runtime.output.dmabuf_capabilities().unwrap();
    assert!(server.enable_dmabuf(capabilities));
    assert!(server.enable_explicit_sync(runtime.output.explicit_sync_capabilities().unwrap()));
    let mut client = Client::connect(&mut server);
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg =
        client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
    let toplevel = xdg.get_toplevel(&client.queue.handle(), ());
    xdg.set_window_geometry(0, 0, 4, 1);
    surface.commit();
    client.sync(&mut server);
    let window_id = server.windows().next().unwrap().id().clone();
    assert!(!server.window(&window_id).unwrap().is_mapped());
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    let file = File::from(memfd_create(c"afar-nested-test", MemfdFlags::CLOEXEC).unwrap());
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
    assert!(server.place_window(&window_id, (0, 0).into()));
    let elements = server
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &elements, RGBW);

    let clear = Color32F::new(0.0, 0.0, 0.0, 1.0);
    let first = render_scene(&mut runtime, &elements, clear);
    assert!(first.submitted);
    assert!(first.states.element_was_presented(elements[0].id().clone()));
    let context = runtime.output.renderer().context_id();
    let mut old_texture = with_renderer_surface_state(server.surface(&id).unwrap(), |state| {
        state.texture(context.clone()).unwrap().clone()
    })
    .unwrap();
    let mut cpu = PixmanRenderer::new().unwrap();
    let cpu_context = cpu.context_id();
    let cpu_element = server
        .surface_render_element(&id, &mut cpu, (0.0, 0.0).into())
        .unwrap()
        .unwrap();
    server
        .clear_render_cache(runtime.output.renderer())
        .unwrap();
    assert_eq!(
        with_renderer_surface_state(server.surface(&id).unwrap(), |state| {
            (
                state.texture(context.clone()).is_none(),
                state.texture(cpu_context.clone()).is_some(),
            )
        }),
        Some((true, true))
    );
    assert_eq!(releases.load(Ordering::Relaxed), 0);
    let elements = retire_scene(&mut event_loop, &mut runtime, first.sync, elements);
    check_gpu_pixels(runtime.output.renderer(), &elements, RGBW);
    let fresh = server
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    let fresh_texture_id = with_renderer_surface_state(server.surface(&id).unwrap(), |state| {
        state.texture(context.clone()).unwrap().tex_id()
    })
    .unwrap();
    assert_ne!(
        fresh_texture_id,
        old_texture.tex_id(),
        "SHM upload cache retained the evicted texture"
    );
    drop(elements);
    assert!(
        old_texture.is_unique_reference(),
        "old context cache still owns the texture"
    );
    drop(old_texture);
    check_gpu_pixels(runtime.output.renderer(), &fresh, RGBW);
    server.clear_render_cache(&mut cpu).unwrap();
    drop(cpu_element);
    assert_eq!(
        with_renderer_surface_state(server.surface(&id).unwrap(), |state| {
            state.texture(context.clone()).is_some()
        }),
        Some(true)
    );
    let elements = fresh;
    let mut elements = settle_output(&mut event_loop, &mut runtime, elements, clear);
    check_gpu_pixels(runtime.output.renderer(), &elements, RGBW);
    let after_offscreen = render_scene(&mut runtime, &elements, clear);
    elements = retire_scene(
        &mut event_loop,
        &mut runtime,
        after_offscreen.sync,
        elements,
    );
    assert!(
        !after_offscreen.submitted,
        "offscreen rendering lost the unchanged window's buffer age"
    );
    let before_idle = runtime.redraws;
    event_loop
        .dispatch(Duration::from_millis(50), &mut runtime)
        .unwrap();
    assert_eq!(
        runtime.redraws, before_idle,
        "idle output kept requesting redraws"
    );

    // An independent callback on the host surface must have arrived before
    // the paced redraw. Merely queuing an immediate redraw cannot pass this.
    let host_surface = runtime
        .output
        .window()
        .cast_ref::<smithay::reexports::winit::platform::wayland::Window>()
        .unwrap()
        .surface()
        .clone();
    let host_connection = Connection::from_backend(host_surface.backend().upgrade().unwrap());
    let mut host_queue = host_connection.new_event_queue::<Probe>();
    let host_done = Arc::new(AtomicBool::new(false));
    host_surface.frame(&host_queue.handle(), host_done.clone());
    for _ in 0..3 {
        runtime.output.request_paced_redraw();
    }
    wait_for_redraw(&mut event_loop, &mut runtime, before_idle);
    host_queue.dispatch_pending(&mut client.probe).unwrap();
    assert!(
        host_done.load(Ordering::Relaxed),
        "redraw bypassed the host frame callback"
    );
    assert_eq!(runtime.redraws, before_idle + 1);
    let paced = render_scene(&mut runtime, &elements, clear);
    assert!(
        !paced.submitted,
        "callback pacing swapped an unchanged buffer"
    );
    elements = retire_scene(&mut event_loop, &mut runtime, paced.sync, elements);
    let after_paced = runtime.redraws;
    event_loop
        .dispatch(Duration::from_millis(50), &mut runtime)
        .unwrap();
    assert_eq!(
        runtime.redraws, after_paced,
        "paced redraw did not return to idle"
    );
    println!(
        "passed: host frame callback paces unchanged composition without a buffer swap or idle redraw loop"
    );

    runtime.output.invalidate();
    let resizing = resize_output(&mut event_loop, &mut runtime, &elements, clear);
    assert!(resizing.submitted);
    assert_eq!(releases.load(Ordering::Relaxed), 0);
    let before_resize_redraw = runtime.redraws;
    elements = retire_scene(&mut event_loop, &mut runtime, resizing.sync, elements);
    wait_for_redraw(&mut event_loop, &mut runtime, before_resize_redraw);
    let resized = render_scene(&mut runtime, &elements, clear);
    assert!(resized.submitted, "resized target was not repainted");
    elements = retire_scene(&mut event_loop, &mut runtime, resized.sync, elements);

    runtime.output.invalidate();
    assert!(runtime.schedule.begin_frame());
    let error = match runtime.output.render(&[FailAfterDraw(&elements[0])], clear) {
        Err(error) => error,
        Ok(_) => panic!("injected drawing failure was lost"),
    };
    assert!(matches!(
        error,
        NestedRenderError::Render(DamageError::RenderingAborted {
            error: GlesError::MappingError,
            ..
        })
    ));
    let sync = error.completion_sync().unwrap().clone();
    assert!(sync.contains_fence(), "failed GLES draw lost its GPU fence");
    assert!(!runtime.schedule.request_update());
    assert!(!runtime.schedule.begin_frame());
    let before_recovery = runtime.redraws;
    elements = retire_scene(&mut event_loop, &mut runtime, sync, elements);
    wait_for_redraw(&mut event_loop, &mut runtime, before_recovery);
    let recovered = render_scene(&mut runtime, &elements, clear);
    assert!(recovered.submitted, "failed draw left stale damage history");
    elements = retire_scene(&mut event_loop, &mut runtime, recovered.sync, elements);
    elements = settle_output(&mut event_loop, &mut runtime, elements, clear);

    // Compose a second real native client through the managed scene, then raise
    // and move it without changing either client's committed content.
    let mut overlay_client = Client::connect(&mut server);
    let overlay_surface = overlay_client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&overlay_client.queue.handle(), ());
    let overlay_xdg = overlay_client.probe.xdg.as_ref().unwrap().get_xdg_surface(
        &overlay_surface,
        &overlay_client.queue.handle(),
        (),
    );
    let overlay_top = overlay_xdg.get_toplevel(&overlay_client.queue.handle(), ());
    overlay_surface.commit();
    overlay_client.sync(&mut server);
    overlay_xdg.ack_configure(*overlay_client.probe.configures.last().unwrap());
    let overlay_pool = overlay_client.probe.shm.as_ref().unwrap().create_pool(
        file.as_fd(),
        16,
        &overlay_client.queue.handle(),
        (),
    );
    let overlay_buffer = overlay_pool.create_buffer(
        0,
        1,
        1,
        4,
        wl_shm::Format::Xrgb8888,
        &overlay_client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    overlay_pool.destroy();
    overlay_surface.attach(Some(&overlay_buffer), 0, 0);
    overlay_surface.commit();
    overlay_client.sync(&mut server);
    let overlay_id = server
        .windows()
        .find(|window| window.id() != &window_id)
        .unwrap()
        .id()
        .clone();
    assert!(server.place_window(&overlay_id, (1, 0).into()));
    let overlay = server
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(
        runtime.output.renderer(),
        &overlay,
        [RGBW[0], RGBW[0], RGBW[2], RGBW[3]],
    );
    assert_eq!(
        server.window_under((1.5, 0.5).into()).unwrap().window,
        overlay_id
    );
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(&mut runtime, &overlay, clear);
    assert!(frame.submitted);
    drop(retire_scene(
        &mut event_loop,
        &mut runtime,
        frame.sync,
        overlay,
    ));
    assert!(server.raise_window(&window_id));
    let raised = server
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &raised, RGBW);
    assert_eq!(
        server.window_under((1.5, 0.5).into()).unwrap().window,
        window_id
    );
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(&mut runtime, &raised, clear);
    assert!(frame.submitted);
    drop(retire_scene(
        &mut event_loop,
        &mut runtime,
        frame.sync,
        raised,
    ));
    assert!(server.raise_window(&overlay_id));
    assert!(server.place_window(&overlay_id, (2, 0).into()));
    let moved = server
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(
        runtime.output.renderer(),
        &moved,
        [RGBW[0], RGBW[1], RGBW[0], RGBW[3]],
    );
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(&mut runtime, &moved, clear);
    assert!(frame.submitted);
    drop(retire_scene(
        &mut event_loop,
        &mut runtime,
        frame.sync,
        moved,
    ));
    overlay_top.destroy();
    overlay_xdg.destroy();
    overlay_surface.destroy();
    overlay_client.sync(&mut server);
    overlay_buffer.destroy();
    overlay_client.sync(&mut server);
    assert_eq!(server.stacked_windows().len(), 1);
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(&mut runtime, &elements, clear);
    elements = retire_scene(&mut event_loop, &mut runtime, frame.sync, elements);
    elements = settle_output(&mut event_loop, &mut runtime, elements, clear);

    // Inject the zero-size boundary because Wayland hosts can clamp their
    // windows to a positive minimum instead of delivering a zero-size configure.
    let geometry = runtime.output.geometry();
    runtime.output.handle_event(
        &WinitEvent::Resized {
            size: (0, 0).into(),
            scale_factor: geometry.scale.x,
        },
        &mut runtime.schedule,
    );
    assert!(!runtime.schedule.begin_frame());
    let before_resume = runtime.redraws;
    runtime.output.handle_event(
        &WinitEvent::Resized {
            size: geometry.size,
            scale_factor: geometry.scale.x,
        },
        &mut runtime.schedule,
    );
    wait_for_redraw(&mut event_loop, &mut runtime, before_resume);
    assert!(!runtime.schedule.resume());
    let repaint = render_scene(&mut runtime, &elements, clear);
    let elements = retire_scene(&mut event_loop, &mut runtime, repaint.sync, elements);
    assert!(repaint.submitted);
    let elements = settle_output(&mut event_loop, &mut runtime, elements, clear);
    let before_duplicate = runtime.redraws;
    runtime.output.handle_event(
        &WinitEvent::Resized {
            size: geometry.size,
            scale_factor: geometry.scale.x,
        },
        &mut runtime.schedule,
    );
    event_loop
        .dispatch(Duration::from_millis(50), &mut runtime)
        .unwrap();
    assert_eq!(
        runtime.redraws, before_duplicate,
        "unchanged resize woke idle output"
    );

    surface.attach(None, 0, 0);
    surface.commit();
    client.sync(&mut server);
    assert!(server.surface_content(&id).is_none());
    assert_eq!(releases.load(Ordering::Relaxed), 0);
    let empty = server
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    let unmapped = render_scene(&mut runtime, &empty, clear);
    let empty = retire_scene(&mut event_loop, &mut runtime, unmapped.sync, empty);
    drop(empty);
    assert!(unmapped.submitted);
    drop(elements);
    client.sync(&mut server);
    assert_eq!(releases.load(Ordering::Relaxed), 1);
    event_loop.dispatch(Duration::ZERO, &mut runtime).unwrap();
    // Join protocol notifications to the real host's redraw source. The fixture
    // above has already rendered the completed unmap.
    let geometry = runtime.output.geometry();
    server.configure_output(OutputConfiguration {
        refresh_millihertz: 0,
        size: geometry.size,
        scale: geometry.scale.x,
        location: (0, 0).into(),
    });
    server.take_output_update();
    let placement_id = window_id.clone();
    let dispatcher = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        move |event, server, runtime: &mut Runtime| {
            if runtime.validate_dmabuf {
                server
                    .prepare_dmabuf_imports(runtime.output.renderer())
                    .map_err(std::io::Error::other)?;
            }
            if server
                .window(&placement_id)
                .is_some_and(|window| window.is_mapped() && window.location().is_none())
            {
                server.place_window(&placement_id, (0, 0).into());
                server.take_output_update();
            }
            pointer::apply_host_cursor(server, runtime);
            if event.output_update || server.take_output_update() {
                runtime.output_updates += 1;
                if runtime.schedule.request_update() {
                    runtime.output.window().request_redraw();
                }
            }
            Ok(PostAction::Continue)
        },
    );
    event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    runtime.wayland = Some(dispatcher.clone());
    let before_redraw = runtime.redraws;
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert_eq!(client.probe.configures.len(), 2);
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    let first_hint = Arc::new(AtomicBool::new(false));
    let later_hint = Arc::new(AtomicBool::new(false));
    surface.frame(&client.queue.handle(), first_hint.clone());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 4, 1);
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert_eq!(runtime.output_updates, 2);
    wait_for_redraw(&mut event_loop, &mut runtime, before_redraw);
    let remapped = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), (0, 0).into(), 1.0.into())
        .unwrap();
    let frame = render_scene(&mut runtime, &remapped, clear);
    let callbacks = dispatcher
        .as_source_ref()
        .server()
        .capture_frame_callbacks(&id, &frame.states);
    // Keep the frame admitted while the event loop processes a later commit.
    // Its callback must remain queued when this frame is eventually paced.
    surface.frame(&client.queue.handle(), later_hint.clone());
    surface.commit();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert_eq!(runtime.output_updates, 3);
    assert!(!first_hint.load(Ordering::Relaxed));
    assert!(!later_hint.load(Ordering::Relaxed));
    let before_pacing = runtime.redraws;
    let remapped = retire_scene(&mut event_loop, &mut runtime, frame.sync, remapped);
    assert!(frame.submitted);
    // GPU retirement releases admission; a separate host redraw permits the
    // next update. Neither event is presentation feedback.
    wait_for_redraw(&mut event_loop, &mut runtime, before_pacing);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(1)),
        1
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert_eq!(
        runtime.output_updates, 3,
        "roundtrip incorrectly requested output work"
    );
    assert!(first_hint.load(Ordering::Relaxed));
    assert!(!later_hint.load(Ordering::Relaxed));
    keyboard::check(
        &mut event_loop,
        &mut runtime,
        &mut client,
        &dispatcher,
        &window_id,
    );
    let pointer_buffer = pointer::check(
        &mut event_loop,
        &mut runtime,
        &mut client,
        &dispatcher,
        &window_id,
        &surface,
        &xdg,
    );
    if std::env::var_os("AFAR_TEST_INTERACTION_INPUT").is_some() {
        interaction::check(
            &mut event_loop,
            &mut runtime,
            &mut client,
            &dispatcher,
            &window_id,
            (&surface, &xdg, &toplevel),
        );
    }
    popup::check(
        &mut event_loop,
        &mut runtime,
        &mut client,
        &dispatcher,
        &window_id,
        &xdg,
    );
    input_method::check(&mut event_loop, &mut runtime, &dispatcher, &window_id);
    if std::env::var_os("AFAR_TEST_DATA_DEVICE_INPUT").is_some() {
        data_device::check(
            &mut event_loop,
            &mut runtime,
            &mut client,
            &dispatcher,
            &window_id,
        );
    }
    appearance::check(runtime.output.renderer());
    window_mode::check(&mut event_loop, &mut runtime, &dispatcher);
    scaling::check(&mut event_loop, &mut runtime, &dispatcher, &window_id);
    dmabuf::check(&mut event_loop, &mut runtime, &dispatcher, &window_id);
    syncobj::check(&mut event_loop, &mut runtime, &dispatcher, &window_id);
    if let Some(executable) = std::env::var_os("AFAR_KITTY_EXECUTABLE") {
        native_client::check(
            &mut event_loop,
            &mut runtime,
            &dispatcher,
            &window_id,
            &executable,
        );
    }
    if let Some(executable) = std::env::var_os("AFAR_XWAYLAND_EXECUTABLE") {
        x11_client::check(
            &mut event_loop,
            &mut runtime,
            &dispatcher,
            &executable,
            &mut client,
        );
    }
    output::check(
        &mut event_loop,
        &mut runtime,
        &mut client,
        &dispatcher,
        &window_id,
    );
    let held_surface = dispatcher
        .as_source_ref()
        .server()
        .surface(&id)
        .unwrap()
        .clone();
    let mut retiring_texture = with_renderer_surface_state(&held_surface, |state| {
        state.texture(context.clone()).unwrap().clone()
    })
    .unwrap();
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .close_window(&window_id)
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert!(client.probe.closed);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .window(&window_id)
            .unwrap()
            .is_mapped()
    );
    let updates_before_destroy = runtime.output_updates;
    toplevel.destroy();
    xdg.destroy();
    surface.destroy();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert_eq!(runtime.output_updates, updates_before_destroy + 1);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .keyboard_focus()
            .is_none()
    );
    assert!(!client.probe.keyboard.focused);
    assert!(!client.probe.pointer.focused);
    assert!(runtime.host_cursor_visible);
    assert!(!later_hint.load(Ordering::Relaxed));
    assert_eq!(dispatcher.as_source_ref().server().surfaces().len(), 0);
    let clear_scene = Vec::new();
    let closing = render_scene(&mut runtime, &clear_scene, clear);
    assert!(closing.submitted);
    assert!(!runtime.schedule.request_update());
    runtime
        .output
        .handle_event(&WinitEvent::CloseRequested, &mut runtime.schedule);
    let geometry = runtime.output.geometry();
    runtime.output.handle_event(
        &WinitEvent::Resized {
            size: (geometry.size.w + 96, geometry.size.h).into(),
            scale_factor: geometry.scale.x,
        },
        &mut runtime.schedule,
    );
    let clear_scene = retire_scene(&mut event_loop, &mut runtime, closing.sync, clear_scene);
    drop(clear_scene);
    assert!(!runtime.schedule.resume());
    assert!(!runtime.schedule.begin_frame());
    assert!(!runtime.schedule.request_update());
    drop(remapped);
    assert!(
        retiring_texture.is_unique_reference(),
        "destroyed surface retained its private GPU cache"
    );
    drop(retiring_texture);
    drop(held_surface);
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    assert_eq!(releases.load(Ordering::Relaxed), 2);
    buffer.destroy();
    pointer_buffer.destroy();
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_secs(2), &mut runtime)
            .unwrap()
    });
    dispatcher
        .as_source_mut()
        .server_mut()
        .clear_render_cache(runtime.output.renderer())
        .unwrap();
    dispatcher.as_source_mut().server_mut().shutdown().unwrap();
    runtime.wayland.take();
    drop(event_loop);
    drop(dispatcher);
    framebuffer::check(&mut runtime.output);
    drop(runtime);
    println!(
        "passed: pointer routing, grabs, scroll and cursor pixels, keyboard seat, explicit focus, activation and key cleanup, managed two-client placement, stacking and hit targets, xdg-shell toplevel handshake, remap and close, SHM GPU pixels, targeted renderer cache eviction, offscreen buffer-age preservation, single-frame admission, asynchronous completion, host resize while in flight, failed-draw recovery, callback snapshot pacing, idle, injected zero-size suspend/resume and close, protocol-driven redraw and teardown"
    );
}
