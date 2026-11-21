use super::*;
use crate::backend::{CursorScene, OutputCapture};
use smithay::backend::renderer::{gles::GlesRenderer, sync::SyncPoint};

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; verifies cropped SHM reads on a headless GLES device"]
fn native_output_shm_readback_combines_clients_and_preserves_undamaged_pixels() {
    let (mut graphics, _) = super::super::screencopy::dmabuf::allocator();
    let renderer = graphics.renderer();
    let mut server = WaylandServer::new().unwrap();
    let size = (1920, 1080);
    server.publish_output(OutputDescription::nested(), configuration(size));
    server.enable_output_capture();
    let identity = server.output_identity().unwrap();
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let initial = 0xff202020;
    let image = scene::solid(&app, (64, 48), initial);
    window.map(&mut app, &mut server, &image);
    server.place_window(&window.id(&server, &app), (200, 100).into());

    let mut peer = Capturer::new(&mut server);
    let (_source, a, a_log) = peer.session(&mut server);
    let (_other_source, b, b_log) = peer.session(&mut server);
    let (first_a, a_buffer) = peer.frame(&mut server, &a, &a_log, size);
    let (first_b, b_buffer) = peer.frame(&mut server, &b, &b_log, size);
    let sample = |server: &mut WaylandServer,
                  renderer: &mut GlesRenderer,
                  expected: (i32, i32, i32, i32)| {
        let elements = server
            .scene_render_elements(renderer, Some(&identity), (0, 0).into(), 1.0.into())
            .unwrap();
        server.update_capture_damage(&identity, &elements, Color32F::BLACK);
        let mut sync = SyncPoint::signaled();
        let windows = server.sample_window_captures(&identity, renderer, None);
        let mut capture = OutputCapture::prepare(
            server,
            &identity,
            renderer,
            Color32F::BLACK,
            windows,
            CursorScene {
                named: None,
                tablets: &[],
                image: None,
            },
            &mut sync,
        )
        .unwrap();
        let (x, y, width, height) = expected;
        assert_eq!(
            capture.shm_readback_regions().collect::<Vec<_>>(),
            [Rectangle::new((x, y).into(), (width, height).into())]
        );
        sync.wait().unwrap();
        capture.gpu_ready();
        assert_eq!(
            capture.completed(server, renderer, Duration::from_secs(10)),
            None
        );
    };
    sample(&mut server, renderer, (0, 0, size.0, size.1));
    peer.client.sync(&mut server);
    first_a.destroy();
    first_b.destroy();

    let mut pixels = vec![initial; 64 * 48];
    let mut commit = |app: &mut TestClient,
                      server: &mut WaylandServer,
                      (x, y, width, height): (i32, i32, i32, i32),
                      color| {
        for row in y..y + height {
            let start = (row * 64 + x) as usize;
            pixels[start..start + width as usize].fill(color);
        }
        let buffer = app.buffer(64, 48, wl_shm::Format::Xrgb8888);
        write_pixels(&buffer.file, 0, &pixels);
        window.surface.attach(Some(&buffer.proxy), 0, 0);
        window.surface.damage_buffer(x, y, width, height);
        window.surface.commit();
        app.sync(server);
        buffer
    };
    let _red = commit(&mut app, &mut server, (3, 5, 12, 10), 0xffff0000);
    let a_second = peer.capture(&mut server, &a, &a_log, &a_buffer.proxy, &[]);
    let (b_second, fresh) = peer.frame(&mut server, &b, &b_log, size);
    // A new buffer requires a full readback even alongside a partial request.
    sample(&mut server, renderer, (0, 0, size.0, size.1));
    peer.client.sync(&mut server);
    let offset = |x, y| ((y * size.0 + x) * 4) as u64;
    let pixel = |buffer: &TestBuffer, x, y| {
        let mut bytes = [0; 4];
        buffer.file.read_exact_at(&mut bytes, offset(x, y)).unwrap();
        u32::from_ne_bytes(bytes)
    };
    assert_eq!(pixel(&fresh, 203, 105), 0xffff0000);
    assert_eq!(pixel(&fresh, 250, 138), initial);
    a_second.destroy();
    b_second.destroy();
    a_log.lock().unwrap().damage.clear();
    b_log.lock().unwrap().damage.clear();

    let _green = commit(&mut app, &mut server, (43, 29, 8, 10), 0xff00ff00);
    let canary = 0xff123456u32;
    for (buffer, x, y) in [(&a_buffer, 203, 105), (&b_buffer, 227, 121)] {
        buffer
            .file
            .write_all_at(&canary.to_ne_bytes(), offset(x, y))
            .unwrap();
    }
    let _a_third = peer.capture(&mut server, &a, &a_log, &a_buffer.proxy, &[]);
    let _b_third = peer.capture(
        &mut server,
        &b,
        &b_log,
        &b_buffer.proxy,
        &[(203, 105, 12, 10)],
    );
    sample(&mut server, renderer, (203, 105, 48, 34));
    peer.client.sync(&mut server);
    assert_eq!(pixel(&a_buffer, 203, 105), canary);
    assert_eq!(pixel(&b_buffer, 203, 105), 0xffff0000);
    assert_eq!(pixel(&b_buffer, 227, 121), canary);
    for (buffer, log) in [(&a_buffer, &a_log), (&b_buffer, &b_log)] {
        assert_eq!(pixel(buffer, 243, 129), 0xff00ff00);
        assert_eq!(pixel(buffer, 250, 138), 0xff00ff00);
        assert_eq!(pixel(buffer, 243, 128), initial);
        let log = log.lock().unwrap();
        assert_eq!(log.ready, 3);
        assert_eq!(log.damage, [(243, 129, 8, 10)]);
    }
}
