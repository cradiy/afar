use super::*;
use std::os::unix::fs::FileExt;
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1 as source,
        ext_output_image_capture_source_manager_v1 as sources,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as manager,
        ext_image_copy_capture_session_v1 as session,
    },
};

#[derive(Default)]
pub(super) struct Capture {
    pub sources: Option<sources::ExtOutputImageCaptureSourceManagerV1>,
    pub manager: Option<manager::ExtImageCopyCaptureManagerV1>,
    sizes: HashMap<u32, (u32, u32)>,
    done: Vec<u32>,
    formats: HashMap<u32, Vec<wl_shm::Format>>,
    transforms: HashMap<u32, wl_output::Transform>,
    times: HashMap<u32, Duration>,
    ready: Vec<u32>,
}
delegate_noop!(Probe: sources::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(Probe: source::ExtImageCaptureSourceV1);
delegate_noop!(Probe: manager::ExtImageCopyCaptureManagerV1);
impl Dispatch<session::ExtImageCopyCaptureSessionV1, u32> for Probe {
    fn event(
        s: &mut Self,
        _: &session::ExtImageCopyCaptureSessionV1,
        e: session::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            session::Event::BufferSize { width, height } => {
                s.image_capture.sizes.insert(*id, (width, height));
            }
            session::Event::ShmFormat { format } => s
                .image_capture
                .formats
                .entry(*id)
                .or_default()
                .push(format.into_result().unwrap()),
            session::Event::Done => s.image_capture.done.push(*id),
            session::Event::Stopped => panic!("native capture stopped before acceptance"),
            _ => (),
        }
    }
}
impl Dispatch<frame::ExtImageCopyCaptureFrameV1, u32> for Probe {
    fn event(
        s: &mut Self,
        _: &frame::ExtImageCopyCaptureFrameV1,
        e: frame::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            frame::Event::Transform { transform } => {
                s.image_capture
                    .transforms
                    .insert(*id, transform.into_result().unwrap());
            }
            frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                assert!(tv_nsec < 1_000_000_000);
                s.image_capture.times.insert(
                    *id,
                    Duration::new((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo), tv_nsec),
                );
            }
            frame::Event::Ready => s.image_capture.ready.push(*id),
            frame::Event::Failed { reason } => panic!("native capture failed: {reason:?}"),
            _ => (),
        }
    }
}

pub(super) fn snapshot(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    id: u32,
) -> Vec<u32> {
    let output = state.lock_test.output.as_ref().unwrap().clone();
    snapshot_output(connection, queue, state, qh, &output, id).1
}

pub(super) fn snapshot_output(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    output: &wl_output::WlOutput,
    id: u32,
) -> ((u32, u32), Vec<u32>) {
    let source = state
        .image_capture
        .sources
        .as_ref()
        .unwrap()
        .create_source(output, qh, ());
    let session = state
        .image_capture
        .manager
        .as_ref()
        .unwrap()
        .create_session(&source, manager::Options::PaintCursors, qh, id);
    until(connection, queue, state, |s| {
        s.image_capture.done.contains(&id)
    });
    let (width, height) = state.image_capture.sizes[&id];
    let length = width * height * 4;
    let file = File::from(memfd_create("native-cursor-capture", MemfdFlags::CLOEXEC).unwrap());
    file.set_len(u64::from(length)).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), length as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        (width * 4) as i32,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    let frame = session.create_frame(qh, id);
    frame.attach_buffer(&buffer);
    frame.damage_buffer(0, 0, width as i32, height as i32);
    frame.capture();
    until(connection, queue, state, |s| {
        s.image_capture.ready.contains(&id)
    });
    let mut bytes = vec![0; length as usize];
    file.read_exact_at(&mut bytes, 0).unwrap();
    let pixels: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| u32::from_ne_bytes(*pixel))
        .collect();
    let pixels = match state.image_capture.transforms[&id] {
        wl_output::Transform::Normal => pixels,
        wl_output::Transform::Flipped180 => pixels
            .chunks_exact(width as usize)
            .rev()
            .flatten()
            .copied()
            .collect(),
        transform => panic!("unexpected cursor capture transform {transform:?}"),
    };
    frame.destroy();
    buffer.destroy();
    pool.destroy();
    session.destroy();
    source.destroy();
    queue.roundtrip(state).unwrap();
    ((width, height), pixels)
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
    color: u32,
    round: u32,
) {
    let mut without_cursor = None;
    for paint in [false, true] {
        let id = 300 + round * 2 + u32::from(paint);
        let source = state.image_capture.sources.as_ref().unwrap().create_source(
            state.lock_test.output.as_ref().unwrap(),
            qh,
            (),
        );
        let session = state
            .image_capture
            .manager
            .as_ref()
            .unwrap()
            .create_session(
                &source,
                if paint {
                    manager::Options::PaintCursors
                } else {
                    manager::Options::empty()
                },
                qh,
                id,
            );
        until(connection, queue, state, |s| {
            s.image_capture.done.contains(&id)
        });
        assert_eq!(state.image_capture.formats[&id], [wl_shm::Format::Argb8888]);
        let (width, height) = state.image_capture.sizes[&id];
        let stride = (width + 4) * 4;
        let length = 16 + stride * (height + 1) + 8;
        let mut file = File::from(memfd_create("native-capture", MemfdFlags::CLOEXEC).unwrap());
        file.write_all(&vec![0x55; length as usize]).unwrap();
        let pool = state
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), length as i32, qh, ());
        let buffer = pool.create_buffer(
            16,
            (width + 2) as i32,
            (height + 1) as i32,
            stride as i32,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        let frame = session.create_frame(qh, id);
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, (width + 2) as i32, (height + 1) as i32);
        // Existing frames outlive both parent resources, including through GPU completion.
        session.destroy();
        source.destroy();
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, qh, id);
        surface.commit();
        frame.capture();
        until(connection, queue, state, |s| {
            s.image_capture.ready.contains(&id) && s.presented.contains_key(&id)
        });
        assert_eq!(
            state.image_capture.times[&id], state.presented[&id].0,
            "capture timestamp must be the scene's real DRM presentation"
        );
        let mut bytes = vec![0; length as usize];
        file.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes[..16], &[0x55; 16]);
        for y in 0..height {
            let start = (16 + y * stride + width * 4) as usize;
            assert!(bytes[start..start + 16].iter().all(|b| *b == 0x55));
        }
        assert!(
            bytes[(16 + stride * height) as usize..]
                .iter()
                .all(|b| *b == 0x55)
        );
        let transform = state.image_capture.transforms[&id];
        let pixel = |x: u32, y: u32| {
            let row = match transform {
                wl_output::Transform::Normal => y,
                wl_output::Transform::Flipped180 => height - 1 - y,
                _ => panic!("unexpected capture transform {transform:?}"),
            };
            let offset = (16 + row * stride + x * 4) as usize;
            u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
        };
        for y in height - 16..height {
            for x in width - 32..width {
                assert_eq!(pixel(x, y), color, "captured layer is misplaced at {x},{y}");
            }
        }
        let center: Vec<_> = (height / 2..height / 2 + 40)
            .flat_map(|y| (width / 2..width / 2 + 40).map(move |x| (x, y)))
            .map(|(x, y)| pixel(x, y))
            .collect();
        if let Some(previous) = &without_cursor {
            assert_ne!(
                &center, previous,
                "paint_cursors did not capture the compositor cursor"
            );
        } else {
            without_cursor = Some(center);
        }
        frame.destroy();
        buffer.destroy();
        pool.destroy();
        queue.roundtrip(state).unwrap();
    }
}
