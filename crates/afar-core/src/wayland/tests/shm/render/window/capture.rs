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
        let frame = session.create_frame(&self.client.queue.handle(), log.clone());
        frame.attach_buffer(&buffer.proxy);
        frame.damage_buffer(0, 0, size.0, size.1);
        frame.capture();
        self.client.sync(server);
        (frame, buffer)
    }
}
fn bytes(buffer: &TestBuffer) -> Vec<u8> {
    let mut bytes = vec![0; buffer.file.metadata().unwrap().len() as usize];
    buffer.file.read_exact_at(&mut bytes, 0).unwrap();
    bytes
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
