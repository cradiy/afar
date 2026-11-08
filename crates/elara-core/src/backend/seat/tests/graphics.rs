use super::*;
use crate::backend::{DeviceRenderer, DeviceRendererError};
use smithay::{
    backend::{
        allocator::{Allocator, Fourcc, dmabuf::AsDmabuf, gbm::GbmBuffer},
        drm::{DrmNode, NodeType},
        egl::EGLDevice,
        renderer::{Bind, Color32F, ExportMem, Frame, Renderer, sync::SyncPoint},
    },
    utils::{Rectangle, Transform},
};

mod kms;

#[test]
fn rejected_graphics_device_returns_its_lease() {
    peer(
        "graphics::rejected_graphics_device_returns_its_lease",
        "elara-test",
        |control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let device = seat.open_device(Path::new(DEVICE)).unwrap();
            assert!(matches!(
                DeviceRenderer::new(device),
                Err(DeviceRendererError::Node(_))
            ));
            run_until_marker(source, control, |event, _| {
                panic!("unexpected seat event: {event:?}")
            })
            .unwrap();
        },
        |socket, control| {
            let mut device = open_device(socket);
            marker(control, b'B');
            close_device_request(socket, 17);
            send(socket, SERVER | 4, &[]);
            assert_eq!(device.read(&mut [0]).unwrap(), 0);
            control.write_all(b"C").unwrap();
            close_seat(socket);
        },
    );
}

fn gpu_frame(device: &mut DeviceRenderer) -> (GbmBuffer, SyncPoint) {
    assert_eq!(device.node().ty(), NodeType::Render);
    let render_node = EGLDevice::device_for_display(device.renderer().egl_context().display())
        .unwrap()
        .try_get_render_node()
        .unwrap()
        .expect("renderer must identify its render node");
    assert_eq!(
        render_node,
        device.node(),
        "renderer must use the requested GPU"
    );
    assert!(
        !device.renderer().is_software(),
        "hardware validation requires a GPU renderer"
    );
    let format = Fourcc::Argb8888;
    let modifiers: Vec<_> = device
        .renderer()
        .egl_context()
        .display()
        .dmabuf_render_formats()
        .iter()
        .filter(|candidate| candidate.code == format)
        .map(|candidate| candidate.modifier)
        .collect();
    assert!(
        !modifiers.is_empty(),
        "renderer has no ARGB8888 output formats"
    );
    let buffer = device
        .allocator()
        .create_buffer(64, 32, format, &modifiers)
        .unwrap();
    let mut dmabuf = buffer.export().unwrap();
    let renderer = device.renderer();
    let mut target = renderer.bind(&mut dmabuf).unwrap();
    let sync = {
        let mut frame = renderer
            .render(&mut target, (64, 32).into(), Transform::Normal)
            .unwrap();
        frame
            .clear(
                Color32F::new(1., 0., 0., 1.),
                &[Rectangle::from_size((64, 32).into())],
            )
            .unwrap();
        frame
            .draw_solid(
                Rectangle::new((16, 0).into(), (32, 32).into()),
                &[Rectangle::from_size((32, 32).into())],
                Color32F::new(0., 0., 1., 1.),
            )
            .unwrap();
        frame.finish().unwrap()
    };
    assert!(
        sync.contains_fence(),
        "hardware lifecycle validation requires a real GPU fence"
    );
    sync.wait().unwrap();
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size((64, 32).into()),
            Fourcc::Abgr8888,
        )
        .unwrap();
    let pixels = renderer.map_texture(&mapping).unwrap();
    assert_eq!(pixels.len(), 64 * 32 * 4);
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(
            pixel,
            if (16..48).contains(&(index % 64)) {
                &[0, 0, 255, 255]
            } else {
                &[255, 0, 0, 255]
            }
        );
    }
    (buffer, sync)
}

#[derive(Clone, Copy)]
enum Retained {
    Buffer,
    Fence,
}

fn graphics_lifetime(test: &str, retained: Retained) {
    peer(
        test,
        "elara-test",
        |control| {
            let (mut seat, source) = SeatSession::new().unwrap();
            let device = seat.open_device(Path::new(DEVICE)).unwrap();
            let mut graphics = DeviceRenderer::new(device).unwrap();
            let (buffer, fence) = gpu_frame(&mut graphics);
            drop(graphics);
            match retained {
                Retained::Buffer => {
                    drop(fence);
                    assert!(
                        matches!(source.releases.try_recv(), Err(mpsc::TryRecvError::Empty)),
                        "GBM buffer lost its device lease"
                    );
                    drop(buffer);
                }
                Retained::Fence => {
                    drop(buffer);
                    assert!(
                        matches!(source.releases.try_recv(), Err(mpsc::TryRecvError::Empty)),
                        "GPU fence lost its device lease"
                    );
                    drop(fence);
                }
            }
            run_until_marker(source, control, |event, _| {
                panic!("unexpected seat event: {event:?}")
            })
            .unwrap();
        },
        |socket, control| {
            let path = std::env::var_os("ELARA_DRM_RENDER_NODE")
                .expect("ELARA_DRM_RENDER_NODE is required");
            let node = DrmNode::from_path(&path).unwrap();
            assert_eq!(
                node.ty(),
                NodeType::Render,
                "this test must never open a primary/KMS node"
            );
            let device = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            device_request(socket, DEVICE);
            device_reply(socket, 17, device.as_fd());
            marker(control, b'B');
            close_device_request(socket, 17);
            send(socket, SERVER | 4, &[]);
            control.write_all(b"C").unwrap();
            close_seat(socket);
        },
    );
}

#[test]
#[ignore = "requires ELARA_DRM_RENDER_NODE; run with --test-threads=1"]
fn retained_gbm_buffer_keeps_the_device_lease() {
    graphics_lifetime(
        "graphics::retained_gbm_buffer_keeps_the_device_lease",
        Retained::Buffer,
    );
}

#[test]
#[ignore = "requires ELARA_DRM_RENDER_NODE; run with --test-threads=1"]
fn retained_gpu_fence_keeps_the_device_lease() {
    graphics_lifetime(
        "graphics::retained_gpu_fence_keeps_the_device_lease",
        Retained::Fence,
    );
}
