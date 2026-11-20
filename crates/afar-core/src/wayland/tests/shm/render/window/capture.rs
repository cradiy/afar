use super::*;
use std::{os::unix::fs::FileExt, time::Duration};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1 as toplevel_sources,
        ext_image_capture_source_v1 as source,
        ext_output_image_capture_source_manager_v1 as sources,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as manager,
        ext_image_copy_capture_session_v1 as session,
    },
};

mod cursor;
mod gpu;
mod multi_output;
mod toplevel;

#[derive(Default)]
struct Globals {
    source: Option<sources::ExtOutputImageCaptureSourceManagerV1>,
    manager: Option<manager::ExtImageCopyCaptureManagerV1>,
    output: Option<wayland_client::protocol::wl_output::WlOutput>,
    toplevel: Option<toplevel_sources::ExtForeignToplevelImageCaptureSourceManagerV1>,
}
type Global = Arc<Mutex<Globals>>;
#[derive(Default)]
struct Captured {
    sizes: Vec<(u32, u32)>,
    ready: usize,
    failed: Vec<frame::FailureReason>,
    damage: Vec<(i32, i32, i32, i32)>,
    stopped: usize,
    stamp: Option<Duration>,
}
type Log = Arc<Mutex<Captured>>;
impl Dispatch<wl_registry::WlRegistry, Global> for Probe {
    fn event(
        _: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        global: &Global,
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = e
        {
            let mut global = global.lock().unwrap();
            match interface.as_str() {
                "ext_output_image_capture_source_manager_v1" => {
                    global.source = Some(r.bind(name, 1, q, ()))
                }
                "ext_image_copy_capture_manager_v1" => {
                    global.manager = Some(r.bind(name, 1, q, ()))
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    global.toplevel = Some(r.bind(name, 1, q, ()))
                }
                "wl_output" => global.output = Some(r.bind(name, 4, q, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: sources::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(Probe: toplevel_sources::ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(Probe: manager::ExtImageCopyCaptureManagerV1);
delegate_noop!(Probe: source::ExtImageCaptureSourceV1);
impl Dispatch<session::ExtImageCopyCaptureSessionV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &session::ExtImageCopyCaptureSessionV1,
        e: session::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match e {
            session::Event::BufferSize { width, height } => log.sizes.push((width, height)),
            session::Event::Stopped => log.stopped += 1,
            _ => (),
        }
    }
}
impl Dispatch<frame::ExtImageCopyCaptureFrameV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &frame::ExtImageCopyCaptureFrameV1,
        e: frame::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match e {
            frame::Event::Ready => log.ready += 1,
            frame::Event::Failed { reason } => log.failed.push(reason.into_result().unwrap()),
            frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => log.damage.push((x, y, width, height)),
            frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                log.stamp = Some(Duration::new(
                    (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo),
                    tv_nsec,
                ))
            }
            _ => (),
        }
    }
}
fn configuration(size: (i32, i32)) -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: size.into(),
        refresh_millihertz: 60000,
        location: (0, 0).into(),
        scale: 1.,
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration((4, 4)));
    server.enable_output_capture();
    server
}
struct Capturer {
    client: TestClient,
    globals: Global,
}
impl Capturer {
    fn new(server: &mut WaylandServer) -> Self {
        let (a, b) = UnixStream::pair().unwrap();
        let mut client = TestClient::from_sockets(server, a, b);
        let globals = Global::default();
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        Self { client, globals }
    }
    fn session(
        &mut self,
        server: &mut WaylandServer,
    ) -> (
        source::ExtImageCaptureSourceV1,
        session::ExtImageCopyCaptureSessionV1,
        Log,
    ) {
        let g = self.globals.lock().unwrap();
        let q = self.client.queue.handle();
        let source = g
            .source
            .as_ref()
            .unwrap()
            .create_source(g.output.as_ref().unwrap(), &q, ());
        let log = Log::default();
        let session = g.manager.as_ref().unwrap().create_session(
            &source,
            manager::Options::empty(),
            &q,
            log.clone(),
        );
        drop(g);
        self.client.sync(server);
        (source, session, log)
    }
    fn frame(
        &mut self,
        server: &mut WaylandServer,
        session: &session::ExtImageCopyCaptureSessionV1,
        log: &Log,
        size: (i32, i32),
    ) -> (frame::ExtImageCopyCaptureFrameV1, TestBuffer) {
        let buffer = self.client.buffer(size.0, size.1, wl_shm::Format::Argb8888);
        let frame = self.capture(
            server,
            session,
            log,
            &buffer.proxy,
            &[(0, 0, size.0, size.1)],
        );
        (frame, buffer)
    }
    fn capture(
        &mut self,
        server: &mut WaylandServer,
        session: &session::ExtImageCopyCaptureSessionV1,
        log: &Log,
        buffer: &wl_buffer::WlBuffer,
        damage: &[(i32, i32, i32, i32)],
    ) -> frame::ExtImageCopyCaptureFrameV1 {
        let frame = session.create_frame(&self.client.queue.handle(), log.clone());
        frame.attach_buffer(buffer);
        for &(x, y, width, height) in damage {
            frame.damage_buffer(x, y, width, height);
        }
        frame.capture();
        self.client.sync(server);
        frame
    }
}
fn bytes(buffer: &TestBuffer) -> Vec<u8> {
    let mut bytes = vec![0; buffer.file.metadata().unwrap().len() as usize];
    buffer.file.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}
#[test]
fn output_damage_tracks_each_session_and_updates_alternating_shm_buffers() {
    let mut server = server();
    let identity = server.output_identity().unwrap();
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let initial = 0xff202020;
    let image = scene::solid(&app, (4, 4), initial);
    window.map(&mut app, &mut server, &image);
    server.place_window(&window.id(&server, &app), (0, 0).into());
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut canvas = scene::Canvas::new((4, 4), (0, 0), 1.);
    let mut sample = |server: &mut WaylandServer| {
        let elements = server
            .scene_render_elements(&mut renderer, Some(&identity), (0, 0).into(), 1.0.into())
            .unwrap();
        server.update_capture_damage(&identity, &elements, Color32F::BLACK);
        canvas
            .draw(server)
            .0
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>()
    };
    let mut pixels = [initial; 16];
    let mut commit = |app: &mut TestClient, server: &mut WaylandServer, x: i32, y: i32, pixel| {
        pixels[(y * 4 + x) as usize] = pixel;
        let buffer = app.buffer(4, 4, wl_shm::Format::Xrgb8888);
        write_pixels(&buffer.file, 0, &pixels);
        window.surface.attach(Some(&buffer.proxy), 0, 0);
        window.surface.damage_buffer(x, y, 1, 1);
        window.surface.commit();
        app.sync(server);
        buffer
    };
    let complete = |server: &mut WaylandServer, request, pixels: &[u8]| {
        server
            .complete_output_capture(request, pixels, Transform::Normal, Duration::from_secs(10))
            .unwrap();
    };

    let mut peer = Capturer::new(&mut server);
    let (_source, fast, fast_log) = peer.session(&mut server);
    let (_other_source, slow, slow_log) = peer.session(&mut server);
    let (fast_file, pool) = peer.client.pool(112);
    fast_file.write_all_at(&[0x55; 112], 0).unwrap();
    let fast_buffer = pool.create_buffer(
        8,
        4,
        4,
        24,
        wl_shm::Format::Argb8888,
        &peer.client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    let first = peer.capture(&mut server, &fast, &fast_log, &fast_buffer, &[(0, 0, 4, 4)]);
    let (other_first, _) = peer.frame(&mut server, &slow, &slow_log, (4, 4));
    let initial_frame = sample(&mut server);
    let queued = server.take_output_captures(&identity);
    assert_eq!(queued.len(), 2);
    for request in queued {
        complete(&mut server, request, &initial_frame);
    }
    peer.client.sync(&mut server);
    for log in [&fast_log, &slow_log] {
        assert_eq!(
            std::mem::take(&mut log.lock().unwrap().damage),
            [(0, 0, 4, 4)]
        );
    }
    first.destroy();
    other_first.destroy();

    let (waiting, waiting_buffer) = peer.frame(&mut server, &fast, &fast_log, (4, 4));
    sample(&mut server);
    assert!(!server.output_capture_pending(&identity));
    assert!(server.take_output_captures(&identity).is_empty());
    assert_eq!(fast_log.lock().unwrap().ready, 1);

    let a = commit(&mut app, &mut server, 3, 3, 0xffff0000);
    let first_change = sample(&mut server);
    let mut queued = server.take_output_captures(&identity);
    assert_eq!(queued.len(), 1);
    let in_flight = queued.pop().unwrap();
    let _b = commit(&mut app, &mut server, 0, 1, 0xff00ff00);
    a.proxy.destroy();
    let latest_frame = sample(&mut server);
    complete(&mut server, in_flight, &first_change);
    peer.client.sync(&mut server);
    assert_eq!(
        std::mem::take(&mut fast_log.lock().unwrap().damage),
        [(3, 3, 1, 1)]
    );
    assert_eq!(bytes(&waiting_buffer), first_change);
    waiting.destroy();

    // The older padded buffer missed the first change. A canary between the
    // two changed pixels detects an unintended full copy or bounding-box copy.
    let canary = 8 + 2 * 24 + 2 * 4;
    fast_file.write_all_at(&[0xaa; 4], canary as u64).unwrap();
    let _fast_next = peer.capture(
        &mut server,
        &fast,
        &fast_log,
        &fast_buffer,
        &[(3, 3, i32::MAX, i32::MAX)],
    );
    let (_slow_next, slow_buffer) = peer.frame(&mut server, &slow, &slow_log, (4, 4));
    let queued = server.take_output_captures(&identity);
    assert_eq!(queued.len(), 2);
    for request in queued {
        complete(&mut server, request, &latest_frame);
    }
    peer.client.sync(&mut server);
    assert_eq!(fast_log.lock().unwrap().damage, [(0, 1, 1, 1)]);
    let mut slow_damage = slow_log.lock().unwrap().damage.clone();
    slow_damage.sort_unstable();
    assert_eq!(slow_damage, [(0, 1, 1, 1), (3, 3, 1, 1)]);
    let mut expected = [0x55; 112];
    let (rows, _) = expected[8..].as_chunks_mut::<24>();
    let (pixels, _) = latest_frame.as_chunks::<16>();
    for (row, pixels) in rows.iter_mut().zip(pixels) {
        row[..16].copy_from_slice(pixels);
    }
    expected[canary..canary + 4].fill(0xaa);
    let mut actual = [0; 112];
    fast_file.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(bytes(&slow_buffer), latest_frame);
}

#[test]
fn public_capture_frames_survive_parent_resource_destruction() {
    let mut server = server();
    let mut peer = Capturer::new(&mut server);
    let (source, session, log) = peer.session(&mut server);
    let (_frame, buffer) = peer.frame(&mut server, &session, &log, (4, 4));
    source.destroy();
    session.destroy();
    peer.client.sync(&mut server);
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    assert_eq!(bytes(&buffer), [0; 64]);
    server
        .complete_output_capture(
            request,
            &[0x24; 64],
            Transform::Normal,
            Duration::from_secs(10),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), [0x24; 64]);
    let log = log.lock().unwrap();
    assert_eq!(log.ready, 1);
    assert!(log.failed.is_empty());
    assert_eq!(log.stamp, Some(Duration::from_secs(10)));
}
#[test]
fn revocation_stops_orphaned_inflight_captures_even_after_the_backend_resumes() {
    for reason in 0..5 {
        let mut server = server();
        let mut peer = Capturer::new(&mut server);
        let (source, session, log) = peer.session(&mut server);
        let (_frame, buffer) = peer.frame(&mut server, &session, &log, (4, 4));
        let request = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        source.destroy();
        session.destroy();
        peer.client.sync(&mut server);
        match reason {
            0 => {
                server.set_rendering_active(false);
                server.set_rendering_active(true);
            }
            1 => {
                server.fail_output_power(&server.output_identity().unwrap(), false);
                server.fail_output_power(&server.output_identity().unwrap(), true);
            }
            2 => {
                server.remove_output(&server.output_identity().unwrap());
                server.publish_output(OutputDescription::nested(), configuration((4, 4)));
            }
            3 => {
                server.disable_output_capture();
                server.enable_output_capture();
            }
            4 => {
                server.enable_session_lock();
                let mut locker = session_lock::Locker::new(&mut server);
                locker.map(&mut server);
                locker.confirm(&mut server);
                locker.unlock(&mut server);
            }
            _ => unreachable!(),
        }
        server
            .complete_output_capture(
                request,
                &[0x24; 64],
                Transform::Normal,
                Duration::from_secs(10),
            )
            .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0; 64], "reason {reason}");
        let log = log.lock().unwrap();
        assert_eq!(log.ready, 0);
        assert_eq!(
            log.failed,
            [frame::FailureReason::Stopped],
            "reason {reason}"
        );
    }
}
#[test]
fn output_resize_rejects_old_buffers_and_aborted_requests_do_not_block_replacement_frames() {
    for inflight in [false, true] {
        let mut server = server();
        let mut peer = Capturer::new(&mut server);
        let (_source, session, log) = peer.session(&mut server);
        let (old, buffer) = peer.frame(&mut server, &session, &log, (4, 4));
        let request = inflight.then(|| {
            server
                .output_identity()
                .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
                .pop()
                .unwrap()
        });
        server.configure_output(&server.output_identity().unwrap(), configuration((8, 6)));
        if let Some(request) = request {
            server
                .complete_output_capture(
                    request,
                    &[0x24; 64],
                    Transform::Normal,
                    Duration::from_secs(10),
                )
                .unwrap();
        }
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0; 64]);
        assert_eq!(
            log.lock().unwrap().failed,
            [frame::FailureReason::BufferConstraints]
        );
        assert_eq!(log.lock().unwrap().sizes.last(), Some(&(8, 6)));
        old.destroy();
        peer.client.sync(&mut server);
        let (aborted, _) = peer.frame(&mut server, &session, &log, (8, 6));
        aborted.destroy();
        peer.client.sync(&mut server);
        assert!(
            !server
                .output_identity()
                .is_some_and(|identity| server.output_capture_pending(&identity))
        );
        let (_next, buffer) = peer.frame(&mut server, &session, &log, (8, 6));
        let request = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        server
            .complete_output_capture(
                request,
                &[0x42; 192],
                Transform::Normal,
                Duration::from_secs(11),
            )
            .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0x42; 192]);
        assert_eq!(log.lock().unwrap().ready, 1);
    }
}
