use super::*;
use smithay::backend::{input::InputTime, renderer::Color32F};
use wayland_client::protocol::wl_pointer;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_cursor_session_v1 as cursor;

mod multi_output;

#[derive(Debug, PartialEq)]
enum Event {
    Enter,
    Leave,
    Position(i32, i32),
    Hotspot(i32, i32),
    Ready,
}
#[derive(Clone, Default)]
struct CursorLog {
    frames: Log,
    events: Arc<Mutex<Vec<Event>>>,
}
impl Dispatch<cursor::ExtImageCopyCaptureCursorSessionV1, CursorLog> for Probe {
    fn event(
        _: &mut Self,
        _: &cursor::ExtImageCopyCaptureCursorSessionV1,
        event: cursor::Event,
        log: &CursorLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.events.lock().unwrap().push(match event {
            cursor::Event::Enter => Event::Enter,
            cursor::Event::Leave => Event::Leave,
            cursor::Event::Position { x, y } => Event::Position(x, y),
            cursor::Event::Hotspot { x, y } => Event::Hotspot(x, y),
            _ => unreachable!(),
        });
    }
}
impl Dispatch<frame::ExtImageCopyCaptureFrameV1, CursorLog> for Probe {
    fn event(
        probe: &mut Self,
        frame: &frame::ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        log: &CursorLog,
        connection: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let ready = matches!(&event, frame::Event::Ready);
        <Self as Dispatch<frame::ExtImageCopyCaptureFrameV1, Log>>::event(
            probe,
            frame,
            event,
            &log.frames,
            connection,
            queue,
        );
        if ready {
            log.events.lock().unwrap().push(Event::Ready);
        }
    }
}
struct CursorSession {
    cursor: cursor::ExtImageCopyCaptureCursorSessionV1,
    image: session::ExtImageCopyCaptureSessionV1,
    pointer: wl_pointer::WlPointer,
    log: CursorLog,
}
fn session(
    peer: &mut Capturer,
    server: &mut WaylandServer,
    source: &source::ExtImageCaptureSourceV1,
) -> CursorSession {
    let (pointer, _) = pointer::bind(&mut peer.client, server);
    let log = CursorLog::default();
    let cursor = peer
        .globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .create_pointer_cursor_session(source, &pointer, &peer.client.queue.handle(), log.clone());
    let image = cursor.get_capture_session(&peer.client.queue.handle(), log.frames.clone());
    peer.client.sync(server);
    CursorSession {
        cursor,
        image,
        pointer,
        log,
    }
}
fn output_source(peer: &Capturer) -> source::ExtImageCaptureSourceV1 {
    let globals = peer.globals.lock().unwrap();
    globals.source.as_ref().unwrap().create_source(
        globals.output.as_ref().unwrap(),
        &peer.client.queue.handle(),
        (),
    )
}
fn frame(
    peer: &mut Capturer,
    server: &mut WaylandServer,
    session: &CursorSession,
    size: (i32, i32),
) -> (frame::ExtImageCopyCaptureFrameV1, TestBuffer) {
    let buffer = peer.client.buffer(size.0, size.1, wl_shm::Format::Argb8888);
    let frame = session
        .image
        .create_frame(&peer.client.queue.handle(), session.log.clone());
    frame.attach_buffer(&buffer.proxy);
    frame.damage_buffer(0, 0, size.0, size.1);
    frame.capture();
    peer.client.sync(server);
    (frame, buffer)
}
fn owner(
    server: &mut WaylandServer,
) -> (
    TestClient,
    Native,
    wl_pointer::WlPointer,
    wl_surface::WlSurface,
    TestBuffer,
) {
    let mut app = TestClient::connect(server);
    let window = Native::new(&app);
    let content = app.buffer(8, 8, wl_shm::Format::Argb8888);
    window.map(&mut app, server, &content);
    server.place_window(&window.id(server, &app), (0, 0).into());
    let (pointer, _) = pointer::bind(&mut app, server);
    server.pointer_motion((1., 1.).into(), InputTime::now());
    app.sync(server);
    let cursor = app.create_surface();
    let image = app.buffer(4, 2, wl_shm::Format::Argb8888);
    pointer.set_cursor(
        server.state.pointer.last_enter().unwrap().into(),
        Some(&cursor),
        2,
        1,
    );
    image.attach(&cursor);
    cursor.commit();
    app.sync(server);
    (app, window, pointer, cursor, image)
}
fn sample(server: &mut WaylandServer, renderer: &mut PixmanRenderer) {
    let configuration = server.output_configuration().unwrap();
    let elements = server
        .cursor_capture_elements(renderer, &server.output_identity().unwrap())
        .unwrap();
    let hotspot =
        if let crate::wayland::CursorImage::Surface { hotspot, .. } = server.cursor_image() {
            hotspot.to_physical(configuration.scale).to_i32_round()
        } else {
            (0, 0).into()
        };
    server.update_capture_cursor(&server.output_identity().unwrap(), elements.iter(), hotspot);
}

fn complete(server: &mut WaylandServer) {
    let requests = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity));
    assert_eq!(requests.len(), 1);
    let request = requests.into_iter().next().unwrap();
    assert!(matches!(
        request.content(),
        crate::wayland::CaptureContent::Cursor
    ));
    let size = request.configuration().size;
    server
        .complete_output_capture(
            request,
            &vec![0x24; (size.w * size.h * 4) as usize],
            Transform::Normal,
            Duration::from_secs(9),
        )
        .unwrap();
}

#[test]
fn cursor_constraints_are_async_and_frames_wait_for_image_changes_while_motion_only_updates_position()
 {
    let mut server = server();
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut configuration = configuration((18, 12));
    configuration.scale = 1.5;
    server.configure_output(&server.output_identity().unwrap(), configuration);
    let (mut app, _window, _pointer, cursor, image) = owner(&mut server);
    let mut peer = Capturer::new(&mut server);
    let source = output_source(&peer);
    let session = session(&mut peer, &mut server, &source);
    assert!(session.log.frames.lock().unwrap().sizes.is_empty());
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert_eq!(session.log.frames.lock().unwrap().sizes, [(6, 3)]);
    assert_eq!(
        *session.log.events.lock().unwrap(),
        [Event::Enter, Event::Hotspot(0, 0), Event::Position(2, 2)]
    );
    let (first, buffer) = frame(&mut peer, &mut server, &session, (6, 3));
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), vec![0x24; 72]);
    assert_eq!(
        &session.log.events.lock().unwrap()[3..],
        [Event::Hotspot(3, 2), Event::Ready]
    );
    first.destroy();
    peer.client.sync(&mut server);
    let (next, _next_buffer) = frame(&mut peer, &mut server, &session, (6, 3));
    server.pointer_motion((3., 1.).into(), InputTime::now());
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert!(
        server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .is_empty()
    );
    peer.client.sync(&mut server);
    {
        let frames = session.log.frames.lock().unwrap();
        assert!(
            frames.failed.is_empty(),
            "unexpected failure {:?}; sizes {:?}",
            frames.failed,
            frames.sizes
        );
    }
    assert!(
        !server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity))
    );
    assert_eq!(
        session.log.events.lock().unwrap().last(),
        Some(&Event::Position(5, 2))
    );
    write_pixels(&image.file, 0, &[0xff00ff00; 8]);
    image.attach(&cursor);
    cursor.damage_buffer(0, 0, 4, 2);
    cursor.commit();
    app.sync(&mut server);
    sample(&mut server, &mut renderer);
    assert!(
        session.log.frames.lock().unwrap().failed.is_empty(),
        "unexpected cursor frame failure: {:?}",
        session.log.frames.lock().unwrap().failed
    );
    assert!(
        server
            .output_identity()
            .is_some_and(|identity| server.output_capture_pending(&identity)),
        "committed cursor pixels did not wake the pending frame"
    );
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(session.log.frames.lock().unwrap().ready, 2);
    next.destroy();
    peer.client.sync(&mut server);
    let (stale, _) = frame(&mut peer, &mut server, &session, (6, 3));
    let viewport =
        app.probe
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&cursor, &app.queue.handle(), ());
    viewport.set_destination(2, 2);
    cursor.commit();
    app.sync(&mut server);
    sample(&mut server, &mut renderer);
    assert!(
        server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .is_empty()
    );
    peer.client.sync(&mut server);
    assert_eq!(session.log.frames.lock().unwrap().sizes, [(6, 3), (3, 3)]);
    assert_eq!(
        session.log.frames.lock().unwrap().failed,
        [frame::FailureReason::BufferConstraints]
    );
    stale.destroy();
    peer.client.sync(&mut server);
    let (_resized, _) = frame(&mut peer, &mut server, &session, (3, 3));
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(session.log.frames.lock().unwrap().ready, 3);
    let mut small_scale = server.output_configuration().unwrap();
    small_scale.scale = 0.1;
    server.configure_output(&server.output_identity().unwrap(), small_scale);
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert_eq!(
        session.log.frames.lock().unwrap().sizes.last(),
        Some(&(1, 1))
    );
    assert_eq!(
        session.log.events.lock().unwrap().last(),
        Some(&Event::Leave)
    );
}

#[test]
fn window_cursor_membership_uses_image_intersection_without_pointer_focus_and_hidden_cursors_pause()
{
    let mut server = server();
    let mut renderer = PixmanRenderer::new().unwrap();
    server.configure_output(&server.output_identity().unwrap(), configuration((16, 12)));
    let (mut app, _window, pointer, _cursor, _image) = owner(&mut server);
    let target = Native::new(&app);
    let content = app.buffer(4, 4, wl_shm::Format::Argb8888);
    target.map(&mut app, &mut server, &content);
    server.place_window(&target.id(&server, &app), (3, 0).into());
    let mut peer = Capturer::new(&mut server);
    let handles = crate::wayland::tests::foreign_toplevel::Watcher::bind(&peer.client);
    peer.client.sync(&mut server);
    peer.client.sync(&mut server);
    let source = peer
        .globals
        .lock()
        .unwrap()
        .toplevel
        .as_ref()
        .unwrap()
        .create_source(
            &handles.lock().unwrap().handles[1],
            &peer.client.queue.handle(),
            (),
        );
    let session = session(&mut peer, &mut server, &source);
    // Hotspot is left of the window, but the right side of the cursor overlaps it.
    server.pointer_motion((2., 1.).into(), InputTime::now());
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert!(
        session
            .log
            .events
            .lock()
            .unwrap()
            .contains(&Event::Position(-1, 1))
    );
    let (first, _) = frame(&mut peer, &mut server, &session, (4, 2));
    complete(&mut server);
    peer.client.sync(&mut server);
    first.destroy();
    peer.client.sync(&mut server);
    let (_waiting, _) = frame(&mut peer, &mut server, &session, (4, 2));
    server.pointer_motion((0., 1.).into(), InputTime::now());
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert_eq!(
        session.log.events.lock().unwrap().last(),
        Some(&Event::Leave)
    );
    assert!(
        server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .is_empty()
    );
    // Hide the cursor through the focused application's normal set_cursor request.
    pointer.set_cursor(
        server.state.pointer.last_enter().unwrap().into(),
        None,
        0,
        0,
    );
    app.sync(&mut server);
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert!(
        !session
            .log
            .events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .take(1)
            .any(|event| matches!(event, Event::Enter))
    );
    assert_eq!(
        session.log.frames.lock().unwrap().sizes.last(),
        Some(&(1, 1))
    );
    target.surface.attach(None, 0, 0);
    target.surface.commit();
    app.sync(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(session.log.frames.lock().unwrap().stopped, 1);
    assert_eq!(
        session.log.frames.lock().unwrap().failed,
        [frame::FailureReason::Stopped]
    );
    assert!(
        !server
            .output_identity()
            .is_some_and(|identity| server.has_cursor_captures(&identity))
    );
}

#[test]
fn cursor_hotspots_follow_the_completed_image_and_child_sessions_keep_renegotiating_after_parent_destruction()
 {
    let mut server = server();
    let mut renderer = PixmanRenderer::new().unwrap();
    server.configure_output(&server.output_identity().unwrap(), configuration((16, 12)));
    let (mut app, _window, pointer, cursor, _image) = owner(&mut server);
    let mut peer = Capturer::new(&mut server);
    let source = output_source(&peer);
    let session = session(&mut peer, &mut server, &source);
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    let (first, _) = frame(&mut peer, &mut server, &session, (4, 2));
    let request = server
        .output_identity()
        .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
        .pop()
        .unwrap();
    pointer.set_cursor(
        server.state.pointer.last_enter().unwrap().into(),
        Some(&cursor),
        1,
        1,
    );
    app.sync(&mut server);
    sample(&mut server, &mut renderer);
    server
        .complete_output_capture(
            request,
            &[0x24; 32],
            Transform::Normal,
            Duration::from_secs(10),
        )
        .unwrap();
    peer.client.sync(&mut server);
    assert!(
        session
            .log
            .events
            .lock()
            .unwrap()
            .ends_with(&[Event::Hotspot(2, 1), Event::Ready])
    );
    first.destroy();
    peer.client.sync(&mut server);
    let (second, _) = frame(&mut peer, &mut server, &session, (4, 2));
    complete(&mut server);
    peer.client.sync(&mut server);
    assert!(
        session
            .log
            .events
            .lock()
            .unwrap()
            .ends_with(&[Event::Hotspot(1, 1), Event::Ready])
    );
    second.destroy();
    session.cursor.destroy();
    source.destroy();
    peer.client.sync(&mut server);
    let resized = app.buffer(6, 3, wl_shm::Format::Argb8888);
    resized.attach(&cursor);
    cursor.commit();
    app.sync(&mut server);
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    assert_eq!(
        session.log.frames.lock().unwrap().sizes.last(),
        Some(&(6, 3))
    );
    let (_frame, _) = frame(&mut peer, &mut server, &session, (6, 3));
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(session.log.frames.lock().unwrap().ready, 3);
}

#[test]
fn cursor_frames_survive_parent_destruction_and_are_revoked_by_lock_or_pointer_release() {
    for lock in [false, true] {
        let mut server = server();
        let mut renderer = PixmanRenderer::new().unwrap();
        server.configure_output(&server.output_identity().unwrap(), configuration((16, 12)));
        let (_app, _window, _pointer, _cursor, _image) = owner(&mut server);
        let mut peer = Capturer::new(&mut server);
        let source = output_source(&peer);
        let session = session(&mut peer, &mut server, &source);
        sample(&mut server, &mut renderer);
        peer.client.sync(&mut server);
        let (_frame, buffer) = frame(&mut peer, &mut server, &session, (4, 2));
        let request = server
            .output_identity()
            .map_or_else(Vec::new, |identity| server.take_output_captures(&identity))
            .pop()
            .unwrap();
        session.cursor.destroy();
        session.image.destroy();
        source.destroy();
        peer.client.sync(&mut server);
        if lock {
            server.enable_session_lock();
            let mut locker = session_lock::Locker::new(&mut server);
            locker.map(&mut server);
            locker.confirm(&mut server);
            locker.unlock(&mut server);
        } else {
            session.pointer.release();
            peer.client.sync(&mut server);
        }
        server
            .complete_output_capture(
                request,
                &[0x24; 32],
                Transform::Normal,
                Duration::from_secs(9),
            )
            .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(bytes(&buffer), vec![0; 32]);
        assert_eq!(
            session.log.frames.lock().unwrap().failed,
            [frame::FailureReason::Stopped]
        );
    }
    let mut server = server();
    let mut renderer = PixmanRenderer::new().unwrap();
    server.configure_output(&server.output_identity().unwrap(), configuration((16, 12)));
    let (_app, _window, _pointer, _cursor, _image) = owner(&mut server);
    let mut peer = Capturer::new(&mut server);
    let source = output_source(&peer);
    let session = session(&mut peer, &mut server, &source);
    sample(&mut server, &mut renderer);
    peer.client.sync(&mut server);
    let (_frame, buffer) = frame(&mut peer, &mut server, &session, (4, 2));
    session.cursor.destroy();
    session.image.destroy();
    source.destroy();
    peer.client.sync(&mut server);
    complete(&mut server);
    peer.client.sync(&mut server);
    assert_eq!(bytes(&buffer), vec![0x24; 32]);
    assert_eq!(session.log.frames.lock().unwrap().ready, 1);
}

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; real GLES cursor-only SHM and DMA-BUF pixels without a host window"]
fn gpu_cursor_capture_isolates_theme_and_subsurface_images_and_keeps_transparency() {
    use super::super::screencopy::dmabuf::{
        allocate, allocator, client_buffer, graphics_node, read,
    };
    use crate::{
        backend::OutputCapture,
        wayland::{CaptureDmabufCapabilities, DmabufCapabilities, SceneElement},
    };
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::renderer::{
        element::{
            Kind,
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        },
        sync::SyncPoint,
    };
    let (mut graphics, mut allocator) = allocator();
    let renderer = graphics.renderer();
    for (client_cursor, scale) in [(true, 1.), (false, 1.), (true, 1.5), (false, 1.5)] {
        let mut server = server();
        let mut output = configuration((12, 12));
        output.scale = scale;
        server.configure_output(&server.output_identity().unwrap(), output);
        let size = if scale == 1. { (3, 2) } else { (5, 3) };
        server.enable_dmabuf(
            DmabufCapabilities::from_renderer(renderer, graphics_node(renderer)).unwrap(),
        );
        let capabilities = CaptureDmabufCapabilities::from_renderer(renderer).unwrap();
        let modifier = capabilities.format.modifier;
        server.enable_capture_dmabuf(capabilities);
        let (mut app, _window, pointer, cursor, _old_image) = owner(&mut server);
        server.pointer_motion((4., 4.).into(), InputTime::now());
        app.sync(&mut server);
        let green = app.buffer(2, 2, wl_shm::Format::Argb8888);
        write_pixels(&green.file, 0, &[0xff00ff00; 4]);
        pointer.set_cursor(
            server.state.pointer.last_enter().unwrap().into(),
            Some(&cursor),
            1,
            1,
        );
        green.attach(&cursor);
        cursor.commit();
        app.sync(&mut server);
        let child = app.create_surface();
        let sub = app.subsurface(&child, &cursor);
        sub.set_position(-1, 1);
        let blue = app.buffer(1, 1, wl_shm::Format::Argb8888);
        write_pixels(&blue.file, 0, &[0xff0000ff]);
        blue.attach(&child);
        child.commit();
        cursor.commit();
        app.sync(&mut server);
        let memory = MemoryRenderBuffer::from_slice(
            &[0xffffff00u32; 6]
                .into_iter()
                .flat_map(u32::to_ne_bytes)
                .collect::<Vec<_>>(),
            Fourcc::Argb8888,
            (3, 2),
            1,
            Transform::Normal,
            None,
        );
        let mut named = SceneElement::Cursor(
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                (2., 3.),
                &memory,
                None,
                None,
                None,
                Kind::Cursor,
            )
            .unwrap(),
        );
        if !client_cursor {
            pointer.set_cursor(
                server.state.pointer.last_enter().unwrap().into(),
                None,
                0,
                0,
            );
            app.sync(&mut server);
            server
                .state
                .set_cursor_image(crate::wayland::CursorImage::Named(
                    smithay::input::pointer::CursorIcon::Default,
                ));
        }
        let mut peer = Capturer::new(&mut server);
        let source = output_source(&peer);
        let session = session(&mut peer, &mut server, &source);
        let capture_output = server.output_identity().unwrap();
        let mut cursor_image = OutputCapture::prepare_cursor(
            &mut server,
            &capture_output,
            renderer,
            (!client_cursor).then_some(&named),
        )
        .unwrap();
        peer.client.sync(&mut server);
        assert_eq!(
            session.log.frames.lock().unwrap().sizes,
            [(size.0 as u32, size.1 as u32)]
        );
        let shm = peer.client.buffer(size.0, size.1, wl_shm::Format::Argb8888);
        let mut dma = allocate(&mut allocator, size, modifier);
        let dma_proxy = client_buffer(&mut peer.client, &mut server, renderer, &dma);
        for (index, buffer) in [&shm.proxy, &dma_proxy].into_iter().enumerate() {
            let frame = session
                .image
                .create_frame(&peer.client.queue.handle(), session.log.clone());
            frame.attach_buffer(buffer);
            frame.damage_buffer(0, 0, size.0, size.1);
            frame.capture();
            peer.client.sync(&mut server);
            // The second capture is a new theme animation frame or committed cursor image.
            if index == 1 {
                if client_cursor {
                    green.attach(&cursor);
                    cursor.damage_buffer(0, 0, 2, 2);
                    cursor.commit();
                    app.sync(&mut server);
                } else {
                    let next = MemoryRenderBuffer::from_slice(
                        &[0xffffff00u32; 6]
                            .into_iter()
                            .flat_map(u32::to_ne_bytes)
                            .collect::<Vec<_>>(),
                        Fourcc::Argb8888,
                        (3, 2),
                        1,
                        Transform::Normal,
                        None,
                    );
                    named = SceneElement::Cursor(
                        MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            (2., 3.),
                            &next,
                            None,
                            None,
                            None,
                            Kind::Cursor,
                        )
                        .unwrap(),
                    );
                }
                let capture_output = server.output_identity().unwrap();
                cursor_image = OutputCapture::prepare_cursor(
                    &mut server,
                    &capture_output,
                    renderer,
                    (!client_cursor).then_some(&named),
                )
                .unwrap();
            }
            let mut sync = SyncPoint::signaled();
            let capture_output = server.output_identity().unwrap();
            let windows = server.sample_window_captures(&capture_output, renderer, None);
            let mut capture = OutputCapture::prepare(
                &mut server,
                &capture_output,
                renderer,
                Color32F::new(1., 0., 0., 1.),
                windows,
                crate::backend::CursorScene {
                    named: (!client_cursor).then_some(&named),
                    tablets: &[],
                    image: cursor_image.take(),
                },
                &mut sync,
            )
            .unwrap();
            sync.wait().unwrap();
            capture.gpu_ready();
            assert!(
                capture
                    .completed(&mut server, renderer, Duration::from_secs(11))
                    .is_none()
            );
            peer.client.sync(&mut server);
            frame.destroy();
            peer.client.sync(&mut server);
        }
        let expected: Vec<_> = if client_cursor && scale == 1.5 {
            vec![
                0,
                0,
                0xff00ff00u32,
                0xff00ff00,
                0xff00ff00,
                0,
                0,
                0xff00ff00,
                0xff00ff00,
                0xff00ff00,
                0xff0000ff,
                0xff0000ff,
                0xff00ff00,
                0xff00ff00,
                0xff00ff00,
            ]
        } else if client_cursor {
            vec![
                0,
                0xff00ff00u32,
                0xff00ff00,
                0xff0000ff,
                0xff00ff00,
                0xff00ff00,
            ]
        } else {
            vec![0xffffff00u32; (size.0 * size.1) as usize]
        };
        let expected: Vec<_> = expected.into_iter().flat_map(u32::to_ne_bytes).collect();
        assert_eq!(bytes(&shm), expected);
        assert_eq!(read(renderer, &mut dma), expected);
        assert_eq!(session.log.frames.lock().unwrap().ready, 2);
        assert!(session.log.frames.lock().unwrap().failed.is_empty());
    }
}
