use super::*;
use wayland_client::protocol::wl_output;
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1 as frame, zwlr_screencopy_manager_v1 as manager,
};

pub(super) mod dmabuf;
mod gpu;
mod multi_output;

struct Globals {
    version: u32,
    manager: Option<manager::ZwlrScreencopyManagerV1>,
    output: Option<wl_output::WlOutput>,
}
type Global = Arc<Mutex<Globals>>;
#[derive(Debug, Default)]
struct Events {
    dma: Option<(u32, u32, u32)>,
    layout: Option<(u32, u32, u32)>,
    order: Vec<&'static str>,
    damage: Vec<(u32, u32, u32, u32)>,
    stamp: Option<Duration>,
}
type Log = Arc<Mutex<Events>>;
impl Dispatch<wl_registry::WlRegistry, Global> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &Global,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut globals = globals.lock().unwrap();
            match interface.as_str() {
                "zwlr_screencopy_manager_v1" => {
                    assert_eq!(version, 3);
                    globals.manager = Some(registry.bind(name, globals.version, queue, ()));
                }
                "wl_output" => globals.output = Some(registry.bind(name, 4, queue, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: manager::ZwlrScreencopyManagerV1);
impl Dispatch<frame::ZwlrScreencopyFrameV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &frame::ZwlrScreencopyFrameV1,
        event: frame::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            frame::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                assert_eq!(format.into_result().unwrap(), wl_shm::Format::Argb8888);
                log.layout = Some((width, height, stride));
                log.order.push("buffer");
            }
            frame::Event::BufferDone => log.order.push("buffer_done"),
            frame::Event::Flags { flags } => {
                assert!(flags.into_result().unwrap().is_empty());
                log.order.push("flags");
            }
            frame::Event::Ready {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                log.stamp = Some(Duration::new(
                    (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo),
                    tv_nsec,
                ));
                log.order.push("ready");
            }
            frame::Event::Failed => log.order.push("failed"),
            frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                log.damage.push((x, y, width, height));
                log.order.push("damage");
            }
            frame::Event::LinuxDmabuf {
                format,
                width,
                height,
            } => {
                log.dma = Some((format, width, height));
                log.order.push("linux_dmabuf");
            }
            event => panic!("unexpected screencopy event: {event:?}"),
        }
    }
}
fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 6).into(),
        scale: 1.,
        refresh_millihertz: 60000,
        location: (30, 20).into(),
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    server.publish_output(OutputDescription::nested(), configuration());
    server.enable_screencopy();
    server
}
struct Capturer {
    client: TestClient,
    globals: Global,
}
impl Capturer {
    fn new(server: &mut WaylandServer, version: u32) -> Self {
        let mut client = TestClient::connect(server);
        let globals = Arc::new(Mutex::new(Globals {
            version,
            manager: None,
            output: None,
        }));
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), globals.clone());
        client.sync(server);
        Self { client, globals }
    }
    fn frame(
        &mut self,
        server: &mut WaylandServer,
        region: Option<(i32, i32, i32, i32)>,
        cursor: bool,
    ) -> (frame::ZwlrScreencopyFrameV1, Log) {
        let globals = self.globals.lock().unwrap();
        let manager = globals.manager.as_ref().unwrap();
        let output = globals.output.as_ref().unwrap();
        let log = Log::default();
        let queue = self.client.queue.handle();
        let frame = match region {
            Some((x, y, width, height)) => manager.capture_output_region(
                i32::from(cursor),
                output,
                x,
                y,
                width,
                height,
                &queue,
                log.clone(),
            ),
            None => manager.capture_output(i32::from(cursor), output, &queue, log.clone()),
        };
        drop(globals);
        self.client.sync(server);
        (frame, log)
    }
    fn copy(
        &mut self,
        server: &mut WaylandServer,
        frame: &frame::ZwlrScreencopyFrameV1,
        log: &Log,
        damage: bool,
    ) -> TestBuffer {
        let (width, height, _) = log.lock().unwrap().layout.unwrap();
        let buffer = self
            .client
            .buffer(width as i32, height as i32, wl_shm::Format::Argb8888);
        if damage {
            frame.copy_with_damage(&buffer.proxy);
        } else {
            frame.copy(&buffer.proxy);
        }
        self.client.sync(server);
        buffer
    }
}
fn bytes(buffer: &TestBuffer) -> Vec<u8> {
    let mut bytes = vec![0; buffer.file.metadata().unwrap().len() as usize];
    buffer.file.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}
fn complete(server: &mut WaylandServer) {
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    server
        .complete_output_capture(
            request,
            &[0x24; 192],
            Transform::Normal,
            Duration::new((1 << 32) + 42, 1234),
        )
        .unwrap();
}

#[test]
fn screencopy_versions_clip_scaled_regions_copy_pixels_and_outlive_the_manager() {
    for version in 1..=3 {
        let mut server = server();
        server.configure_output(
            &server.output_identity().unwrap(),
            OutputConfiguration {
                scale: 1.5,
                ..configuration()
            },
        );
        let mut peer = Capturer::new(&mut server, version);
        let (frame, log) = peer.frame(&mut server, Some((-1, 1, 4, 2)), true);
        assert_eq!(log.lock().unwrap().layout, Some((5, 3, 20)));
        let buffer = peer.copy(&mut server, &frame, &log, false);
        peer.globals
            .lock()
            .unwrap()
            .manager
            .take()
            .unwrap()
            .destroy();
        peer.client.sync(&mut server);
        let request = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        assert!(request.paint_cursor());
        let pixels: Vec<u8> = (0u8..192).collect();
        server
            .complete_output_capture(
                request,
                &pixels,
                Transform::Normal,
                Duration::new((1 << 32) + 42, 1234),
            )
            .unwrap();
        peer.client.sync(&mut server);
        let expected: Vec<_> = pixels[64..84]
            .iter()
            .chain(&pixels[96..116])
            .chain(&pixels[128..148])
            .copied()
            .collect();
        assert_eq!(bytes(&buffer), expected);
        let log = log.lock().unwrap();
        let expected = if version == 3 {
            vec!["buffer", "buffer_done", "flags", "ready"]
        } else {
            vec!["buffer", "flags", "ready"]
        };
        assert_eq!(log.order, expected);
        assert_eq!(log.stamp, Some(Duration::new((1 << 32) + 42, 1234)));
    }
}

#[test]
fn screencopy_rejects_empty_regions_and_retired_output_resources() {
    let mut server = server();
    let mut peer = Capturer::new(&mut server, 3);
    for region in [
        (0, 0, 0, 2),
        (0, 0, 2, -1),
        (i32::MAX, 0, i32::MAX, 2),
        (i32::MIN, 0, i32::MAX, 2),
    ] {
        let (_, log) = peer.frame(&mut server, Some(region), false);
        assert_eq!(log.lock().unwrap().order, ["failed"]);
    }
    let old_output = peer.globals.lock().unwrap().output.clone().unwrap();
    server.remove_output(&server.output_identity().unwrap());
    server.publish_output(OutputDescription::nested(), configuration());
    let log = Log::default();
    let frame = peer
        .globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .capture_output(0, &old_output, &peer.client.queue.handle(), log.clone());
    peer.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().order, ["failed"]);
    frame.destroy();
    let (current, log) = peer.frame(&mut server, Some((-1, -1, i32::MAX, i32::MAX)), false);
    let buffer = peer.copy(&mut server, &current, &log, false);
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), [0x24; 192]);
}

#[test]
fn screencopy_damage_is_clipped_to_the_requested_region_and_keeps_updates_during_readback() {
    let mut server = server();
    let mut peer = Capturer::new(&mut server, 3);
    let mut application = TestClient::connect(&mut server);
    let window = Native::new(&application);
    let image = scene::solid(&application, (4, 4), 0xffff0000);
    window.map(&mut application, &mut server, &image);
    server.place_window(&window.id(&server, &application), (30, 20).into());
    let mut renderer = PixmanRenderer::new().unwrap();
    let observe = |server: &mut WaylandServer, renderer: &mut PixmanRenderer| {
        let elements = server
            .scene_render_elements(renderer, None, (30, 20).into(), 1.0.into())
            .unwrap();
        server.update_capture_damage(
            &server.output_identity().unwrap(),
            &elements,
            Color32F::new(0., 0., 0., 1.),
        );
    };
    let region = Some((2, 1, 4, 4));
    let (first, log) = peer.frame(&mut server, region, false);
    let _buffer = peer.copy(&mut server, &first, &log, true);
    observe(&mut server, &mut renderer);
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().damage, [(0, 0, 4, 4)]);
    first.destroy();
    let (waiting, waiting_log) = peer.frame(&mut server, region, false);
    let _buffer = peer.copy(&mut server, &waiting, &waiting_log, true);
    observe(&mut server, &mut renderer);
    assert!(
        !server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity)),
        "capture requests must not damage an idle scene"
    );
    assert!(
        server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .is_empty()
    );
    let mut pixels = [0xffff0000; 16];
    let mut previous = image;
    let mut damage = |application: &mut TestClient,
                      server: &mut WaylandServer,
                      renderer: &mut PixmanRenderer,
                      (x, y, w, h): (i32, i32, i32, i32)| {
        for row in pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .skip(y as usize)
            .take(h as usize)
        {
            for pixel in &mut row[x as usize..(x + w) as usize] {
                *pixel ^= 0x00ffffff;
            }
        }
        let buffer = application.buffer(4, 4, wl_shm::Format::Xrgb8888);
        write_pixels(&buffer.file, 0, &pixels);
        window.surface.attach(Some(&buffer.proxy), 0, 0);
        window.surface.damage_buffer(x, y, w, h);
        window.surface.commit();
        application.sync(server);
        observe(server, renderer);
        std::mem::replace(&mut previous, buffer).proxy.destroy();
    };
    damage(&mut application, &mut server, &mut renderer, (0, 0, 1, 1));
    let identity = server.output_identity().unwrap();
    assert!(!server.output_capture_pending(&identity));
    assert!(server.take_output_captures(&identity).is_empty());
    damage(&mut application, &mut server, &mut renderer, (1, 1, 2, 2));
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    damage(&mut application, &mut server, &mut renderer, (3, 3, 1, 1));
    server
        .complete_output_capture(
            request,
            &[0x42; 192],
            Transform::Normal,
            Duration::from_secs(20),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert_eq!(waiting_log.lock().unwrap().order.last(), Some(&"ready"));
    assert_eq!(waiting_log.lock().unwrap().damage, [(0, 0, 1, 2)]);
    let (next, log) = peer.frame(&mut server, region, false);
    let _buffer = peer.copy(&mut server, &next, &log, true);
    assert!(
        server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity)),
        "new damage during readback belongs to the next capture"
    );
    damage(&mut application, &mut server, &mut renderer, (2, 1, 1, 1));
    complete(&mut server);
    peer.client.sync(&mut server);
    let mut regions = log.lock().unwrap().damage.clone();
    regions.sort_unstable();
    assert_eq!(regions, [(0, 0, 1, 1), (1, 2, 1, 1)]);

    // A reader that falls behind retained history still receives a usable image.
    for _ in 0..40 {
        damage(&mut application, &mut server, &mut renderer, (0, 0, 1, 1));
    }
    let (next, log) = peer.frame(&mut server, region, false);
    let _buffer = peer.copy(&mut server, &next, &log, true);
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().damage, [(0, 0, 4, 4)]);
}

#[test]
fn client_cursor_motion_only_completes_captures_that_include_the_cursor() {
    use smithay::backend::input::InputTime;

    let mut server = server();
    let identity = server.output_identity().unwrap();
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let desktop = scene::solid(&app, (8, 6), 0xff101010);
    window.map(&mut app, &mut server, &desktop);
    server.place_window(&window.id(&server, &app), configuration().location);

    let (pointer, events) = pointer::bind(&mut app, &mut server);
    server.pointer_motion((31., 21.).into(), InputTime::now());
    app.sync(&mut server);
    let serial = pointer::take(&events)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Enter(_, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    let cursor = app.create_surface();
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    let image = scene::solid(&app, (1, 1), 0xffff0000);
    image.attach(&cursor);
    cursor.commit();
    app.sync(&mut server);

    let mut renderer = PixmanRenderer::new().unwrap();
    let mut observe = |server: &mut WaylandServer| {
        let elements = server
            .scene_render_elements(
                &mut renderer,
                Some(&identity),
                configuration().location,
                1.0.into(),
            )
            .unwrap();
        server.update_capture_damage(&identity, &elements, Color32F::BLACK);
    };
    let mut peer = Capturer::new(&mut server, 3);
    for overlay in [false, true] {
        let (frame, log) = peer.frame(&mut server, None, overlay);
        let _buffer = peer.copy(&mut server, &frame, &log, false);
        observe(&mut server);
        complete(&mut server);
        peer.client.sync(&mut server);
        assert_eq!(log.lock().unwrap().order.last(), Some(&"ready"));
        frame.destroy();
        peer.client.sync(&mut server);
    }

    let (plain, plain_log) = peer.frame(&mut server, None, false);
    let _plain_buffer = peer.copy(&mut server, &plain, &plain_log, true);
    observe(&mut server);
    assert!(!server.output_capture_pending(&identity));

    // The overlay's manager is still live even between frame requests.
    assert!(server.capture_cursor_active(&identity));
    server.pointer_motion((35., 23.).into(), InputTime::now());
    observe(&mut server);
    assert!(!server.output_capture_pending(&identity));
    let (overlay, overlay_log) = peer.frame(&mut server, None, true);
    let _overlay_buffer = peer.copy(&mut server, &overlay, &overlay_log, true);
    complete(&mut server);
    peer.client.sync(&mut server);
    let mut regions = overlay_log.lock().unwrap().damage.clone();
    regions.sort_unstable();
    assert_eq!(regions, [(1, 1, 1, 1), (5, 3, 1, 1)]);
    assert!(!plain_log.lock().unwrap().order.contains(&"ready"));

    cursor.attach(None, 0, 0);
    cursor.commit();
    app.sync(&mut server);
    let (overlay, overlay_log) = peer.frame(&mut server, None, true);
    let _overlay_buffer = peer.copy(&mut server, &overlay, &overlay_log, true);
    observe(&mut server);
    complete(&mut server);
    peer.client.sync(&mut server);
    let damage = &overlay_log.lock().unwrap().damage;
    assert!(
        damage
            .iter()
            .any(|&(x, y, width, height)| x <= 5 && y <= 3 && x + width > 5 && y + height > 3),
        "hiding the cursor must damage its former position"
    );
    assert!(!plain_log.lock().unwrap().order.contains(&"ready"));

    let changed = scene::solid(&app, (8, 6), 0xff202020);
    changed.attach(&window.surface);
    window.surface.commit();
    app.sync(&mut server);
    observe(&mut server);
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(plain_log.lock().unwrap().order.last(), Some(&"ready"));
}

#[test]
fn screencopy_revokes_waiting_and_inflight_buffers_across_output_and_session_changes() {
    for reason in 0..6 {
        for inflight in [false, true] {
            let mut server = server();
            let mut peer = Capturer::new(&mut server, 3);
            let (frame, log) = peer.frame(&mut server, None, false);
            let buffer = peer.copy(&mut server, &frame, &log, true);
            let request = inflight.then(|| {
                server
                    .output_identity()
                    .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
                    .pop()
                    .unwrap()
            });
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
                    server.publish_output(OutputDescription::nested(), configuration());
                }
                3 => {
                    server.configure_output(
                        &server.output_identity().unwrap(),
                        OutputConfiguration {
                            scale: 1.5,
                            ..configuration()
                        },
                    );
                }
                4 => {
                    server.disable_screencopy();
                    server.enable_screencopy();
                }
                5 => {
                    let _lock = session_lock::Locker::new(&mut server);
                }
                _ => unreachable!(),
            }
            if let Some(request) = request {
                server
                    .complete_output_capture(
                        request,
                        &[0x42; 192],
                        Transform::Normal,
                        Duration::from_secs(20),
                    )
                    .unwrap();
            }
            peer.client.sync(&mut server);
            assert_eq!(
                bytes(&buffer),
                [0; 192],
                "reason {reason}, inflight {inflight}"
            );
            assert_eq!(
                log.lock()
                    .unwrap()
                    .order
                    .iter()
                    .filter(|event| **event == "failed")
                    .count(),
                1
            );
            assert!(
                !server
                    .output_identity()
                    .is_some_and(|identity| server.output_capture_pending(&identity))
            );
        }
    }
}

#[test]
fn screencopy_cancels_destroyed_and_abandoned_frames_and_bounds_each_clients_pending_work() {
    let mut server = server();
    let mut peer = Capturer::new(&mut server, 3);
    let (frame, log) = peer.frame(&mut server, None, false);
    let buffer = peer.copy(&mut server, &frame, &log, false);
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    drop(request);
    peer.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().order.last(), Some(&"failed"));
    assert_eq!(bytes(&buffer), [0; 192]);
    let (frame, log) = peer.frame(&mut server, None, false);
    let _buffer = peer.copy(&mut server, &frame, &log, false);
    frame.destroy();
    peer.client.sync(&mut server);
    assert!(
        server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .is_empty()
    );
    let mut frames = Vec::new();
    for _ in 0..64 {
        frames.push(peer.frame(&mut server, None, false).0);
    }
    let (_, rejected) = peer.frame(&mut server, None, false);
    assert_eq!(rejected.lock().unwrap().order, ["failed"]);
    let mut other = Capturer::new(&mut server, 3);
    let (_, accepted) = other.frame(&mut server, None, false);
    assert_eq!(accepted.lock().unwrap().layout, Some((8, 6, 32)));
    peer.client.disconnect(&mut server);
    assert!(
        !server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity))
    );
}

#[test]
fn screencopy_rejects_invalid_buffers_and_reuse_without_harming_other_clients() {
    for reuse in [false, true] {
        let mut server = server();
        let mut healthy = Capturer::new(&mut server, 3);
        let mut peer = Capturer::new(&mut server, 3);
        let (frame, _) = peer.frame(&mut server, None, false);
        let buffer = peer
            .client
            .buffer(if reuse { 8 } else { 7 }, 6, wl_shm::Format::Argb8888);
        frame.copy(&buffer.proxy);
        if reuse {
            frame.copy_with_damage(&buffer.proxy);
        }
        peer.client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            peer.client
                .queue
                .blocking_dispatch(&mut peer.client.probe)
                .is_err()
        );
        let error = peer.client.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, "zwlr_screencopy_frame_v1");
        assert_eq!(
            error.code,
            if reuse {
                frame::Error::AlreadyUsed
            } else {
                frame::Error::InvalidBuffer
            } as u32
        );
        let (frame, log) = healthy.frame(&mut server, None, false);
        let buffer = healthy.copy(&mut server, &frame, &log, false);
        complete(&mut server);
        healthy.client.sync(&mut server);
        assert_eq!(bytes(&buffer), [0x24; 192]);
    }
}
