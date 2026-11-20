use super::*;

#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; verifies shared SHM readback on a headless GLES device"]
fn native_screencopy_regions_share_readback_at_distinct_offsets() {
    let (mut graphics, _) = dmabuf::allocator();
    let renderer = graphics.renderer();
    let mut output = configuration();
    output.size = (1920, 1080).into();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), output);
    server.enable_screencopy();
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let source = app.buffer(8, 6, wl_shm::Format::Argb8888);
    let pattern: Vec<u32> = (0..48)
        .map(|index| 0xff000000 | (index * 0x050207))
        .collect();
    write_pixels(&source.file, 0, &pattern);
    window.map(&mut app, &mut server, &source);
    server.place_window(
        &window.id(&server, &app),
        (output.location.x + 1912, output.location.y + 1074).into(),
    );

    let mut peer = Capturer::new(&mut server, 3);
    let (small, small_log) = peer.frame(&mut server, Some((1913, 1075, 3, 2)), false);
    let small_buffer = peer.copy(&mut server, &small, &small_log, false);
    let (clipped, clipped_log) = peer.frame(&mut server, Some((1916, 1076, 8, 6)), false);
    let clipped_buffer = peer.copy(&mut server, &clipped, &clipped_log, true);
    let (mut capture, sync) = dmabuf::prepare(&mut server, renderer);
    assert_eq!(
        capture.shm_readback_regions().collect::<Vec<_>>(),
        [Rectangle::new((1913, 1075).into(), (7, 5).into())]
    );
    sync.wait().unwrap();
    capture.gpu_ready();
    let stamp = Duration::from_secs(10);
    assert_eq!(capture.completed(&mut server, renderer, stamp), None);
    peer.client.sync(&mut server);

    let (rows, _) = pattern.as_chunks::<8>();
    let small_expected: Vec<_> = rows[1..3]
        .iter()
        .flat_map(|row| &row[1..4])
        .flat_map(|pixel| pixel.to_ne_bytes())
        .collect();
    let clipped_expected: Vec<_> = rows[2..6]
        .iter()
        .flat_map(|row| &row[4..])
        .flat_map(|pixel| pixel.to_ne_bytes())
        .collect();
    assert_eq!(bytes(&small_buffer), small_expected);
    assert_eq!(bytes(&clipped_buffer), clipped_expected);
    assert_eq!(small_log.lock().unwrap().stamp, Some(stamp));
    let clipped_log = clipped_log.lock().unwrap();
    assert_eq!(clipped_log.stamp, Some(stamp));
    assert_eq!(clipped_log.damage, [(0, 0, 4, 4)]);
}
