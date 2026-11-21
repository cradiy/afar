use super::*;
use crate::backend::{DeviceRenderer, OutputCapture};
use smithay::{
    backend::{
        allocator::{
            Allocator, Buffer as _, Fourcc, Modifier,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBufferFlags},
        },
        renderer::{Bind, ExportMem, gles::GlesRenderer, sync::SyncPoint},
    },
    reexports::gbm::Device,
    utils::DeviceFd,
};
use std::{fs::OpenOptions, os::fd::OwnedFd};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1 as toplevel_sources,
        ext_output_image_capture_source_manager_v1 as sources,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1 as image, ext_image_copy_capture_manager_v1 as images,
        ext_image_copy_capture_session_v1 as session,
    },
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as manager,
};

#[derive(Default)]
struct ExtGlobals {
    sources: Option<sources::ExtOutputImageCaptureSourceManagerV1>,
    manager: Option<images::ExtImageCopyCaptureManagerV1>,
    output: Option<wl_output::WlOutput>,
    toplevel: Option<toplevel_sources::ExtForeignToplevelImageCaptureSourceManagerV1>,
}
type ExtGlobal = Arc<Mutex<ExtGlobals>>;
#[derive(Default)]
struct ExtEvents {
    size: Option<(u32, u32)>,
    dma: Option<(u32, Vec<u64>)>,
    device: Option<Vec<u8>>,
    done: usize,
    ready: usize,
    failed: usize,
}
type ExtLog = Arc<Mutex<ExtEvents>>;
impl Dispatch<wl_registry::WlRegistry, ExtGlobal> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &ExtGlobal,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            let mut globals = globals.lock().unwrap();
            match interface.as_str() {
                "ext_output_image_capture_source_manager_v1" => {
                    globals.sources = Some(registry.bind(name, 1, queue, ()))
                }
                "ext_image_copy_capture_manager_v1" => {
                    globals.manager = Some(registry.bind(name, 1, queue, ()))
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    globals.toplevel = Some(registry.bind(name, 1, queue, ()))
                }
                "wl_output" => globals.output = Some(registry.bind(name, 4, queue, ())),
                _ => (),
            }
        }
    }
}
impl Dispatch<session::ExtImageCopyCaptureSessionV1, ExtLog> for Probe {
    fn event(
        _: &mut Self,
        _: &session::ExtImageCopyCaptureSessionV1,
        event: session::Event,
        log: &ExtLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            session::Event::BufferSize { width, height } => log.size = Some((width, height)),
            session::Event::DmabufDevice { device } => log.device = Some(device),
            session::Event::DmabufFormat { format, modifiers } => {
                log.dma = Some((
                    format,
                    modifiers
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .map(|bytes| u64::from_ne_bytes(*bytes))
                        .collect(),
                ))
            }
            session::Event::Done => log.done += 1,
            _ => (),
        }
    }
}
impl Dispatch<image::ExtImageCopyCaptureFrameV1, ExtLog> for Probe {
    fn event(
        _: &mut Self,
        _: &image::ExtImageCopyCaptureFrameV1,
        event: image::Event,
        log: &ExtLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            image::Event::Ready => log.ready += 1,
            image::Event::Failed { .. } => log.failed += 1,
            _ => (),
        }
    }
}

type DmaGlobal = Arc<Mutex<Option<manager::ZwpLinuxDmabufV1>>>;
impl Dispatch<wl_registry::WlRegistry, DmaGlobal> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        global: &DmaGlobal,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_linux_dmabuf_v1"
        {
            *global.lock().unwrap() = Some(registry.bind(name, version, queue, ()));
        }
    }
}
delegate_noop!(Probe: manager::ZwpLinuxDmabufV1);
delegate_noop!(Probe: params::ZwpLinuxBufferParamsV1);

pub(in super::super) fn client_buffer(
    client: &mut TestClient,
    server: &mut WaylandServer,
    renderer: &mut GlesRenderer,
    dma: &Dmabuf,
) -> wl_buffer::WlBuffer {
    let global = DmaGlobal::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), global.clone());
    client.sync(server);
    let manager = global.lock().unwrap().as_ref().unwrap().clone();
    let params = manager.create_params(&client.queue.handle(), ());
    let modifier: u64 = dma.format().modifier.into();
    for (index, ((fd, offset), stride)) in dma
        .handles()
        .zip(dma.offsets())
        .zip(dma.strides())
        .enumerate()
    {
        params.add(
            fd,
            index as u32,
            offset,
            stride,
            (modifier >> 32) as u32,
            modifier as u32,
        );
    }
    let proxy = params.create_immed(
        dma.size().w,
        dma.size().h,
        dma.format().code as u32,
        params::Flags::empty(),
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    params.destroy();
    client.sync_with(|| {
        server.dispatch().unwrap();
        server.prepare_dmabuf_imports(renderer).unwrap();
        server.flush().unwrap();
    });
    proxy
}

pub(in super::super) fn allocator() -> (DeviceRenderer, GbmAllocator<File>) {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(std::env::var_os("AFAR_TEST_RENDER_NODE").unwrap())
        .unwrap();
    let graphics =
        DeviceRenderer::new(DeviceFd::from(OwnedFd::from(file.try_clone().unwrap()))).unwrap();
    let allocator = GbmAllocator::new(Device::new(file).unwrap(), GbmBufferFlags::RENDERING);
    (graphics, allocator)
}

pub(in super::super) fn allocate(
    allocator: &mut GbmAllocator<File>,
    size: (i32, i32),
    modifier: Modifier,
) -> Dmabuf {
    allocator
        .create_buffer(size.0 as u32, size.1 as u32, Fourcc::Argb8888, &[modifier])
        .unwrap()
        .export()
        .unwrap()
}

pub(in super::super) fn read(renderer: &mut GlesRenderer, dma: &mut Dmabuf) -> Vec<u8> {
    let size = dma.size();
    let target = renderer.bind(dma).unwrap();
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size((size.w, size.h).into()),
            Fourcc::Argb8888,
        )
        .unwrap();
    renderer.map_texture(&mapping).unwrap().to_vec()
}

pub(super) fn prepare(
    server: &mut WaylandServer,
    renderer: &mut GlesRenderer,
) -> (OutputCapture, SyncPoint) {
    let mut sync = SyncPoint::signaled();
    let capture_output = server.output_identity().unwrap();
    let windows = server.sample_window_captures(&capture_output, renderer, None);
    let capture = OutputCapture::prepare(
        server,
        &capture_output,
        renderer,
        Color32F::new(0., 0., 0., 1.),
        windows,
        crate::backend::CursorScene {
            named: None,
            tablets: &[],
            image: None,
        },
        &mut sync,
    )
    .unwrap();
    (capture, sync)
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; uses a headless GPU context without DRM master"]
fn native_screencopy_negotiates_dma_and_preserves_shm_on_non_linear_backends() {
    let (mut graphics, mut allocator) = allocator();
    let renderer = graphics.renderer();
    let mut server = server();
    server.enable_dmabuf(
        crate::wayland::DmabufCapabilities::from_renderer(renderer, graphics_node(renderer))
            .unwrap(),
    );
    let capabilities = crate::wayland::CaptureDmabufCapabilities::from_renderer(renderer).unwrap();
    let modifier = capabilities.format.modifier;
    server.enable_capture_dmabuf(capabilities);
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let source = app.buffer(8, 6, wl_shm::Format::Argb8888);
    write_pixels(
        &source.file,
        0,
        &(0..48)
            .map(|index| if index < 16 { 0xffff0000 } else { 0xff00ff00 })
            .collect::<Vec<_>>(),
    );
    window.map(&mut app, &mut server, &source);
    server.place_window(&window.id(&server, &app), (30, 20).into());
    let mut peer = Capturer::new(&mut server, 3);
    if modifier != Modifier::Linear {
        let (frame, log) = peer.frame(&mut server, None, false);
        assert!(
            log.lock().unwrap().dma.is_none(),
            "wlr-screencopy cannot advertise non-linear modifiers"
        );
        let buffer = peer.copy(&mut server, &frame, &log, false);
        let (mut capture, sync) = prepare(&mut server, renderer);
        sync.wait().unwrap();
        capture.gpu_ready();
        assert!(
            capture
                .completed(&mut server, renderer, Duration::from_secs(10))
                .is_none()
        );
        peer.client.sync(&mut server);
        assert_eq!(log.lock().unwrap().order.last(), Some(&"ready"));
        assert_eq!(&bytes(&buffer)[..4], &0xffff0000u32.to_ne_bytes());
        println!("wlr-screencopy verified SHM-only on non-linear backend {modifier:?}");
        return;
    }
    for region in [None, Some((2, 1, 3, 2))] {
        let (frame, log) = peer.frame(&mut server, region, false);
        let (width, height, _) = log.lock().unwrap().layout.unwrap();
        assert_eq!(
            log.lock().unwrap().dma,
            Some((Fourcc::Argb8888 as u32, width, height))
        );
        assert_eq!(
            log.lock().unwrap().order,
            ["buffer", "linux_dmabuf", "buffer_done"]
        );
        let mut dma = allocate(&mut allocator, (width as i32, height as i32), modifier);
        let proxy = client_buffer(&mut peer.client, &mut server, renderer, &dma);
        frame.copy(&proxy);
        peer.client.sync(&mut server);
        let (shm, shm_log) = peer.frame(&mut server, region, false);
        let buffer = peer.copy(&mut server, &shm, &shm_log, false);
        let (mut capture, sync) = prepare(&mut server, renderer);
        peer.client.sync(&mut server);
        assert!(!log.lock().unwrap().order.contains(&"ready"));
        sync.wait().unwrap();
        capture.gpu_ready();
        assert!(
            capture
                .completed(&mut server, renderer, Duration::from_secs(10))
                .is_none()
        );
        peer.client.sync(&mut server);
        assert_eq!(
            read(renderer, &mut dma),
            bytes(&buffer),
            "region {region:?}"
        );
        assert_eq!(log.lock().unwrap().order.last(), Some(&"ready"));
        assert_eq!(log.lock().unwrap().stamp, Some(Duration::from_secs(10)));
        frame.destroy();
        shm.destroy();
        proxy.destroy();
    }
    let mut invalid = Capturer::new(&mut server, 3);
    let (wrong, _) = invalid.frame(&mut server, None, false);
    let wrong_size = allocate(&mut allocator, (7, 6), modifier);
    let buffer = client_buffer(&mut invalid.client, &mut server, renderer, &wrong_size);
    wrong.copy(&buffer);
    invalid.client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(
        invalid
            .client
            .queue
            .blocking_dispatch(&mut invalid.client.probe)
            .is_err()
    );
    assert_eq!(
        invalid.client.connection.protocol_error().unwrap().code,
        frame::Error::InvalidBuffer as u32
    );
    let (frame, log) = peer.frame(&mut server, None, false);
    let dma = allocate(&mut allocator, (8, 6), modifier);
    let proxy = client_buffer(&mut peer.client, &mut server, renderer, &dma);
    frame.copy(&proxy);
    peer.client.sync(&mut server);
    let (mut capture, sync) = prepare(&mut server, renderer);
    server.set_rendering_active(false);
    sync.wait().unwrap();
    capture.gpu_ready();
    assert!(
        capture
            .completed(&mut server, renderer, Duration::from_secs(20))
            .is_none()
    );
    peer.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().order.last(), Some(&"failed"));
    assert!(!log.lock().unwrap().order.contains(&"ready"));
}

pub(in super::super) fn graphics_node(renderer: &GlesRenderer) -> smithay::backend::drm::DrmNode {
    smithay::backend::egl::EGLDevice::device_for_display(renderer.egl_context().display())
        .unwrap()
        .try_get_render_node()
        .unwrap()
        .unwrap()
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; uses a headless GPU context without DRM master"]
fn native_image_copy_dma_advertises_constraints_and_completes_after_parent_destruction() {
    use smithay::backend::renderer::{Frame, Renderer};
    let (mut graphics, mut allocator) = allocator();
    let renderer = graphics.renderer();
    let mut server = server();
    server.enable_output_capture();
    let node = graphics_node(renderer);
    server
        .enable_dmabuf(crate::wayland::DmabufCapabilities::from_renderer(renderer, node).unwrap());
    let capabilities = crate::wayland::CaptureDmabufCapabilities::from_renderer(renderer).unwrap();
    let modifier = capabilities.format.modifier;
    server.enable_capture_dmabuf(capabilities);
    let mut peer = TestClient::connect(&mut server);
    let globals = ExtGlobal::default();
    peer.connection
        .display()
        .get_registry(&peer.queue.handle(), globals.clone());
    peer.sync(&mut server);
    let globals = globals.lock().unwrap();
    let log = ExtLog::default();
    let source = globals.sources.as_ref().unwrap().create_source(
        globals.output.as_ref().unwrap(),
        &peer.queue.handle(),
        (),
    );
    let session = globals.manager.as_ref().unwrap().create_session(
        &source,
        images::Options::empty(),
        &peer.queue.handle(),
        log.clone(),
    );
    drop(globals);
    peer.sync(&mut server);
    {
        let log = log.lock().unwrap();
        assert_eq!(log.size, Some((8, 6)));
        assert_eq!(
            log.dma,
            Some((Fourcc::Argb8888 as u32, vec![modifier.into()]))
        );
        assert_eq!(log.device, Some(node.dev_id().to_ne_bytes().to_vec()));
        assert_eq!(log.done, 1);
    }
    let mut dma = allocate(&mut allocator, (8, 6), modifier);
    {
        let mut target = renderer.bind(&mut dma).unwrap();
        let mut frame = renderer
            .render(&mut target, (8, 6).into(), Transform::Normal)
            .unwrap();
        frame
            .clear(
                Color32F::new(1., 0., 1., 1.),
                &[Rectangle::from_size((8, 6).into())],
            )
            .unwrap();
        frame.finish().unwrap().wait().unwrap();
    }
    let proxy = client_buffer(&mut peer, &mut server, renderer, &dma);
    let frame = session.create_frame(&peer.queue.handle(), log.clone());
    frame.attach_buffer(&proxy);
    frame.damage_buffer(0, 0, 8, 6);
    frame.capture();
    peer.sync(&mut server);
    source.destroy();
    session.destroy();
    peer.sync(&mut server);
    let (mut capture, sync) = prepare(&mut server, renderer);
    peer.sync(&mut server);
    assert_eq!(log.lock().unwrap().ready, 0);
    sync.wait().unwrap();
    capture.gpu_ready();
    assert!(
        capture
            .completed(&mut server, renderer, Duration::from_secs(10))
            .is_none()
    );
    peer.sync(&mut server);
    let log = log.lock().unwrap();
    assert_eq!((log.ready, log.failed), (1, 0));
    assert_eq!(
        read(renderer, &mut dma),
        [0xff000000u32.to_ne_bytes(); 48].concat()
    );
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; isolated window and output pixels through real GLES SHM and DMA-BUF captures"]
fn native_toplevel_capture_isolates_cropped_subsurface_pixels_from_overlapping_windows_in_shm_and_dma()
 {
    use crate::wayland::tests::foreign_toplevel::Watcher;
    use std::os::unix::fs::FileExt;
    let (mut graphics, mut allocator) = allocator();
    let renderer = graphics.renderer();
    let mut server = server();
    server.enable_output_capture();
    let node = graphics_node(renderer);
    server
        .enable_dmabuf(crate::wayland::DmabufCapabilities::from_renderer(renderer, node).unwrap());
    let capabilities = crate::wayland::CaptureDmabufCapabilities::from_renderer(renderer).unwrap();
    let modifier = capabilities.format.modifier;
    server.enable_capture_dmabuf(capabilities);
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let red = app.buffer(6, 4, wl_shm::Format::Argb8888);
    write_pixels(&red.file, 0, &[0xffff0000; 24]);
    window.xdg.set_window_geometry(1, 1, 4, 2);
    window.map(&mut app, &mut server, &red);
    let id = window.id(&server, &app);
    server.place_window(&id, (31, 21).into());
    let child = app.create_surface();
    let sub = app.subsurface(&child, &window.surface);
    sub.set_position(1, 1);
    let blue = app.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&blue.file, 0, &[0xff0000ff; 4]);
    blue.attach(&child);
    child.commit();
    window.surface.commit();
    app.sync(&mut server);
    let cover = Native::new(&app);
    let white = app.buffer(8, 6, wl_shm::Format::Argb8888);
    write_pixels(&white.file, 0, &[0xffffffff; 48]);
    cover.map(&mut app, &mut server, &white);
    let cover_id = cover.id(&server, &app);
    server.place_window(&cover_id, (30, 20).into());
    // A minimized window is absent from the output but retains its own capture content.
    assert!(server.set_window_minimized(&id, true));
    let mut peer = TestClient::connect(&mut server);
    let globals = ExtGlobal::default();
    peer.connection
        .display()
        .get_registry(&peer.queue.handle(), globals.clone());
    let handles = Watcher::bind(&peer);
    peer.sync(&mut server);
    peer.sync(&mut server);
    let globals = globals.lock().unwrap();
    let source = globals.toplevel.as_ref().unwrap().create_source(
        &handles.lock().unwrap().handles[0],
        &peer.queue.handle(),
        (),
    );
    let output = globals.sources.as_ref().unwrap().create_source(
        globals.output.as_ref().unwrap(),
        &peer.queue.handle(),
        (),
    );
    let log = ExtLog::default();
    let first = globals.manager.as_ref().unwrap().create_session(
        &source,
        images::Options::empty(),
        &peer.queue.handle(),
        log.clone(),
    );
    let second = globals.manager.as_ref().unwrap().create_session(
        &source,
        images::Options::PaintCursors,
        &peer.queue.handle(),
        log.clone(),
    );
    let output_session = globals.manager.as_ref().unwrap().create_session(
        &output,
        images::Options::empty(),
        &peer.queue.handle(),
        log.clone(),
    );
    drop(globals);
    peer.sync(&mut server);
    let shm = peer.buffer(4, 2, wl_shm::Format::Argb8888);
    let output_shm = peer.buffer(8, 6, wl_shm::Format::Argb8888);
    let mut dma = allocate(&mut allocator, (4, 2), modifier);
    let dma_buffer = client_buffer(&mut peer, &mut server, renderer, &dma);
    for (session, buffer, width, height) in [
        (&first, &shm.proxy, 4, 2),
        (&second, &dma_buffer, 4, 2),
        (&output_session, &output_shm.proxy, 8, 6),
    ] {
        let frame = session.create_frame(&peer.queue.handle(), log.clone());
        frame.attach_buffer(buffer);
        frame.damage_buffer(0, 0, width, height);
        frame.capture();
    }
    peer.sync(&mut server);
    source.destroy();
    first.destroy();
    second.destroy();
    peer.sync(&mut server);
    let (mut capture, sync) = prepare(&mut server, renderer);
    sync.wait().unwrap();
    capture.gpu_ready();
    assert!(
        capture
            .completed(&mut server, renderer, Duration::from_secs(10))
            .is_none()
    );
    peer.sync(&mut server);
    let expected = [
        0xff0000ffu32,
        0xff0000ff,
        0xffff0000,
        0xffff0000,
        0xff0000ff,
        0xff0000ff,
        0xffff0000,
        0xffff0000,
    ]
    .map(u32::to_ne_bytes)
    .concat();
    let mut actual = [0; 32];
    shm.file.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(actual.as_slice(), expected);
    assert_eq!(read(renderer, &mut dma), expected);
    let mut actual_output = [0; 192];
    output_shm
        .file
        .read_exact_at(&mut actual_output, 0)
        .unwrap();
    assert_eq!(
        actual_output.as_slice(),
        [0xffffffffu32.to_ne_bytes(); 48].concat()
    );
    let log = log.lock().unwrap();
    assert_eq!((log.ready, log.failed), (3, 0));
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; real GLES pixels with named and client cursors on a translated output"]
fn native_toplevel_capture_places_named_and_client_cursors_in_window_coordinates() {
    use crate::wayland::{SceneElement, tests::foreign_toplevel::Watcher};
    use smithay::backend::renderer::element::{
        Kind,
        memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
    };
    let (mut graphics, _allocator) = allocator();
    let renderer = graphics.renderer();
    for client_cursor in [false, true] {
        let mut server = server();
        server.enable_output_capture();
        let mut app = TestClient::connect(&mut server);
        let window = Native::new(&app);
        let red = app.buffer(6, 4, wl_shm::Format::Argb8888);
        write_pixels(&red.file, 0, &[0xffff0000; 24]);
        window.xdg.set_window_geometry(1, 1, 4, 2);
        window.map(&mut app, &mut server, &red);
        let id = window.id(&server, &app);
        server.place_window(&id, (31, 21).into());
        let (pointer, _) = super::super::pointer::bind(&mut app, &mut server);
        server.pointer_motion((32., 22.).into(), smithay::backend::input::InputTime::now());
        app.sync(&mut server);
        let yellow = 0xffffff00u32.to_ne_bytes();
        let memory = MemoryRenderBuffer::from_slice(
            &yellow,
            Fourcc::Argb8888,
            (1, 1),
            1,
            Transform::Normal,
            None,
        );
        let surface = app.create_surface();
        let cursor_image = app.buffer(1, 1, wl_shm::Format::Argb8888);
        if client_cursor {
            write_pixels(&cursor_image.file, 0, &[0xffffff00]);
            pointer.set_cursor(
                server.state.pointer.last_enter().unwrap().into(),
                Some(&surface),
                0,
                0,
            );
            cursor_image.attach(&surface);
            surface.commit();
            app.sync(&mut server);
        }
        let mut peer = TestClient::connect(&mut server);
        let globals = ExtGlobal::default();
        peer.connection
            .display()
            .get_registry(&peer.queue.handle(), globals.clone());
        let handles = Watcher::bind(&peer);
        peer.sync(&mut server);
        peer.sync(&mut server);
        let globals = globals.lock().unwrap();
        let source = globals.toplevel.as_ref().unwrap().create_source(
            &handles.lock().unwrap().handles[0],
            &peer.queue.handle(),
            (),
        );
        let log = ExtLog::default();
        let mut captures = Vec::new();
        for options in [images::Options::empty(), images::Options::PaintCursors] {
            let session = globals.manager.as_ref().unwrap().create_session(
                &source,
                options,
                &peer.queue.handle(),
                log.clone(),
            );
            let buffer = peer.buffer(4, 2, wl_shm::Format::Argb8888);
            let frame = session.create_frame(&peer.queue.handle(), log.clone());
            frame.attach_buffer(&buffer.proxy);
            frame.damage_buffer(0, 0, 4, 2);
            frame.capture();
            captures.push((session, frame, buffer));
        }
        drop(globals);
        peer.sync(&mut server);
        let capture_output = server.output_identity().unwrap();
        let mut sample = |server: &mut WaylandServer,
                          location: (f64, f64),
                          regions: &[Rectangle<_, _>]| {
            let named = (!client_cursor).then(|| {
                SceneElement::Cursor(
                    MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        location,
                        &memory,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    )
                    .unwrap(),
                )
            });
            let windows = server.sample_window_captures(&capture_output, renderer, named.as_ref());
            let mut sync = SyncPoint::signaled();
            let capture = OutputCapture::prepare(
                server,
                &capture_output,
                renderer,
                Color32F::BLACK,
                windows,
                crate::backend::CursorScene {
                    named: named.as_ref(),
                    tablets: &[],
                    image: None,
                },
                &mut sync,
            );
            if regions.is_empty() {
                assert!(
                    capture.is_none(),
                    "stationary cursor should not submit a capture"
                );
            } else {
                let mut capture = capture.unwrap();
                assert_eq!(capture.shm_readback_regions().collect::<Vec<_>>(), regions);
                sync.wait().unwrap();
                capture.gpu_ready();
                assert!(
                    capture
                        .completed(server, renderer, Duration::from_secs(10))
                        .is_none()
                );
            }
        };
        let full = Rectangle::from_size((4, 2).into());
        sample(&mut server, (2., 2.), &[full; 2]);
        peer.sync(&mut server);
        let mut pending = Vec::new();
        for (index, (session, frame, buffer)) in captures.iter().enumerate() {
            let mut expected = [0xffff0000u32; 8];
            if index == 1 {
                expected[5] = 0xffffff00;
            }
            assert_eq!(
                bytes(buffer),
                expected.map(u32::to_ne_bytes).concat(),
                "client cursor={client_cursor}, paint={index}"
            );
            frame.destroy();
            let next = session.create_frame(&peer.queue.handle(), log.clone());
            next.attach_buffer(&buffer.proxy);
            next.capture();
            pending.push(next);
        }
        peer.sync(&mut server);
        sample(&mut server, (2., 2.), &[]);
        server.take_output_update();
        server.pointer_motion((33., 22.).into(), smithay::backend::input::InputTime::now());
        assert!(server.take_output_update());
        sample(
            &mut server,
            (3., 2.),
            &[Rectangle::new((1, 1).into(), (2, 1).into())],
        );
        peer.sync(&mut server);
        let red_pixels = [0xffff0000u32; 8];
        let mut moved = red_pixels;
        moved[6] = 0xffffff00;
        assert_eq!(bytes(&captures[1].2), moved.map(u32::to_ne_bytes).concat());
        assert_eq!(
            bytes(&captures[0].2),
            red_pixels.map(u32::to_ne_bytes).concat()
        );
        assert_eq!(log.lock().unwrap().ready, 3);

        pending[1].destroy();
        let after_leave = captures[1]
            .0
            .create_frame(&peer.queue.handle(), log.clone());
        after_leave.attach_buffer(&captures[1].2.proxy);
        after_leave.capture();
        peer.sync(&mut server);
        server.pointer_motion((37., 24.).into(), smithay::backend::input::InputTime::now());
        sample(&mut server, (7., 4.), &[full]);
        peer.sync(&mut server);
        assert_eq!(
            bytes(&captures[1].2),
            red_pixels.map(u32::to_ne_bytes).concat()
        );
        let log = log.lock().unwrap();
        assert_eq!((log.ready, log.failed), (4, 0));
    }
}
