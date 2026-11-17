use smithay::{
    backend::{
        allocator::{
            Buffer as _,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBufferFlags},
        },
        renderer::{Frame, ImportDma},
    },
    reexports::gbm::Device,
};
use std::{fs::OpenOptions, os::unix::fs::FileExt};
use wayland_client::event_created_child;
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_feedback_v1 as feedback,
    zwp_linux_dmabuf_v1 as manager,
};

use super::*;

#[derive(Default)]
pub(super) struct DmaProbe {
    pub manager: Option<manager::ZwpLinuxDmabufV1>,
    created: Vec<wl_buffer::WlBuffer>,
    failed: usize,
}
#[derive(Default)]
struct Feedback {
    table: Vec<(u32, u64)>,
    devices: Vec<u64>,
    indices: Vec<u16>,
    flags: Vec<feedback::TrancheFlags>,
    main_device: bool,
    done: usize,
}
type Shared = Arc<std::sync::Mutex<Feedback>>;
delegate_noop!(Probe: manager::ZwpLinuxDmabufV1);
impl Dispatch<params::ZwpLinuxBufferParamsV1, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &params::ZwpLinuxBufferParamsV1,
        event: params::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            params::Event::Created { buffer } => probe.dmabuf.created.push(buffer),
            params::Event::Failed => probe.dmabuf.failed += 1,
            _ => panic!("unexpected DMA-BUF params event"),
        }
    }
    event_created_child!(Probe, params::ZwpLinuxBufferParamsV1, [0 => (wl_buffer::WlBuffer, Arc::new(AtomicUsize::new(0)))]);
}
impl Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, Shared> for Probe {
    fn event(
        _: &mut Self,
        _: &feedback::ZwpLinuxDmabufFeedbackV1,
        event: feedback::Event,
        data: &Shared,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut data = data.lock().unwrap();
        match event {
            feedback::Event::FormatTable { fd, size } => {
                let mut bytes = vec![0; size as usize];
                File::from(fd).read_exact_at(&mut bytes, 0).unwrap();
                assert_eq!(bytes.len() % 16, 0);
                data.table = bytes
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|bytes| {
                        (
                            u32::from_ne_bytes(bytes[..4].try_into().unwrap()),
                            u64::from_ne_bytes(bytes[8..].try_into().unwrap()),
                        )
                    })
                    .collect();
            }
            feedback::Event::MainDevice { .. } => data.main_device = true,
            feedback::Event::TrancheTargetDevice { device } => data
                .devices
                .push(u64::from_ne_bytes(device.try_into().unwrap())),
            feedback::Event::TrancheFormats { indices } => data.indices.extend(
                indices
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|bytes| u16::from_ne_bytes(*bytes)),
            ),
            feedback::Event::TrancheFlags { flags } => {
                data.flags.push(flags.into_result().unwrap())
            }
            feedback::Event::Done => data.done += 1,
            feedback::Event::TrancheDone => (),
            _ => panic!("unexpected DMA-BUF feedback event"),
        }
    }
}
pub(super) fn sync(loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| loop_.dispatch(Duration::from_millis(20), runtime).unwrap());
}
pub(super) fn parameters(client: &Client, dma: &Dmabuf) -> params::ZwpLinuxBufferParamsV1 {
    let params = client
        .probe
        .dmabuf
        .manager
        .as_ref()
        .unwrap()
        .create_params(&client.queue.handle(), ());
    let modifier: u64 = dma.format().modifier.into();
    for (i, ((fd, offset), stride)) in dma
        .handles()
        .zip(dma.offsets())
        .zip(dma.strides())
        .enumerate()
    {
        params.add(
            fd,
            i as u32,
            offset,
            stride,
            (modifier >> 32) as u32,
            modifier as u32,
        );
    }
    params
}
pub(super) fn allocate(
    allocator: &mut GbmAllocator<File>,
    renderer: &mut GlesRenderer,
    pixels: [u32; 4],
) -> Dmabuf {
    let modifiers: Vec<_> = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .filter(|format| format.code == Fourcc::Argb8888)
        .map(|format| format.modifier)
        .collect();
    assert!(
        !modifiers.is_empty(),
        "ARGB GPU rendering has no advertised modifier"
    );
    let buffer = allocator
        .create_buffer_with_flags(
            4,
            1,
            Fourcc::Argb8888,
            &modifiers,
            GbmBufferFlags::RENDERING,
        )
        .unwrap();
    let mut dma = buffer.export().unwrap();
    {
        let mut target = renderer.bind(&mut dma).unwrap();
        let mut frame = renderer
            .render(&mut target, (4, 1).into(), Transform::Normal)
            .unwrap();
        for (x, pixel) in pixels.into_iter().enumerate() {
            let color = Color32F::new(
                ((pixel >> 16) & 255) as f32 / 255.,
                ((pixel >> 8) & 255) as f32 / 255.,
                (pixel & 255) as f32 / 255.,
                1.,
            );
            frame
                .clear(
                    color,
                    &[Rectangle::new((x as i32, 0).into(), (1, 1).into())],
                )
                .unwrap();
        }
        frame.finish().unwrap().wait().unwrap();
    }
    dma
}

fn scene(
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
) -> Vec<SceneElement<GlesRenderer>> {
    dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (17, 19).into(), 1.0.into())
        .unwrap()
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    restore: &afar_core::wayland::WindowId,
) {
    let capabilities = runtime.output.dmabuf_capabilities().unwrap();
    let node = capabilities.device();
    let device = Device::new(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(node.dev_path().unwrap())
            .unwrap(),
    )
    .unwrap();
    let mut allocator = GbmAllocator::new(device, GbmBufferFlags::RENDERING);
    let first_dma = allocate(
        &mut allocator,
        runtime.output.renderer(),
        [0xffff0000, 0xff00ff00, 0xff0000ff, 0xffffffff],
    );
    assert!(
        runtime
            .output
            .renderer()
            .dmabuf_formats()
            .contains(&first_dma.format())
    );
    let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg =
        client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
    let top = xdg.get_toplevel(&client.queue.handle(), ());
    let default_data = Shared::default();
    let surface_data = Shared::default();
    let default = client
        .probe
        .dmabuf
        .manager
        .as_ref()
        .unwrap()
        .get_default_feedback(&client.queue.handle(), default_data.clone());
    let per_surface = client
        .probe
        .dmabuf
        .manager
        .as_ref()
        .unwrap()
        .get_surface_feedback(&surface, &client.queue.handle(), surface_data.clone());
    surface.commit();
    sync(loop_, runtime, &mut client);
    let formats = runtime.output.renderer().dmabuf_formats();
    for data in [&default_data, &surface_data] {
        let data = data.lock().unwrap();
        assert_eq!(data.done, 1);
        assert!(!data.main_device, "v6 must not emit deprecated main_device");
        assert_eq!(data.devices, [node.dev_id()]);
        assert_eq!(data.flags, [feedback::TrancheFlags::Sampling]);
        assert_eq!(data.table.len(), formats.iter().count());
        for index in &data.indices {
            let (code, modifier) = data.table[usize::from(*index)];
            assert!(
                formats
                    .iter()
                    .any(|format| format.code as u32 == code
                        && u64::from(format.modifier) == modifier)
            );
        }
    }
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    let params = parameters(&client, &first_dma);
    params.set_sampling_device(node.dev_id().to_ne_bytes().to_vec());
    let releases = Arc::new(AtomicUsize::new(0));
    let buffer = params.create_immed(
        4,
        1,
        first_dma.format().code as u32,
        params::Flags::empty(),
        &client.queue.handle(),
        releases.clone(),
    );
    // Params are temporary. Their destruction cannot cancel the wl_buffer import.
    params.destroy();
    let callback = Arc::new(AtomicBool::new(false));
    surface.frame(&client.queue.handle(), callback.clone());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 4, 1);
    runtime.validate_dmabuf = false;
    surface.commit();
    sync(loop_, runtime, &mut client);
    let owner = {
        let source = dispatcher.as_source_ref();
        let server = source.server();
        server
            .windows()
            .find(|window| {
                server
                    .surface(window.surface_id())
                    .unwrap()
                    .client()
                    .unwrap()
                    .id()
                    == client.server_id
            })
            .unwrap()
            .id()
            .clone()
    };
    assert!(
        !dispatcher
            .as_source_ref()
            .server()
            .window(&owner)
            .unwrap()
            .is_mapped()
    );
    assert!(!callback.load(Ordering::Relaxed));
    runtime.validate_dmabuf = true;
    sync(loop_, runtime, &mut client);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .window(&owner)
            .unwrap()
            .is_mapped()
    );
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&owner, (17, 19).into());
    let old = scene(runtime, dispatcher);
    check_gpu_pixels(runtime.output.renderer(), &old, RGBW);
    let view = scaling::viewport(&client, &surface, (2, 1));
    view.set_source(1., 0., 2., 1.);
    surface.commit();
    sync(loop_, runtime, &mut client);
    let cropped: Vec<_> = dispatcher
        .as_source_ref()
        .server()
        .window_render_elements(
            &owner,
            runtime.output.renderer(),
            (0., 0.).into(),
            1.0.into(),
        )
        .unwrap()
        .into_iter()
        .map(SceneElement::from)
        .collect();
    check_gpu_pixels(
        runtime.output.renderer(),
        &cropped,
        [0xff00ff00, 0xffff0000, 0xff000000, 0xff000000],
    );
    drop(cropped);
    check_gpu_pixels(runtime.output.renderer(), &old, RGBW);
    view.destroy();
    surface.commit();
    sync(loop_, runtime, &mut client);

    let root = dispatcher
        .as_source_ref()
        .server()
        .window(&owner)
        .unwrap()
        .surface_id()
        .clone();
    let callbacks = compose_callbacks(loop_, runtime, dispatcher, &root);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(20)),
        1
    );
    sync(loop_, runtime, &mut client);
    assert!(callback.load(Ordering::Relaxed));
    let second_dma = allocate(&mut allocator, runtime.output.renderer(), [0xff123456; 4]);
    let pending = parameters(&client, &second_dma);
    pending.create(
        4,
        1,
        second_dma.format().code as u32,
        params::Flags::empty(),
    );
    sync(loop_, runtime, &mut client);
    let second = client.probe.dmabuf.created.pop().unwrap();
    pending.destroy();
    surface.attach(Some(&second), 0, 0);
    surface.damage_buffer(0, 0, 4, 1);
    surface.commit();
    sync(loop_, runtime, &mut client);
    let current = scene(runtime, dispatcher);
    check_gpu_pixels(runtime.output.renderer(), &current, [0xff563412; 4]);
    assert_eq!(releases.load(Ordering::Relaxed), 0);
    drop(old);
    sync(loop_, runtime, &mut client);
    assert_eq!(releases.load(Ordering::Relaxed), 1);
    error_isolation(loop_, runtime, dispatcher, &first_dma);
    pending_cleanup(loop_, runtime, dispatcher, &first_dma);
    // Keep an accepted buffer alive while withdrawing the import capability.
    assert!(dispatcher.as_source_mut().server_mut().disable_dmabuf());
    check_gpu_pixels(runtime.output.renderer(), &current, [0xff563412; 4]);
    let no_backend = Client::connect(dispatcher.as_source_mut().server_mut());
    assert!(no_backend.probe.dmabuf.manager.is_some());
    let after_withdrawal = parameters(&client, &first_dma);
    let failed = client.probe.dmabuf.failed;
    after_withdrawal.create(4, 1, first_dma.format().code as u32, params::Flags::empty());
    sync(loop_, runtime, &mut client);
    assert_eq!(client.probe.dmabuf.failed, failed + 1);
    after_withdrawal.destroy();
    dispatcher
        .as_source_mut()
        .server_mut()
        .enable_dmabuf(runtime.output.dmabuf_capabilities().unwrap());
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .enable_explicit_sync(runtime.output.explicit_sync_capabilities().unwrap())
    );
    default.destroy();
    per_surface.destroy();
    buffer.destroy();
    second.destroy();
    top.destroy();
    xdg.destroy();
    surface.destroy();
    sync(loop_, runtime, &mut client);
    dispatcher
        .as_source_mut()
        .server_mut()
        .clear_render_cache(runtime.output.renderer())
        .unwrap();
    drop(current);
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(restore)
    );
    println!(
        "passed: real GPU DMA-BUF allocation/import, v6 feedback, blocked pre-validation commits, create/create_immed, GLES pixels, frame callbacks, delayed buffer release and capability withdrawal"
    );
}

fn error_isolation(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    dma: &Dmabuf,
) {
    for case in 0..10 {
        let mut bad = Client::connect(dispatcher.as_source_mut().server_mut());
        let params = bad
            .probe
            .dmabuf
            .manager
            .as_ref()
            .unwrap()
            .create_params(&bad.queue.handle(), ());
        let modifier: u64 = dma.format().modifier.into();
        let fd = dma.handles().next().unwrap();
        let stride = dma.strides().next().unwrap();
        let expected = match case {
            0 => {
                params.add(fd, 4, 0, stride, (modifier >> 32) as u32, modifier as u32);
                params::Error::PlaneIdx
            }
            1 => {
                params.add(fd, 0, 0, stride, (modifier >> 32) as u32, modifier as u32);
                params.add(fd, 0, 0, stride, (modifier >> 32) as u32, modifier as u32);
                params::Error::PlaneSet
            }
            2 => {
                params.create(4, 1, dma.format().code as u32, params::Flags::empty());
                params::Error::Incomplete
            }
            3 | 4 => {
                params.add(fd, 0, 0, stride, (modifier >> 32) as u32, modifier as u32);
                params.create(
                    if case == 3 { 0 } else { 4 },
                    if case == 4 { 0 } else { 1 },
                    dma.format().code as u32,
                    params::Flags::empty(),
                );
                params::Error::InvalidDimensions
            }
            5 => {
                params.add(fd, 0, 0, stride, (modifier >> 32) as u32, modifier as u32);
                params.create(4, 1, u32::MAX, params::Flags::empty());
                params::Error::InvalidFormat
            }
            6 => {
                params.add(
                    fd,
                    0,
                    u32::MAX,
                    stride,
                    (modifier >> 32) as u32,
                    modifier as u32,
                );
                params.create(4, 1, dma.format().code as u32, params::Flags::empty());
                params::Error::OutOfBounds
            }
            7 => {
                params.add(fd, 0, 0, stride, (modifier >> 32) as u32, modifier as u32);
                params.create(4, 1, dma.format().code as u32, params::Flags::empty());
                params.create(4, 1, dma.format().code as u32, params::Flags::empty());
                params::Error::AlreadyUsed
            }
            8 => {
                params.set_sampling_device(vec![0]);
                params::Error::InvalidDevTSize
            }
            _ => {
                let fake =
                    File::from(memfd_create(c"afar-fake-dmabuf", MemfdFlags::CLOEXEC).unwrap());
                fake.set_len(4096).unwrap();
                params.add(
                    fake.as_fd(),
                    0,
                    0,
                    stride,
                    (modifier >> 32) as u32,
                    modifier as u32,
                );
                let _buffer = params.create_immed(
                    4,
                    1,
                    dma.format().code as u32,
                    params::Flags::empty(),
                    &bad.queue.handle(),
                    Arc::new(AtomicUsize::new(0)),
                );
                params::Error::InvalidWlBuffer
            }
        };
        bad.connection.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while bad.connection.protocol_error().is_none() {
            assert!(
                Instant::now() < deadline,
                "DMA-BUF invalid case {case} did not fail"
            );
            loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
            if let Some(guard) = bad.queue.prepare_read() {
                let fd = guard.connection_fd();
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                if poll(
                    &mut fds,
                    Some(&Timespec::try_from(Duration::from_millis(20)).unwrap()),
                )
                .unwrap()
                    > 0
                {
                    let _ = guard.read();
                }
            }
            if bad.queue.dispatch_pending(&mut bad.probe).is_err() {
                break;
            }
        }
        let error = bad.connection.protocol_error().unwrap();
        assert_eq!(
            error.object_interface, "zwp_linux_buffer_params_v1",
            "case {case}"
        );
        assert_eq!(error.code, expected as u32, "case {case}");
        let mut healthy = Client::connect(dispatcher.as_source_mut().server_mut());
        sync(loop_, runtime, &mut healthy);
    }
    let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
    let modifier: u64 = dma.format().modifier.into();
    let params = client
        .probe
        .dmabuf
        .manager
        .as_ref()
        .unwrap()
        .create_params(&client.queue.handle(), ());
    let fake = File::from(memfd_create(c"afar-fake-dmabuf", MemfdFlags::CLOEXEC).unwrap());
    fake.set_len(4096).unwrap();
    params.add(
        fake.as_fd(),
        0,
        0,
        dma.strides().next().unwrap(),
        (modifier >> 32) as u32,
        modifier as u32,
    );
    params.create(4, 1, dma.format().code as u32, params::Flags::empty());
    sync(loop_, runtime, &mut client);
    assert_eq!(client.probe.dmabuf.failed, 1);
    params.destroy();
    let unknown = parameters(&client, dma);
    unknown.set_sampling_device(0u64.to_ne_bytes().to_vec());
    unknown.create(4, 1, dma.format().code as u32, params::Flags::empty());
    sync(loop_, runtime, &mut client);
    assert_eq!(
        client.probe.dmabuf.failed, 2,
        "unadvertised sampling target must not be silently replaced"
    );
    unknown.destroy();
    let invalid_modifier = client
        .probe
        .dmabuf
        .manager
        .as_ref()
        .unwrap()
        .create_params(&client.queue.handle(), ());
    invalid_modifier.add(
        dma.handles().next().unwrap(),
        0,
        0,
        dma.strides().next().unwrap(),
        0xffff_ffff,
        0xffff_fffe,
    );
    invalid_modifier.create(4, 1, dma.format().code as u32, params::Flags::empty());
    sync(loop_, runtime, &mut client);
    assert_eq!(client.probe.dmabuf.failed, 3);
    invalid_modifier.destroy();
    println!(
        "passed: DMA-BUF malformed planes/dimensions/format/offset/device, reused params, invalid FD failure semantics and client isolation"
    );
}

fn pending_cleanup(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    dma: &Dmabuf,
) {
    let mut stalled = Client::connect(dispatcher.as_source_mut().server_mut());
    runtime.validate_dmabuf = false;
    let mut requests = Vec::new();
    for _ in 0..129 {
        let request = parameters(&stalled, dma);
        request.create(4, 1, dma.format().code as u32, params::Flags::empty());
        requests.push(request);
    }
    sync(loop_, runtime, &mut stalled);
    assert_eq!(
        stalled.probe.dmabuf.failed, 1,
        "unserviced import queue must be bounded"
    );
    assert!(stalled.probe.dmabuf.created.is_empty());
    stalled.socket.shutdown(std::net::Shutdown::Both).unwrap();
    let mut survivor = Client::connect(dispatcher.as_source_mut().server_mut());
    sync(loop_, runtime, &mut survivor);
    runtime.validate_dmabuf = true;
    let request = parameters(&survivor, dma);
    request.create(4, 1, dma.format().code as u32, params::Flags::empty());
    sync(loop_, runtime, &mut survivor);
    assert_eq!(
        survivor.probe.dmabuf.failed, 0,
        "disconnect must retire unverified imports"
    );
    assert_eq!(survivor.probe.dmabuf.created.len(), 1);
    survivor.probe.dmabuf.created.pop().unwrap().destroy();
    request.destroy();
    sync(loop_, runtime, &mut survivor);
    println!(
        "passed: bounded DMA-BUF import admission and pending FD cleanup after client disconnect"
    );
}
