use super::*;
use crate::backend::OutputCapture;
use crate::wayland::{CaptureDmabufCapabilities, OutputConfiguration, OutputDescription};
use smithay::backend::{
    allocator::{
        Fourcc, Modifier,
        dmabuf::{Dmabuf, DmabufFlags},
    },
    input::InputTime,
    renderer::sync::SyncPoint,
};
use wayland_client::{WEnum, protocol::wl_output};
use wayland_protocols_wlr::export_dmabuf::v1::client::{
    zwlr_export_dmabuf_frame_v1 as frame, zwlr_export_dmabuf_manager_v1 as manager,
};

#[derive(Default)]
struct Globals {
    manager: Option<manager::ZwlrExportDmabufManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
}
type SharedGlobals = Arc<Mutex<Globals>>;

#[derive(Debug)]
struct Header {
    size: (u32, u32),
    format: u32,
    modifier: u64,
    planes: u32,
    flags: u32,
}
struct Plane {
    fd: std::os::fd::OwnedFd,
    size: u32,
    offset: u32,
    stride: u32,
    plane: u32,
}
#[derive(Default)]
struct Events {
    order: Vec<&'static str>,
    header: Option<Header>,
    objects: Vec<Plane>,
    ready: Vec<Duration>,
    cancelled: Vec<frame::CancelReason>,
}
type Log = Arc<Mutex<Events>>;

impl Dispatch<wl_registry::WlRegistry, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &SharedGlobals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut globals = globals.lock().unwrap();
            match interface.as_str() {
                "zwlr_export_dmabuf_manager_v1" => {
                    assert_eq!(version, 1);
                    globals.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => globals
                    .outputs
                    .push(registry.bind(name, version.min(4), qh, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: manager::ZwlrExportDmabufManagerV1);
impl Dispatch<frame::ZwlrExportDmabufFrameV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &frame::ZwlrExportDmabufFrameV1,
        event: frame::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            frame::Event::Frame {
                width,
                height,
                offset_x,
                offset_y,
                buffer_flags,
                flags,
                format,
                mod_high,
                mod_low,
                num_objects,
            } => {
                assert!(log.order.is_empty(), "frame description was not first");
                assert_eq!((offset_x, offset_y), (0, 0));
                assert_eq!(
                    flags,
                    WEnum::Unknown(0),
                    "exclusive frames must not require an extra client copy"
                );
                log.header = Some(Header {
                    size: (width, height),
                    format,
                    modifier: (u64::from(mod_high) << 32) | u64::from(mod_low),
                    planes: num_objects,
                    flags: buffer_flags,
                });
                log.order.push("frame");
            }
            frame::Event::Object {
                index,
                fd,
                size,
                offset,
                stride,
                plane_index,
            } => {
                assert_eq!(index as usize, log.objects.len());
                log.objects.push(Plane {
                    fd,
                    size,
                    offset,
                    stride,
                    plane: plane_index,
                });
                log.order.push("object");
            }
            frame::Event::Ready {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                assert_eq!(
                    log.objects.len(),
                    log.header.as_ref().unwrap().planes as usize
                );
                assert!(tv_nsec < 1_000_000_000);
                log.ready.push(Duration::new(
                    (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo),
                    tv_nsec,
                ));
                log.order.push("ready");
            }
            frame::Event::Cancel {
                reason: WEnum::Value(reason),
            } => {
                log.cancelled.push(reason);
                log.order.push("cancel");
            }
            _ => panic!("unexpected export event: {event:?}"),
        }
    }
}

fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (6, 6).into(),
        location: (100, 50).into(),
        scale: 1.5,
        refresh_millihertz: 60_000,
    }
}
fn bind(client: &mut TestClient, server: &mut WaylandServer) -> SharedGlobals {
    let globals = SharedGlobals::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(server);
    globals
}
fn server(
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
) -> (WaylandServer, TestClient, SharedGlobals) {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    server.enable_output_capture();
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    assert!(
        globals.lock().unwrap().manager.is_none(),
        "export advertised without allocation capabilities"
    );
    server.enable_capture_dmabuf(CaptureDmabufCapabilities::from_renderer(renderer).unwrap());
    client.sync(&mut server);
    client.sync(&mut server);
    assert!(globals.lock().unwrap().manager.is_some());
    (server, client, globals)
}
fn request(
    client: &mut TestClient,
    server: &mut WaylandServer,
    globals: &SharedGlobals,
    cursor: bool,
) -> (frame::ZwlrExportDmabufFrameV1, Log) {
    let log = Log::default();
    let globals = globals.lock().unwrap();
    let frame = globals.manager.as_ref().unwrap().capture_output(
        i32::from(cursor),
        globals.outputs.last().unwrap(),
        &client.queue.handle(),
        log.clone(),
    );
    drop(globals);
    client.sync(server);
    (frame, log)
}
fn prepare(
    server: &mut WaylandServer,
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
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
fn finish(
    mut capture: OutputCapture,
    sync: SyncPoint,
    server: &mut WaylandServer,
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
) {
    sync.wait().unwrap();
    capture.gpu_ready();
    assert!(
        capture
            .completed(server, renderer, Duration::new((1 << 32) + 9, 123_456_789))
            .is_none()
    );
    server.flush().unwrap();
}
fn buffer(log: &Log) -> Dmabuf {
    let log = log.lock().unwrap();
    let header = log.header.as_ref().unwrap();
    assert_eq!(header.size, (6, 6));
    assert_eq!(header.format, Fourcc::Argb8888 as u32);
    let mut builder = Dmabuf::builder(
        (6, 6),
        Fourcc::Argb8888,
        Modifier::from(header.modifier),
        DmabufFlags::from_bits(header.flags).unwrap(),
    );
    for (index, plane) in log.objects.iter().enumerate() {
        assert_eq!(
            rustix::fs::seek(&plane.fd, rustix::fs::SeekFrom::End(0)).unwrap(),
            u64::from(plane.size)
        );
        assert!(plane.size >= plane.offset + plane.stride * 6);
        assert_eq!(plane.plane as usize, index);
        assert!(builder.add_plane(plane.fd.try_clone().unwrap(), plane.offset, plane.stride,));
    }
    builder.build().unwrap()
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; real Wayland export events, GPU pixels and imported DMA-BUFs"]
fn native_export_dmabuf_delivers_fenced_isolated_pixels_metadata_and_optional_cursor_after_manager_destruction()
 {
    use super::screencopy::dmabuf::{allocator, read};
    let (mut graphics, _) = allocator();
    let renderer = graphics.renderer();
    renderer.upscale_filter(TextureFilter::Nearest).unwrap();
    renderer.downscale_filter(TextureFilter::Nearest).unwrap();
    let (mut server, mut client, globals) = server(renderer);
    let mut app = TestClient::connect(&mut server);
    let native = Native::new(&app);
    let image = app.buffer(4, 4, wl_shm::Format::Argb8888);
    write_pixels(
        &image.file,
        0,
        &[vec![0xffff0000; 8], vec![0xff0000ff; 8]].concat(),
    );
    native.map(&mut app, &mut server, &image);
    server.place_window(&native.id(&server, &app), (100, 50).into());
    let (pointer, _) = pointer::bind(&mut app, &mut server);
    server.pointer_motion((101., 51.).into(), InputTime::now());
    app.sync(&mut server);
    let cursor = app.create_surface();
    let white = app.buffer(1, 1, wl_shm::Format::Argb8888);
    write_pixels(&white.file, 0, &[0xffffffff]);
    pointer.set_cursor(
        server.state.pointer.last_enter().unwrap().into(),
        Some(&cursor),
        0,
        0,
    );
    white.attach(&cursor);
    cursor.commit();
    app.sync(&mut server);
    let (plain_frame, plain) = request(&mut client, &mut server, &globals, false);
    let (cursor_frame, painted) = request(&mut client, &mut server, &globals, true);
    let (capture, sync) = prepare(&mut server, renderer);
    globals.lock().unwrap().manager.as_ref().unwrap().destroy();
    client.sync(&mut server);
    for log in [&plain, &painted] {
        assert!(
            log.lock().unwrap().order.is_empty(),
            "FDs escaped before fenced completion"
        );
    }
    finish(capture, sync, &mut server, renderer);
    client.sync(&mut server);
    let mut plain_buffer = buffer(&plain);
    let mut painted_buffer = buffer(&painted);
    let pixels = read(renderer, &mut plain_buffer);
    let expected: Vec<_> = (0..36)
        .flat_map(|index| {
            if index < 18 {
                0xffff0000u32
            } else {
                0xff0000ff
            }
            .to_ne_bytes()
        })
        .collect();
    assert_eq!(
        pixels, expected,
        "wrong output origin, scale or vertical orientation"
    );
    let painted_pixels = read(renderer, &mut painted_buffer);
    assert_ne!(painted_pixels, pixels);
    assert!(
        painted_pixels
            .as_chunks::<4>()
            .0
            .contains(&0xffffffffu32.to_ne_bytes())
    );
    for log in [&plain, &painted] {
        let log = log.lock().unwrap();
        assert_eq!(log.order.first(), Some(&"frame"));
        assert_eq!(log.order.last(), Some(&"ready"));
        assert_eq!(log.ready, [Duration::new((1 << 32) + 9, 123_456_789)]);
        assert!(log.cancelled.is_empty());
    }
    plain_frame.destroy();
    cursor_frame.destroy();
    client.sync(&mut server);
    // Importing and writing an old export must not modify another export or the desktop source.
    let mut target = renderer.bind(&mut plain_buffer).unwrap();
    let mut draw = renderer
        .render(&mut target, (6, 6).into(), Transform::Normal)
        .unwrap();
    draw.clear(
        Color32F::new(0., 1., 0., 1.),
        &[Rectangle::from_size((6, 6).into())],
    )
    .unwrap();
    draw.finish().unwrap().wait().unwrap();
    drop(target);
    assert_eq!(read(renderer, &mut painted_buffer), painted_pixels);
    let rebound = bind(&mut client, &mut server);
    let (_next, next) = request(&mut client, &mut server, &rebound, false);
    let (capture, sync) = prepare(&mut server, renderer);
    finish(capture, sync, &mut server, renderer);
    client.sync(&mut server);
    assert_eq!(read(renderer, &mut buffer(&next)), expected);
    assert_eq!(
        read(renderer, &mut plain_buffer),
        vec![0xff00ff00u32; 36]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>()
    );
    assert!(
        !server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity))
    );
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; in-flight revocation with actual GPU copies and Wayland lifecycle"]
fn native_export_dmabuf_revokes_inflight_frames_without_sending_fds_after_lock_resize_suspend_or_producer_loss()
 {
    use super::screencopy::dmabuf::allocator;
    let (mut graphics, _) = allocator();
    let renderer = graphics.renderer();
    for kind in [
        "lock",
        "resize",
        "output",
        "suspend",
        "producer",
        "destroy",
        "disconnect",
    ] {
        let (mut server, mut client, globals) = server(renderer);
        server.enable_session_lock();
        let (frame, log) = request(&mut client, &mut server, &globals, false);
        let (capture, sync) = prepare(&mut server, renderer);
        assert!(log.lock().unwrap().order.is_empty());
        match kind {
            "lock" => {
                let mut locker = session_lock::Locker::new(&mut server);
                locker.map(&mut server);
                locker.confirm(&mut server);
                locker.unlock(&mut server);
            }
            "resize" => {
                let mut larger = configuration();
                larger.size = (8, 8).into();
                server.configure_output(&server.output_identity().unwrap(), larger);
                server.configure_output(&server.output_identity().unwrap(), configuration());
            }
            "output" => {
                server.remove_output(&server.output_identity().unwrap());
                server.publish_output(OutputDescription::nested(), configuration());
            }
            "suspend" => {
                server.set_rendering_active(false);
                server.set_rendering_active(true);
            }
            "producer" => {
                let capabilities = server.state.capture_dmabuf.clone().unwrap();
                server.disable_output_capture();
                server.enable_output_capture();
                server.enable_capture_dmabuf(capabilities);
            }
            "destroy" => {
                frame.destroy();
                client.sync(&mut server);
            }
            "disconnect" => client.disconnect(&mut server),
            _ => unreachable!(),
        }
        finish(capture, sync, &mut server, renderer);
        if kind != "disconnect" {
            client.sync(&mut server);
        }
        let log = log.lock().unwrap();
        assert!(
            log.header.is_none() && log.objects.is_empty() && log.ready.is_empty(),
            "revoked {kind} export leaked pixel FDs"
        );
        if !matches!(kind, "destroy" | "disconnect") {
            assert_eq!(
                log.cancelled,
                [if kind == "resize" {
                    frame::CancelReason::Resizing
                } else if kind == "output" {
                    frame::CancelReason::Permanent
                } else {
                    frame::CancelReason::Temporary
                }],
                "wrong terminal event for {kind}"
            );
        }
        drop(log);
        assert!(
            !server
                .output_identity()
                .is_some_and(|identity| server.output_capture_pending(&identity))
        );
        if !matches!(kind, "destroy" | "disconnect") {
            let (_retry, retry) = request(&mut client, &mut server, &globals, false);
            let (capture, sync) = prepare(&mut server, renderer);
            finish(capture, sync, &mut server, renderer);
            client.sync(&mut server);
            let retry = retry.lock().unwrap();
            assert_eq!(
                retry.ready.len(),
                1,
                "restored {kind} source did not recover"
            );
            assert!(retry.cancelled.is_empty());
        }
    }
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; per-client backpressure and cancellation on real Wayland connections"]
fn native_export_dmabuf_limits_pending_allocations_and_releases_cancelled_or_disconnected_client_capacity()
 {
    use super::screencopy::dmabuf::allocator;
    let (mut graphics, _) = allocator();
    let (mut server, mut client, globals) = server(graphics.renderer());
    let mut frames = Vec::new();
    for _ in 0..4 {
        let (frame, log) = request(&mut client, &mut server, &globals, false);
        assert!(log.lock().unwrap().order.is_empty());
        frames.push(frame);
    }
    let (_limited, limited) = request(&mut client, &mut server, &globals, false);
    assert_eq!(
        limited.lock().unwrap().cancelled,
        [frame::CancelReason::Temporary]
    );
    frames.pop().unwrap().destroy();
    client.sync(&mut server);
    let (_replaced, replaced) = request(&mut client, &mut server, &globals, false);
    assert!(replaced.lock().unwrap().order.is_empty());
    let mut other = TestClient::connect(&mut server);
    let other_globals = bind(&mut other, &mut server);
    let (_independent, independent) = request(&mut other, &mut server, &other_globals, false);
    assert!(
        independent.lock().unwrap().order.is_empty(),
        "one client exhausted another's quota"
    );
    client.disconnect(&mut server);
    // Dropping an unsubmitted producer request must terminate, rather than strand, its frame.
    drop(
        server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity)),
    );
    other.sync(&mut server);
    assert_eq!(
        independent.lock().unwrap().cancelled,
        [frame::CancelReason::Temporary]
    );
    assert!(
        !server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity))
    );
}
