use super::dmabuf::{allocate, parameters, sync};
use super::*;
use smithay::{
    backend::{
        allocator::{
            dmabuf::Dmabuf,
            gbm::{GbmAllocator, GbmBufferFlags},
        },
        drm::DrmDeviceFd,
    },
    reexports::{
        drm::control::{Device as _, syncobj::Handle},
        gbm::Device,
    },
    utils::DeviceFd,
};
use std::fs::OpenOptions;
use wayland_client::protocol::{wl_subcompositor, wl_subsurface};
pub(super) use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_manager_v1 as manager;
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_surface_v1 as sync_surface, wp_linux_drm_syncobj_timeline_v1 as timeline,
};

delegate_noop!(Probe: manager::WpLinuxDrmSyncobjManagerV1);
delegate_noop!(Probe: sync_surface::WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(Probe: timeline::WpLinuxDrmSyncobjTimelineV1);
delegate_noop!(Probe: wl_subcompositor::WlSubcompositor);
delegate_noop!(Probe: wl_subsurface::WlSubsurface);

struct Timeline {
    device: DrmDeviceFd,
    handle: Handle,
    wire: timeline::WpLinuxDrmSyncobjTimelineV1,
}
impl Timeline {
    fn new(client: &Client, device: &DrmDeviceFd) -> Self {
        let handle = device.create_syncobj(false).unwrap();
        let fd = device.syncobj_to_fd(handle, false).unwrap();
        let wire = client.probe.syncobj.as_ref().unwrap().import_timeline(
            fd.as_fd(),
            &client.queue.handle(),
            (),
        );
        Self {
            device: device.clone(),
            handle,
            wire,
        }
    }
    fn signal(&self, point: u64) {
        self.device
            .syncobj_timeline_signal(&[self.handle], &[point])
            .unwrap();
    }
    fn value(&self) -> u64 {
        let mut points = [0];
        self.device
            .syncobj_timeline_query(&[self.handle], &mut points, false)
            .unwrap();
        points[0]
    }
    fn alias(&self, client: &Client) -> timeline::WpLinuxDrmSyncobjTimelineV1 {
        let fd = self.device.syncobj_to_fd(self.handle, false).unwrap();
        client.probe.syncobj.as_ref().unwrap().import_timeline(
            fd.as_fd(),
            &client.queue.handle(),
            (),
        )
    }
}
impl Drop for Timeline {
    fn drop(&mut self) {
        self.device.destroy_syncobj(self.handle).unwrap();
    }
}
fn surface(client: &Client) -> wl_surface::WlSurface {
    client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ())
}
fn extension(
    client: &Client,
    surface: &wl_surface::WlSurface,
) -> sync_surface::WpLinuxDrmSyncobjSurfaceV1 {
    client
        .probe
        .syncobj
        .as_ref()
        .unwrap()
        .get_surface(surface, &client.queue.handle(), ())
}
fn points(
    extension: &sync_surface::WpLinuxDrmSyncobjSurfaceV1,
    acquire: &Timeline,
    ap: u64,
    release: &Timeline,
    rp: u64,
) {
    extension.set_acquire_point(&acquire.wire, (ap >> 32) as u32, ap as u32);
    extension.set_release_point(&release.wire, (rp >> 32) as u32, rp as u32);
}
fn buffer(client: &Client, dma: &Dmabuf) -> wl_buffer::WlBuffer {
    use smithay::backend::allocator::Buffer as _;
    let params = parameters(client, dma);
    let buffer = params.create_immed(
        4,
        1,
        dma.format().code as u32,
        wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::Flags::empty(
        ),
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    params.destroy();
    buffer
}
fn content_scene(
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    id: &smithay::reexports::wayland_server::backend::ObjectId,
) -> Vec<SceneElement<GlesRenderer>> {
    dispatcher
        .as_source_ref()
        .server()
        .surface_render_element(id, runtime.output.renderer(), (0., 0.).into())
        .unwrap()
        .into_iter()
        .map(SceneElement::from)
        .collect()
}
fn expect_error(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    bad: &mut Client,
    interface: &str,
    code: u32,
) {
    bad.connection.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while bad.connection.protocol_error().is_none() {
        assert!(
            Instant::now() < deadline,
            "explicit-sync error timed out: {interface}/{code}"
        );
        loop_.dispatch(Duration::from_millis(10), runtime).unwrap();
        if let Some(guard) = bad.queue.prepare_read() {
            let fd = guard.connection_fd();
            if poll(
                &mut [PollFd::new(&fd, PollFlags::IN)],
                Some(&Timespec::try_from(Duration::from_millis(20)).unwrap()),
            )
            .unwrap()
                > 0
                && let Err(error) = guard.read()
            {
                // The client backend maps wl_display.no_memory directly to
                // ENOMEM rather than retaining a protocol_error record.
                if interface == "wl_display" && code == 2 {
                    assert!(
                        matches!(error, wayland_client::backend::WaylandError::Io(ref error) if error.kind() == std::io::ErrorKind::OutOfMemory)
                    );
                    return;
                }
                break;
            }
        }
        if bad.queue.dispatch_pending(&mut bad.probe).is_err() {
            break;
        }
    }
    let error = bad.connection.protocol_error().unwrap();
    assert_eq!(error.object_interface, interface);
    assert_eq!(error.code, code);
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    restore: &afar_core::wayland::WindowId,
) {
    let node = runtime.output.dmabuf_capabilities().unwrap().device();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node.dev_path().unwrap())
        .unwrap();
    let device = DrmDeviceFd::new(DeviceFd::from(std::os::fd::OwnedFd::from(
        file.try_clone().unwrap(),
    )));
    let mut allocator = GbmAllocator::new(Device::new(file).unwrap(), GbmBufferFlags::RENDERING);
    let dma = allocate(
        &mut allocator,
        runtime.output.renderer(),
        [0xffff0000, 0xff00ff00, 0xff0000ff, 0xffffffff],
    );
    let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
    let root = surface(&client);
    let xdg = client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .get_xdg_surface(&root, &client.queue.handle(), ());
    let top = xdg.get_toplevel(&client.queue.handle(), ());
    let ext = extension(&client, &root);
    let acquire = Timeline::new(&client, &device);
    let release = Timeline::new(&client, &device);
    let buf = buffer(&client, &dma);
    root.commit();
    sync(loop_, runtime, &mut client);
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    let callback = Arc::new(AtomicBool::new(false));
    root.frame(&client.queue.handle(), callback.clone());
    points(&ext, &acquire, 1, &release, 1);
    root.attach(Some(&buf), 0, 0);
    root.damage_buffer(0, 0, 4, 1);
    root.commit();
    sync(loop_, runtime, &mut client);
    let (owner, id) = {
        let source = dispatcher.as_source_ref();
        let server = source.server();
        let win = server
            .windows()
            .find(|win| {
                server
                    .surface(win.surface_id())
                    .unwrap()
                    .client()
                    .unwrap()
                    .id()
                    == client.server_id
            })
            .unwrap();
        assert!(!win.is_mapped());
        (win.id().clone(), win.surface_id().clone())
    };
    assert!(!callback.load(Ordering::Relaxed));
    assert_eq!(release.value(), 0);
    let mut healthy = Client::connect(dispatcher.as_source_mut().server_mut());
    sync(loop_, runtime, &mut healthy);
    {
        let source = dispatcher.as_source_ref();
        let fd = source.server().as_fd();
        assert_eq!(
            poll(
                &mut [PollFd::new(&fd, PollFlags::IN)],
                Some(&Timespec::default())
            )
            .unwrap(),
            0,
            "unsignaled acquires must let the compositor sleep"
        );
    }
    // Wait on only the compositor fd: no client request or periodic timer may
    // be needed to notice acquire completion.
    acquire.signal(1);
    let before = runtime.output_updates;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !dispatcher
        .as_source_ref()
        .server()
        .window(&owner)
        .unwrap()
        .is_mapped()
    {
        loop_
            .dispatch(
                deadline
                    .checked_duration_since(Instant::now())
                    .expect("acquire wakeup timed out"),
                runtime,
            )
            .unwrap();
    }
    assert!(runtime.output_updates > before);
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&owner, (17, 19).into());
    let first_hold = dispatcher
        .as_source_ref()
        .server()
        .surface_content(&id)
        .unwrap();
    let first = content_scene(runtime, dispatcher, &id);
    check_gpu_pixels(runtime.output.renderer(), &first, RGBW);
    let callbacks = compose_callbacks(loop_, runtime, dispatcher, &id);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(25)),
        1
    );
    sync(loop_, runtime, &mut client);
    assert!(callback.load(Ordering::Relaxed));

    // The same wl_buffer is a new submission with a distinct release point.
    // Destroying the timeline protocol object must not invalidate the old point.
    let alias = acquire.alias(&client);
    alias.destroy();
    sync(loop_, runtime, &mut client);
    points(&ext, &acquire, 2, &release, 2);
    root.attach(Some(&buf), 0, 0);
    root.damage_buffer(0, 0, 4, 1);
    root.commit();
    sync(loop_, runtime, &mut client);
    assert_eq!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&id)
            .unwrap()
            .damage
            .current_commit(),
        first_hold.damage.current_commit()
    );
    acquire.signal(2);
    sync(loop_, runtime, &mut client);
    let second = content_scene(runtime, dispatcher, &id);
    check_gpu_pixels(runtime.output.renderer(), &second, RGBW);
    assert_eq!(release.value(), 0);
    drop(first_hold);
    drop(first);
    assert_eq!(release.value(), 1);

    assert!(dispatcher.as_source_mut().server_mut().disable_dmabuf());
    let withdrawn = Client::connect(dispatcher.as_source_mut().server_mut());
    assert!(withdrawn.probe.dmabuf.manager.is_some());
    assert!(withdrawn.probe.syncobj.is_some());
    check_gpu_pixels(runtime.output.renderer(), &second, RGBW);
    assert_eq!(release.value(), 1);
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .enable_dmabuf(runtime.output.dmabuf_capabilities().unwrap())
    );
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .enable_explicit_sync(runtime.output.explicit_sync_capabilities().unwrap())
    );

    // Recreating the per-surface extension must retain committed points and
    // install exactly one active object for duplicate-object validation.
    ext.destroy();
    let recreated = extension(&client, &root);
    sync(loop_, runtime, &mut client);
    recreated.destroy();
    acquire.wire.destroy();
    release.wire.destroy();
    let frame = render_scene(runtime, &second, Color32F::new(0., 0., 0., 1.));
    top.destroy();
    xdg.destroy();
    root.destroy();
    sync(loop_, runtime, &mut client);
    assert_eq!(
        release.value(),
        1,
        "GPU frame resources still own the second submission"
    );
    drop(retire_scene(loop_, runtime, frame.sync, second));
    assert_eq!(release.value(), 2);
    buf.destroy();
    sync(loop_, runtime, &mut client);
    println!(
        "passed: explicit-sync acquire wakes the event loop, unrelated clients stay responsive, real GPU pixels/callbacks, repeated wl_buffer submissions, timeline aliases and GPU-held release after surface destruction"
    );
    synchronized(loop_, runtime, dispatcher, &device, &dma);
    errors(loop_, runtime, dispatcher, &device, &dma);
    cleanup(loop_, runtime, dispatcher, &device, &dma);
    shutdown(loop_, runtime, &device, &dma);
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(restore)
    );
}

fn synchronized(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    device: &DrmDeviceFd,
    dma: &Dmabuf,
) {
    let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
    let parent = surface(&client);
    let child = surface(&client);
    let sub = client.probe.subcompositor.as_ref().unwrap().get_subsurface(
        &child,
        &parent,
        &client.queue.handle(),
        (),
    );
    let ext = extension(&client, &child);
    let acquire = Timeline::new(&client, device);
    let first_release = Timeline::new(&client, device);
    let last_release = Timeline::new(&client, device);
    let buf = buffer(&client, dma);
    points(&ext, &acquire, 1, &first_release, 1);
    child.attach(Some(&buf), 0, 0);
    child.commit();
    points(&ext, &acquire, 2, &last_release, 1);
    child.attach(Some(&buf), 0, 0);
    child.damage_buffer(0, 0, 4, 1);
    child.commit();
    sync(loop_, runtime, &mut client);
    let child_id = dispatcher
        .as_source_ref()
        .server()
        .surfaces()
        .find(|surface| {
            surface.client().unwrap().id() == client.server_id
                && smithay::wayland::compositor::get_parent(surface).is_some()
        })
        .unwrap()
        .id();
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&child_id)
            .is_none()
    );
    acquire.signal(2);
    sync(loop_, runtime, &mut client);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&child_id)
            .is_none(),
        "synchronized child still needs its parent commit"
    );
    parent.commit();
    sync(loop_, runtime, &mut client);
    assert_eq!(
        first_release.value(),
        1,
        "superseded cached submission was never sampled"
    );
    assert_eq!(last_release.value(), 0);
    let hold = content_scene(runtime, dispatcher, &child_id);
    check_gpu_pixels(runtime.output.renderer(), &hold, RGBW);
    // A cached detach must discard its preceding buffer and synchronization state.
    let discarded = Timeline::new(&client, device);
    points(&ext, &acquire, 3, &discarded, 1);
    child.attach(Some(&buf), 0, 0);
    child.commit();
    child.attach(None, 0, 0);
    child.commit();
    acquire.signal(3);
    parent.commit();
    sync(loop_, runtime, &mut client);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&child_id)
            .is_none()
    );
    assert_eq!(discarded.value(), 1);
    assert_eq!(last_release.value(), 0);
    ext.destroy();
    sub.destroy();
    child.destroy();
    parent.destroy();
    sync(loop_, runtime, &mut client);
    drop(hold);
    assert_eq!(last_release.value(), 1);
    buf.destroy();
    println!(
        "passed: synchronized child acquire/parent ordering, superseded cached release, cached detach and retained GPU snapshot"
    );
}

fn errors(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    device: &DrmDeviceFd,
    dma: &Dmabuf,
) {
    use sync_surface::Error as E;
    for case in 0..12 {
        let mut bad = Client::connect(dispatcher.as_source_mut().server_mut());
        let surface = surface(&bad);
        let ext = extension(&bad, &surface);
        let acquire = Timeline::new(&bad, device);
        let release = Timeline::new(&bad, device);
        let buf = buffer(&bad, dma);
        let (interface, code) = match case {
            0 | 11 => {
                if case == 11 {
                    ext.destroy();
                    let _new = extension(&bad, &surface);
                }
                let _duplicate = extension(&bad, &surface);
                (
                    "wp_linux_drm_syncobj_manager_v1",
                    manager::Error::SurfaceExists as u32,
                )
            }
            1 => {
                let fake = File::from(
                    memfd_create(c"afar-invalid-timeline", MemfdFlags::CLOEXEC).unwrap(),
                );
                let _invalid = bad.probe.syncobj.as_ref().unwrap().import_timeline(
                    fake.as_fd(),
                    &bad.queue.handle(),
                    (),
                );
                (
                    "wp_linux_drm_syncobj_manager_v1",
                    manager::Error::InvalidTimeline as u32,
                )
            }
            2 => {
                surface.destroy();
                ext.set_acquire_point(&acquire.wire, 0, 1);
                ("wp_linux_drm_syncobj_surface_v1", E::NoSurface as u32)
            }
            3 => {
                let file =
                    File::from(memfd_create(c"afar-syncobj-shm", MemfdFlags::CLOEXEC).unwrap());
                file.set_len(16).unwrap();
                let pool = bad.probe.shm.as_ref().unwrap().create_pool(
                    file.as_fd(),
                    16,
                    &bad.queue.handle(),
                    (),
                );
                let shm = pool.create_buffer(
                    0,
                    4,
                    1,
                    16,
                    wl_shm::Format::Argb8888,
                    &bad.queue.handle(),
                    Arc::new(AtomicUsize::new(0)),
                );
                surface.attach(Some(&shm), 0, 0);
                points(&ext, &acquire, 1, &release, 1);
                surface.commit();
                (
                    "wp_linux_drm_syncobj_surface_v1",
                    E::UnsupportedBuffer as u32,
                )
            }
            4..=6 => {
                if case != 5 {
                    ext.set_acquire_point(&acquire.wire, 0, 1);
                }
                if case != 4 {
                    ext.set_release_point(&release.wire, 0, 1);
                }
                surface.commit();
                ("wp_linux_drm_syncobj_surface_v1", E::NoBuffer as u32)
            }
            7..=9 => {
                surface.attach(Some(&buf), 0, 0);
                if case == 8 {
                    ext.set_release_point(&release.wire, 0, 1);
                }
                if case == 9 {
                    ext.set_acquire_point(&acquire.wire, 0, 1);
                }
                surface.commit();
                (
                    "wp_linux_drm_syncobj_surface_v1",
                    if case == 9 {
                        E::NoReleasePoint as u32
                    } else {
                        E::NoAcquirePoint as u32
                    },
                )
            }
            _ => {
                ext.set_acquire_point(&acquire.wire, 0, 2);
                ext.set_release_point(&acquire.wire, 0, 1);
                surface.attach(Some(&buf), 0, 0);
                surface.commit();
                (
                    "wp_linux_drm_syncobj_surface_v1",
                    E::ConflictingPoints as u32,
                )
            }
        };
        expect_error(loop_, runtime, &mut bad, interface, code);
        let mut healthy = Client::connect(dispatcher.as_source_mut().server_mut());
        sync(loop_, runtime, &mut healthy);
    }
    println!(
        "passed: explicit-sync duplicate/recreated objects, invalid timeline FD, destroyed surface, unsupported buffer, missing buffers/points, conflicting points and client isolation"
    );
}

fn cleanup(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    device: &DrmDeviceFd,
    dma: &Dmabuf,
) {
    // Destroying an unsignaled child in a parent transaction must release the
    // parent's remaining work, without waiting for that dead child's producer.
    let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
    let parent = surface(&client);
    let child = surface(&client);
    let sub = client.probe.subcompositor.as_ref().unwrap().get_subsurface(
        &child,
        &parent,
        &client.queue.handle(),
        (),
    );
    let ext = extension(&client, &child);
    let acquire = Timeline::new(&client, device);
    let release = Timeline::new(&client, device);
    let buf = buffer(&client, dma);
    points(&ext, &acquire, 1, &release, 1);
    child.attach(Some(&buf), 0, 0);
    child.commit();
    parent.attach(Some(&buf), 0, 0);
    parent.damage_buffer(0, 0, 4, 1);
    parent.commit();
    sync(loop_, runtime, &mut client);
    child.destroy();
    sub.destroy();
    sync(loop_, runtime, &mut client);
    assert_eq!(release.value(), 1);
    let parent_id = dispatcher
        .as_source_ref()
        .server()
        .surfaces()
        .find(|surface| surface.client().unwrap().id() == client.server_id)
        .unwrap()
        .id();
    let scene = content_scene(runtime, dispatcher, &parent_id);
    assert!(
        !scene.is_empty(),
        "dead child's acquire must not strand the parent transaction"
    );
    check_gpu_pixels(runtime.output.renderer(), &scene, RGBW);
    drop(scene);
    let mut stalled = Client::connect(dispatcher.as_source_mut().server_mut());
    let stalled_surface = surface(&stalled);
    let ext = extension(&stalled, &stalled_surface);
    let acquire = Timeline::new(&stalled, device);
    let released = Timeline::new(&stalled, device);
    let buf = buffer(&stalled, dma);
    for _ in 0..129 {
        points(&ext, &acquire, 1, &released, 1);
        stalled_surface.attach(Some(&buf), 0, 0);
        stalled_surface.commit();
    }
    expect_error(loop_, runtime, &mut stalled, "wl_display", 2);
    let mut survivor = Client::connect(dispatcher.as_source_mut().server_mut());
    sync(loop_, runtime, &mut survivor);
    let live = surface(&survivor);
    let extension = extension(&survivor, &live);
    let acquire = Timeline::new(&survivor, device);
    let release = Timeline::new(&survivor, device);
    let buf = buffer(&survivor, dma);
    points(&extension, &acquire, 1, &release, 1);
    live.attach(Some(&buf), 0, 0);
    live.commit();
    sync(loop_, runtime, &mut survivor);
    let live_id = dispatcher
        .as_source_ref()
        .server()
        .surfaces()
        .find(|surface| surface.client().unwrap().id() == survivor.server_id)
        .unwrap()
        .id();
    let configuration = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let identity = dispatcher
        .as_source_ref()
        .server()
        .output_identity()
        .unwrap();
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .remove_output(&identity)
    );
    assert!(dispatcher.as_source_mut().server_mut().disable_dmabuf());
    dispatcher
        .as_source_mut()
        .server_mut()
        .clear_render_cache(runtime.output.renderer())
        .unwrap();
    dispatcher
        .as_source_mut()
        .server_mut()
        .release_explicit_sync_device();
    sync(loop_, runtime, &mut survivor);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&live_id)
            .is_none()
    );
    assert_eq!(
        release.value(),
        0,
        "closing the timeline device must not signal an acquire"
    );
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .enable_dmabuf(runtime.output.dmabuf_capabilities().unwrap())
    );
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .enable_explicit_sync(runtime.output.explicit_sync_capabilities().unwrap())
    );
    sync(loop_, runtime, &mut survivor);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&live_id)
            .is_none()
    );
    assert_eq!(
        release.value(),
        0,
        "reimporting timelines must preserve pending acquire waits"
    );
    acquire.signal(1);
    sync(loop_, runtime, &mut survivor);
    assert_eq!(release.value(), 0);
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .surface_content(&live_id)
            .is_some()
    );
    let restored = content_scene(runtime, dispatcher, &live_id);
    check_gpu_pixels(runtime.output.renderer(), &restored, RGBW);
    drop(restored);
    let pending_release = Timeline::new(&survivor, device);
    points(&extension, &acquire, 2, &pending_release, 1);
    live.attach(Some(&buf), 0, 0);
    live.commit();
    sync(loop_, runtime, &mut survivor);
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .publish_output(OutputDescription::nested(), configuration)
    );
    survivor.socket.shutdown(std::net::Shutdown::Both).unwrap();
    sync(loop_, runtime, &mut client);
    assert_eq!(
        release.value(),
        1,
        "disconnect must release unused pending submissions"
    );
    assert_eq!(pending_release.value(), 1);
    parent.destroy();
    sync(loop_, runtime, &mut client);
    println!(
        "passed: dead child acquire cleanup, bounded acquire admission, output removal, timeline device replacement and unsignaled disconnect release"
    );
}

fn shutdown(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    device: &DrmDeviceFd,
    dma: &Dmabuf,
) {
    let mut server = WaylandServer::new().unwrap();
    assert!(server.enable_dmabuf(runtime.output.dmabuf_capabilities().unwrap()));
    assert!(server.enable_explicit_sync(runtime.output.explicit_sync_capabilities().unwrap()));
    let mut client = Client::connect(&mut server);
    let root = surface(&client);
    let extension = extension(&client, &root);
    let acquire = Timeline::new(&client, device);
    let buffer = buffer(&client, dma);
    let high_point = (1u64 << 32) + 1;
    points(&extension, &acquire, high_point, &acquire, high_point + 1);
    root.attach(Some(&buffer), 0, 0);
    root.damage_buffer(0, 0, 4, 1);
    root.commit();
    acquire.signal(high_point);
    client.sync_with(|| {
        server.dispatch().unwrap();
        server
            .prepare_dmabuf_imports(runtime.output.renderer())
            .unwrap();
    });
    let id = server.surfaces().next().unwrap().id();
    let scene: Vec<_> = server
        .surface_render_element(&id, runtime.output.renderer(), (0., 0.).into())
        .unwrap()
        .into_iter()
        .map(SceneElement::from)
        .collect();
    assert!(!scene.is_empty());
    check_gpu_pixels(runtime.output.renderer(), &scene, RGBW);
    let frame = render_scene(runtime, &scene, Color32F::new(0., 0., 0., 1.));
    server.shutdown().unwrap();
    drop(server);
    drop(client);
    assert_eq!(
        acquire.value(),
        high_point,
        "server teardown cannot retire an outstanding GPU snapshot"
    );
    drop(retire_scene(loop_, runtime, frame.sync, scene));
    assert_eq!(
        acquire.value(),
        high_point + 1,
        "timeline keeps its DRM device alive until the last buffer reader retires"
    );
    println!(
        "passed: explicit-sync timeline and GPU snapshots survive Wayland server teardown until safe release"
    );
}
