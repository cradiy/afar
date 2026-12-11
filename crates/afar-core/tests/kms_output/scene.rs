use super::*;
use afar_core::{
    backend::{DeviceRenderer, DirectFrame, DirectOutput},
    composition::OutputGeometry,
    wayland::{WaylandServer, WaylandSource},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
};
use smithay::{
    backend::{
        allocator::dmabuf::AsDmabuf,
        renderer::{Bind, Color32F, ExportMem},
    },
    utils::{Rectangle, Transform},
};
use std::{
    fs::File,
    os::unix::{fs::FileExt, net::UnixStream},
    sync::atomic::AtomicUsize,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[path = "scene/locking.rs"]
mod locking;
#[path = "scene/output.rs"]
mod output;

#[derive(Default)]
struct NativeState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    output: output::OutputProbe,
    locking: locking::LockProbe,
}

impl Dispatch<wl_registry::WlRegistry, ()> for NativeState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 5, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 2, qh, ())),
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, 7, qh, ())),
                _ => {
                    state.output.global(registry, name, &interface, qh);
                    state.locking.global(registry, name, &interface, qh);
                }
            }
        } else if let wl_registry::Event::GlobalRemove { name } = event {
            state.output.events.push(output::Event::Removed(name));
        }
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for NativeState {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for NativeState {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}
impl Dispatch<wl_callback::WlCallback, Arc<AtomicUsize>> for NativeState {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        done: &Arc<AtomicUsize>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        done.fetch_add(1, Ordering::Relaxed);
    }
}
impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicUsize>> for NativeState {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        releases: &Arc<AtomicUsize>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        releases.fetch_add(1, Ordering::Relaxed);
    }
}
delegate_noop!(NativeState: wl_compositor::WlCompositor);
delegate_noop!(NativeState: ignore wl_shm::WlShm);
delegate_noop!(NativeState: wl_shm_pool::WlShmPool);
delegate_noop!(NativeState: ignore xdg_toplevel::XdgToplevel);

struct NativeClient {
    connection: Connection,
    queue: EventQueue<NativeState>,
    state: NativeState,
    socket: UnixStream,
}

impl NativeClient {
    fn new(server: &mut WaylandServer) -> Self {
        let (server_socket, client_socket) = UnixStream::pair().unwrap();
        server.insert_client(server_socket).unwrap();
        let connection = Connection::from_socket(client_socket.try_clone().unwrap()).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        Self {
            connection,
            queue,
            state: NativeState::default(),
            socket: client_socket,
        }
    }

    fn sync(&mut self, event_loop: &mut EventLoop<Observed>, observed: &mut Observed) {
        let done = Arc::new(AtomicUsize::new(0));
        self.connection
            .display()
            .sync(&self.queue.handle(), done.clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while done.load(Ordering::Relaxed) == 0 {
            self.connection.flush().unwrap();
            event_loop
                .dispatch(Duration::from_millis(20), observed)
                .unwrap();
            self.queue.dispatch_pending(&mut self.state).unwrap();
            if done.load(Ordering::Relaxed) != 0 {
                break;
            }
            if let Some(read) = self.queue.prepare_read() {
                let fd = read.connection_fd();
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .expect("native client roundtrip timed out");
                assert_ne!(
                    poll(
                        &mut [PollFd::new(&fd, PollFlags::IN)],
                        Some(&Timespec::try_from(remaining).unwrap())
                    )
                    .unwrap(),
                    0
                );
                read.read().unwrap();
            }
        }
    }

    fn buffer(&self) -> (wl_buffer::WlBuffer, Arc<AtomicUsize>) {
        let file = File::from(memfd_create(c"afar-direct-client", MemfdFlags::CLOEXEC).unwrap());
        let mut pixels = Vec::new();
        for y in 0..24 {
            for x in 0..32 {
                let color: u32 = match (x < 16, y < 12) {
                    (true, true) => 0xffff0000,
                    (false, true) => 0xff00ff00,
                    (true, false) => 0xff0000ff,
                    (false, false) => 0xffffffff,
                };
                pixels.extend(color.to_ne_bytes());
            }
        }
        file.set_len(pixels.len() as u64).unwrap();
        file.write_all_at(&pixels, 0).unwrap();
        let pool = self.state.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &self.queue.handle(),
            (),
        );
        let releases = Arc::new(AtomicUsize::new(0));
        let buffer = pool.create_buffer(
            0,
            32,
            24,
            128,
            wl_shm::Format::Argb8888,
            &self.queue.handle(),
            releases.clone(),
        );
        pool.destroy();
        (buffer, releases)
    }

    fn frame(&self, surface: &wl_surface::WlSurface) -> Arc<AtomicUsize> {
        let done = Arc::new(AtomicUsize::new(0));
        surface.frame(&self.queue.handle(), done.clone());
        done
    }
}

pub(super) fn gpu_complete(
    event_loop: &mut EventLoop<Observed>,
    observed: &mut Observed,
    frame: DirectFrame,
) -> DirectFrame {
    event_loop
        .handle()
        .insert_source(
            frame.completion().unwrap(),
            |(frame, result), _, observed| {
                result.unwrap();
                observed.direct_ready = Some(frame)
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while observed.direct_ready.is_none() {
        assert!(Instant::now() < deadline, "scene GPU completion timed out");
        event_loop
            .dispatch(Duration::from_millis(20), observed)
            .unwrap();
    }
    observed.direct_ready.take().unwrap()
}

fn draw(
    output: &mut DirectOutput,
    kms: &Dispatcher<'static, KmsSource<GbmFrame>, Observed>,
    graphics: &mut DeviceRenderer,
    wayland: &Dispatcher<'static, WaylandSource, Observed>,
) -> DirectFrame {
    let identity = wayland.as_source_ref().server().output_identity();
    output
        .render(
            kms.as_source_mut().device_mut(),
            graphics,
            identity.as_ref(),
            wayland.as_source_mut().server_mut(),
            Color32F::new(0., 0., 0., 1.),
            Default::default(),
        )
        .unwrap()
        .unwrap()
}

fn assert_pixels(graphics: &mut DeviceRenderer, frame: &DirectFrame, visible: bool) {
    let quadrants = if visible {
        [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
        ]
    } else {
        [[0, 0, 0, 255]; 4]
    };
    assert_scanout_pixels(
        graphics,
        frame,
        Rectangle::new((17, 23).into(), (32, 24).into()),
        quadrants,
    );
}

fn assert_scanout_pixels(
    graphics: &mut DeviceRenderer,
    frame: &DirectFrame,
    region: Rectangle<i32, smithay::utils::Buffer>,
    quadrants: [[u8; 4]; 4],
) {
    let mut dmabuf = frame.target().buffer().export().unwrap();
    let renderer = graphics.renderer();
    let target = renderer.bind(&mut dmabuf).unwrap();
    let mapping = renderer
        .copy_framebuffer(&target, region, Fourcc::Abgr8888)
        .unwrap();
    let bytes = renderer.map_texture(&mapping).unwrap();
    let w = region.size.w as usize;
    let h = region.size.h as usize;
    for ((x, y), expected) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)]
        .into_iter()
        .zip(quadrants)
    {
        let offset = (y * w + x) * 4;
        assert_eq!(
            &bytes[offset..offset + 4],
            &expected,
            "scene sample ({x}, {y}) in {region:?}"
        );
    }
}

#[test]
#[ignore = "requires AFAR_KMS_TEST_DEVICE with GBM/EGL and XKB data; composes native Wayland windows only on that isolated or authorized device"]
fn native_scene_callbacks_follow_kms_and_gpu_resources_survive_unmap_and_session_pause() {
    let _device = KMS_DEVICE.lock().unwrap();
    let super::fixture::GbmHarness {
        control,
        kms,
        mut event_loop,
        mut observed,
        probe,
        id,
        registration,
    } = super::fixture::GbmHarness::new();
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    let (description, selected) = kms
        .as_source_ref()
        .device()
        .describe_output(observed.snapshots.last().unwrap(), &id)
        .unwrap();
    let raw = observed
        .snapshots
        .last()
        .unwrap()
        .connectors()
        .iter()
        .find(|connector| {
            connector.handle == kms.as_source_ref().device().output(&id).unwrap().connector
        })
        .unwrap();
    assert!(description.name.ends_with(&raw.name));
    assert_ne!(description.name, "afar-nested-0");
    let configuration = afar_core::wayland::OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: selected.size,
        refresh_millihertz: selected.refresh,
        scale: 1.0,
        location: (-40, 11).into(),
    };
    assert!(server.publish_output(description.clone(), configuration));
    let mut client = NativeClient::new(&mut server);
    let wayland = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        move |_, server, _: &mut Observed| {
            let unplaced: Vec<_> = server
                .windows()
                .filter(|window| window.is_mapped() && window.location().is_none())
                .map(|window| window.id().clone())
                .collect();
            for id in unplaced {
                server.place_window(
                    &id,
                    configuration.location + smithay::utils::Point::from((17, 23)),
                );
            }
            Ok(smithay::reexports::calloop::PostAction::Continue)
        },
    );
    let wayland_registration = event_loop
        .handle()
        .register_dispatcher(wayland.clone())
        .unwrap();
    client.sync(&mut event_loop, &mut observed);
    client.sync(&mut event_loop, &mut observed);
    let old_output = client.state.output.check(&description, configuration);
    let surface = client
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg =
        client
            .state
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
    let toplevel = xdg.get_toplevel(&client.queue.handle(), ());
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    let (buffer, _) = client.buffer();
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 32, 24);
    let first_callback = client.frame(&surface);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(wayland.as_source_ref().server().stacked_windows().len(), 1);
    assert!(client.state.output.events.contains(&output::Event::Enter(
        surface.id().protocol_id(),
        old_output
    )));
    let info = kms.as_source_ref().device().output(&id).unwrap();
    let (width, height) = info.pending_mode.size();
    let geometry = OutputGeometry {
        size: (i32::from(width), i32::from(height)).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    };
    let mut graphics = DeviceRenderer::new(control.0.clone()).unwrap();
    let mut output =
        DirectOutput::new(kms.as_source_ref().device(), &id, &mut graphics, geometry).unwrap();
    for index in 0..2 {
        assert_eq!(output.request_update(), index == 0);
        let frame = draw(&mut output, &kms, &mut graphics, &wayland);
        if index == 0 {
            for _ in 0..8 {
                assert!(!output.request_update());
            }
        }
        let frame = gpu_complete(&mut event_loop, &mut observed, frame);
        assert_pixels(&mut graphics, &frame, true);
        let progress = output
            .gpu_ready(frame, kms.as_source_mut().device_mut())
            .unwrap();
        assert!(!progress.redraw && progress.callbacks_sent == 0);
        client.sync(&mut event_loop, &mut observed);
        assert_eq!(
            first_callback.load(Ordering::Relaxed),
            usize::from(index > 0),
            "GPU completion must not send the captured frame callback"
        );
        let event = next_event(&mut event_loop, &mut observed);
        let progress = output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(10 + index as u64),
            )
            .unwrap();
        assert_eq!(progress.callbacks_sent, usize::from(index == 0));
        assert_eq!(
            progress.redraw,
            index == 0,
            "coalesced updates wake exactly once"
        );
        client.sync(&mut event_loop, &mut observed);
        assert_eq!(first_callback.load(Ordering::Relaxed), 1);
    }

    let paced = client.frame(&surface);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert!(output.request_update());
    let current = control.get_crtc(info.crtc).unwrap().framebuffer();
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(paced.load(Ordering::Relaxed), 0);
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        current,
        "unchanged callbacks must pace the current framebuffer"
    );
    let event = next_event(&mut event_loop, &mut observed);
    assert_eq!(
        output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(30)
            )
            .unwrap()
            .callbacks_sent,
        1
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(paced.load(Ordering::Relaxed), 1);

    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let blue = [0, 0, 255, 255];
    let white = [255, 255, 255, 255];
    for (transform, region, quadrants) in [
        (
            Transform::_90,
            Rectangle::new((23, i32::from(height) - 49).into(), (24, 32).into()),
            [green, white, red, blue],
        ),
        (
            Transform::Flipped90,
            Rectangle::new((23, 17).into(), (24, 32).into()),
            [red, blue, green, white],
        ),
        (
            Transform::Normal,
            Rectangle::new((17, 23).into(), (32, 24).into()),
            [red, green, blue, white],
        ),
    ] {
        let mut source = wayland.as_source_mut();
        let server = source.server_mut();
        let identity = server.output_identity().unwrap();
        assert!(server.configure_output(
            &identity,
            afar_core::wayland::OutputConfiguration {
                transform,
                ..configuration
            }
        ));
        drop(source);
        assert!(output.request_update());
        let frame = draw(&mut output, &kms, &mut graphics, &wayland);
        let frame = gpu_complete(&mut event_loop, &mut observed, frame);
        assert_scanout_pixels(&mut graphics, &frame, region, quadrants);
        output
            .gpu_ready(frame, kms.as_source_mut().device_mut())
            .unwrap();
        let event = next_event(&mut event_loop, &mut observed);
        output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(31),
            )
            .unwrap();
    }

    locking::disabled_output(
        &mut output,
        &kms,
        &mut graphics,
        &wayland,
        &mut client,
        &mut event_loop,
        &mut observed,
    );

    let cancelled = client.frame(&surface);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert!(output.request_update());
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    output.suspend();
    kms.as_source_mut().device_mut().pause();
    kms.as_source_mut().device_mut().activate().unwrap();
    assert!(!output.resume());
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    assert!(
        output
            .gpu_ready(frame, kms.as_source_mut().device_mut())
            .unwrap()
            .redraw
    );
    assert!(
        observed.events.is_empty(),
        "a pre-activation scene must not submit or pace"
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(cancelled.load(Ordering::Relaxed), 0);
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert_eq!(
        output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(40)
            )
            .unwrap()
            .callbacks_sent,
        1
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(cancelled.load(Ordering::Relaxed), 1);

    let (replacement, releases) = client.buffer();
    let unmapped = client.frame(&surface);
    surface.attach(Some(&replacement), 0, 0);
    surface.damage_buffer(0, 0, 32, 24);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert!(output.request_update());
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    surface.attach(None, 0, 0);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(wayland.as_source_ref().server().stacked_windows().len(), 0);
    assert_eq!(
        releases.load(Ordering::Relaxed),
        0,
        "an unmapped client's buffer remains owned by the in-flight scene"
    );
    assert!(!output.request_update());
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(
        releases.load(Ordering::Relaxed),
        1,
        "sampled client buffers retire before the composed target leaves scanout"
    );
    let event = next_event(&mut event_loop, &mut observed);
    let progress = output
        .kms_event(
            event,
            kms.as_source_mut().device_mut(),
            wayland.as_source_mut().server_mut(),
            &mut graphics,
            Duration::from_millis(50),
        )
        .unwrap();
    assert_eq!(progress.callbacks_sent, 0);
    assert!(progress.redraw);
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    assert_pixels(&mut graphics, &frame, false);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert!(
        !output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(60)
            )
            .unwrap()
            .redraw
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(
        unmapped.load(Ordering::Relaxed),
        0,
        "unmapped trees must not receive stale callbacks"
    );

    toplevel.destroy();
    xdg.destroy();
    surface.destroy();
    client.sync(&mut event_loop, &mut observed);
    let surface = client
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg =
        client
            .state
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
    let toplevel = xdg.get_toplevel(&client.queue.handle(), ());
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    let (buffer, _) = client.buffer();
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 32, 24);
    let waiting = client.frame(&surface);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert!(output.request_update());
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);

    // Keep the notifier unregistered while the old output's event queues. A
    // new output on that CRTC must retain its ready frame until the event drains.
    event_loop.handle().remove(registration);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    output.close();
    let identity = wayland.as_source_ref().server().output_identity().unwrap();
    assert!(
        wayland
            .as_source_mut()
            .server_mut()
            .remove_output(&identity)
    );
    kms.as_source_mut().device_mut().remove_output(&id).unwrap();
    drop(output);
    let snapshot = observed.snapshots.last().unwrap();
    let plan = snapshot.plan_crtcs(&[info.connector], None).unwrap();
    let new_id = kms
        .as_source_mut()
        .device_mut()
        .create_output(snapshot, &plan, info.connector, info.pending_mode)
        .unwrap();
    let (new_description, new_mode) = kms
        .as_source_ref()
        .device()
        .describe_output(snapshot, &new_id)
        .unwrap();
    assert_eq!(new_mode.size, configuration.size);
    assert_eq!(new_mode.refresh, configuration.refresh_millihertz);
    assert!(
        wayland
            .as_source_mut()
            .server_mut()
            .publish_output(new_description.clone(), configuration)
    );
    let mut output = DirectOutput::new(
        kms.as_source_ref().device(),
        &new_id,
        &mut graphics,
        geometry,
    )
    .unwrap();
    assert!(output.request_update());
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    assert_pixels(&mut graphics, &frame, true);
    assert!(
        !output
            .gpu_ready(frame, kms.as_source_mut().device_mut())
            .unwrap()
            .redraw
    );
    assert_eq!(
        control.get_crtc(info.crtc).unwrap().framebuffer(),
        None,
        "the ready frame must wait for the old CRTC event"
    );
    client.sync(&mut event_loop, &mut observed);
    client.sync(&mut event_loop, &mut observed);
    let new_output = client.state.output.check(&new_description, configuration);
    assert_ne!(old_output, new_output);
    assert!(client.state.output.events.contains(&output::Event::Leave(
        surface.id().protocol_id(),
        old_output
    )));
    assert!(client.state.output.events.contains(&output::Event::Enter(
        surface.id().protocol_id(),
        new_output
    )));
    assert_eq!(waiting.load(Ordering::Relaxed), 0);
    let registration = event_loop
        .handle()
        .register_dispatcher(kms.clone())
        .unwrap();
    let old = next_event(&mut event_loop, &mut observed);
    assert!(matches!(&old, KmsEvent::Discarded { output } if output == &id));
    assert_eq!(
        output
            .kms_event(
                old,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(70)
            )
            .unwrap()
            .callbacks_sent,
        0
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(
        waiting.load(Ordering::Relaxed),
        0,
        "retrying a ready frame is still not presentation"
    );
    let event = next_event(&mut event_loop, &mut observed);
    assert!(matches!(&event, KmsEvent::Presented { output, .. } if output == &new_id));
    assert_eq!(
        output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(80)
            )
            .unwrap()
            .callbacks_sent,
        1
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(waiting.load(Ordering::Relaxed), 1);

    let late = client.frame(&surface);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert!(output.request_update());
    let old_work = draw(&mut output, &kms, &mut graphics, &wayland);
    output.close();
    drop(output);
    let mut output = DirectOutput::new(
        kms.as_source_ref().device(),
        &new_id,
        &mut graphics,
        geometry,
    )
    .unwrap();
    assert!(output.request_update());
    let old_work = gpu_complete(&mut event_loop, &mut observed, old_work);
    assert!(
        !output
            .gpu_ready(old_work, kms.as_source_mut().device_mut())
            .unwrap()
            .redraw
    );
    assert!(
        observed.events.is_empty(),
        "a retired coordinator must not submit into its replacement"
    );
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert_eq!(
        output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(90)
            )
            .unwrap()
            .callbacks_sent,
        1
    );
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(late.load(Ordering::Relaxed), 1);

    let closed = client.frame(&surface);
    surface.commit();
    client.sync(&mut event_loop, &mut observed);
    assert!(output.request_update());
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    output.close();
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    assert!(
        !output
            .gpu_ready(frame, kms.as_source_mut().device_mut())
            .unwrap()
            .redraw
    );
    assert!(observed.events.is_empty());
    client.sync(&mut event_loop, &mut observed);
    assert_eq!(closed.load(Ordering::Relaxed), 0);
    drop(output);

    let mut output = DirectOutput::new(
        kms.as_source_ref().device(),
        &new_id,
        &mut graphics,
        geometry,
    )
    .unwrap();
    assert!(output.request_update());
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    client.socket.shutdown(std::net::Shutdown::Both).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while wayland.as_source_ref().server().windows().len() != 0 {
        assert!(
            Instant::now() < deadline,
            "disconnected native window did not retire"
        );
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    assert_eq!(wayland.as_source_ref().server().surfaces().len(), 0);
    assert!(!output.request_update());
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    assert_pixels(&mut graphics, &frame, true);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    let progress = output
        .kms_event(
            event,
            kms.as_source_mut().device_mut(),
            wayland.as_source_mut().server_mut(),
            &mut graphics,
            Duration::from_millis(100),
        )
        .unwrap();
    assert_eq!(progress.callbacks_sent, 0);
    assert!(progress.redraw);
    let frame = draw(&mut output, &kms, &mut graphics, &wayland);
    let frame = gpu_complete(&mut event_loop, &mut observed, frame);
    assert_pixels(&mut graphics, &frame, false);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(&mut event_loop, &mut observed);
    assert!(
        !output
            .kms_event(
                event,
                kms.as_source_mut().device_mut(),
                wayland.as_source_mut().server_mut(),
                &mut graphics,
                Duration::from_millis(110)
            )
            .unwrap()
            .redraw
    );
    output.close();
    drop(toplevel);
    drop(xdg);
    drop(surface);
    drop(client);
    wayland.as_source_mut().server_mut().shutdown().unwrap();
    wayland
        .as_source_mut()
        .server_mut()
        .clear_render_cache(graphics.renderer())
        .unwrap();
    event_loop.handle().remove(wayland_registration);
    drop(wayland);
    probe.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !observed.stopped {
        assert!(Instant::now() < deadline);
        event_loop
            .dispatch(Duration::from_millis(20), &mut observed)
            .unwrap();
    }
    event_loop.handle().remove(registration);
    drop(kms);
    drop(output);
    drop(graphics);
}
