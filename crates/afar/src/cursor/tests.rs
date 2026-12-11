#[test]
#[ignore = "requires AFAR_TEST_RENDER_NODE; offscreen GLES named cursor placement and animation pacing"]
fn named_cursor_uses_the_render_target_geometry_and_only_wakes_outputs_it_intersects() {
    use super::*;
    use afar_core::{
        backend::DeviceRenderer,
        wayland::{OutputConfiguration, OutputDescription},
    };
    use smithay::{backend::input::InputTime, utils::DeviceFd};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(std::env::var_os("AFAR_TEST_RENDER_NODE").unwrap())
        .unwrap();
    let mut graphics =
        DeviceRenderer::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).unwrap();
    let renderer = graphics.renderer();
    let mut server = WaylandServer::new().unwrap();
    let first = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 8).into(),
        location: (0, 0).into(),
        scale: 1.,
        refresh_millihertz: 60_000,
    };
    server.publish_output(OutputDescription::nested(), first);
    server.pointer_motion((2., 2.).into(), InputTime::now());
    let frames = [0xffffffffu32, 0xff000000]
        .into_iter()
        .map(|color| {
            let pixels: Vec<_> = [color; 64].into_iter().flat_map(u32::to_ne_bytes).collect();
            let argb: Arc<[u8]> = Arc::from(pixels.as_slice());
            let memory = MemoryBuffer::from_slice(&argb, Fourcc::Argb8888, (8, 8));
            Frame {
                key: NEXT_CURSOR_KEY.fetch_add(1, Ordering::Relaxed),
                width: 8,
                height: 8,
                argb,
                buffer: MemoryRenderBuffer::from_memory(memory.clone(), 1, Transform::Normal, None),
                memory,
                hotspot: (2., 2.),
                delay: Duration::from_secs(5),
            }
        })
        .collect();
    let mut cursor = NativeCursor {
        shapes: HashMap::from([(CursorIcon::Default, frames)]),
        current: None,
        tablets: HashMap::new(),
    };
    let (elements, next) = cursor.prepare(&server, first, renderer).unwrap();
    assert_eq!(
        elements.pointer.unwrap().geometry(1.0.into()),
        Rectangle::from_size((8, 8).into())
    );
    assert!(next.is_some());
    let second = OutputConfiguration {
        location: (10, 0).into(),
        size: (16, 16).into(),
        scale: 2.,
        ..first
    };
    let (elements, next) = cursor.prepare(&server, second, renderer).unwrap();
    assert!(elements.pointer.is_none());
    assert!(next.is_none());
    let overlap = OutputConfiguration {
        location: (2, 0).into(),
        ..second
    };
    let (elements, next) = cursor.prepare(&server, overlap, renderer).unwrap();
    assert_eq!(
        elements.pointer.unwrap().geometry(2.0.into()),
        Rectangle::new((-4, 0).into(), (16, 16).into())
    );
    assert!(next.is_some());
}
