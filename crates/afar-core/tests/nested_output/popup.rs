use super::*;
use afar_core::wayland::{PopupId, WindowId};
use wayland_client::Proxy;
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner};

#[path = "popup/grab.rs"]
mod grab;

#[derive(Debug)]
enum Event {
    Configure(u32, (i32, i32, i32, i32)),
    Serial(u32, u32),
    Done(u32),
}
type Log = Arc<std::sync::Mutex<Vec<Event>>>;
impl Dispatch<xdg_popup::XdgPopup, Log> for Probe {
    fn event(
        _: &mut Self,
        popup: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = popup.id().protocol_id();
        log.lock().unwrap().push(match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => Event::Configure(id, (x, y, width, height)),
            xdg_popup::Event::PopupDone => Event::Done(id),
            _ => panic!("unexpected popup event"),
        });
    }
}
impl Dispatch<xdg_surface::XdgSurface, Log> for Probe {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            log.lock()
                .unwrap()
                .push(Event::Serial(surface.id().protocol_id(), serial));
        }
    }
}
delegate_noop!(Probe: xdg_positioner::XdgPositioner);
fn sync(loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| loop_.dispatch(Duration::from_millis(20), runtime).unwrap());
}
fn positioner(
    client: &Client,
    size: (i32, i32),
    offset: (i32, i32),
) -> xdg_positioner::XdgPositioner {
    let pos = client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&client.queue.handle(), ());
    pos.set_size(size.0, size.1);
    pos.set_anchor_rect(0, 0, 1, 1);
    pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    pos.set_offset(offset.0, offset.1);
    pos.set_constraint_adjustment(
        xdg_positioner::ConstraintAdjustment::SlideX | xdg_positioner::ConstraintAdjustment::SlideY,
    );
    pos.set_reactive();
    pos
}
struct Pop {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    role: xdg_popup::XdgPopup,
    log: Log,
}
impl Pop {
    fn new(
        client: &Client,
        parent: &xdg_surface::XdgSurface,
        pos: &xdg_positioner::XdgPositioner,
        log: &Log,
    ) -> Self {
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&client.queue.handle(), ());
        let xdg = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &client.queue.handle(),
            log.clone(),
        );
        let role = xdg.get_popup(Some(parent), pos, &client.queue.handle(), log.clone());
        Self {
            surface,
            xdg,
            role,
            log: log.clone(),
        }
    }
    fn serial(&self) -> u32 {
        self.log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::Serial(id, serial) if *id == self.xdg.id().protocol_id() => Some(*serial),
                _ => None,
            })
            .unwrap()
    }
    fn geometry(&self) -> (i32, i32, i32, i32) {
        self.log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::Configure(id, geometry) if *id == self.role.id().protocol_id() => {
                    Some(*geometry)
                }
                _ => None,
            })
            .unwrap()
    }
    fn id(&self, server: &WaylandServer, owner: &WindowId) -> PopupId {
        let root = server.window(owner).unwrap().surface_id();
        server
            .popups()
            .find(|popup| {
                popup.surface_id().same_client_as(root)
                    && popup.surface_id().protocol_id() == self.surface.id().protocol_id()
            })
            .unwrap()
            .id()
            .clone()
    }
}
fn bitmap(client: &Client, size: (i32, i32), color: u32) -> wl_buffer::WlBuffer {
    let file = File::from(memfd_create(c"afar-popup-test", MemfdFlags::CLOEXEC).unwrap());
    let bytes = color.to_ne_bytes().repeat((size.0 * size.1) as usize);
    file.set_len(bytes.len() as u64).unwrap();
    file.write_all_at(&bytes, 0).unwrap();
    let pool = client.probe.shm.as_ref().unwrap().create_pool(
        file.as_fd(),
        bytes.len() as i32,
        &client.queue.handle(),
        (),
    );
    let buffer = pool.create_buffer(
        0,
        size.0,
        size.1,
        size.0 * 4,
        wl_shm::Format::Xrgb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    buffer
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    owner: &WindowId,
    parent: &xdg_surface::XdgSurface,
) {
    let original = dispatcher
        .as_source_ref()
        .server()
        .window(owner)
        .unwrap()
        .location()
        .unwrap();
    let keyboard = dispatcher
        .as_source_ref()
        .server()
        .keyboard_focus()
        .cloned();
    dispatcher
        .as_source_mut()
        .server_mut()
        .handle_pointer_event(&WinitEvent::PointerLeft, (0, 0).into(), 1.0.into());
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(owner, (0, 0).into());
    sync(loop_, runtime, client);
    let log = Log::default();
    let pos = positioner(client, (3, 1), (0, -1));
    let popup = Pop::new(client, parent, &pos, &log);
    popup.xdg.set_window_geometry(0, 0, 3, 1);
    popup.surface.commit();
    sync(loop_, runtime, client);
    assert_eq!(popup.geometry(), (1, 0, 3, 1));
    popup.xdg.ack_configure(popup.serial());
    let view = scaling::viewport(client, &popup.surface, (3, 1));
    let fractional = scaling::fractional(client, &popup.surface);
    let white = bitmap(client, (6, 2), 0xffffffff);
    let done = Arc::new(AtomicBool::new(false));
    popup.surface.frame(&client.queue.handle(), done.clone());
    popup.surface.attach(Some(&white), 0, 0);
    popup.surface.damage_buffer(0, 0, 6, 2);
    popup.surface.commit();
    sync(loop_, runtime, client);
    let id = popup.id(dispatcher.as_source_ref().server(), owner);
    assert!(client.probe.output.members.contains(&popup.surface.id()));
    dispatcher
        .as_source_mut()
        .server_mut()
        .pointer_motion((1.5, 0.5).into(), smithay::backend::input::InputTime::now());
    if !runtime.host_input {
        // Host activity must not revoke the injected seat or dismiss its popup.
        runtime.host_event(WinitEvent::Focus(false));
        runtime.host_event(WinitEvent::PointerLeft);
    }
    sync(loop_, runtime, client);
    assert_eq!(
        dispatcher.as_source_ref().server().pointer_focus(),
        Some(
            dispatcher
                .as_source_ref()
                .server()
                .popup(&id)
                .unwrap()
                .surface_id()
                .clone()
        )
    );
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        keyboard.as_ref()
    );
    let child_pos = positioner(client, (1, 1), (1, -1));
    let child = Pop::new(client, &popup.xdg, &child_pos, &log);
    child.surface.commit();
    sync(loop_, runtime, client);
    child.xdg.ack_configure(child.serial());
    let red = bitmap(client, (1, 1), 0xffff0000);
    let child_done = Arc::new(AtomicBool::new(false));
    child
        .surface
        .frame(&client.queue.handle(), child_done.clone());
    child.surface.attach(Some(&red), 0, 0);
    child.surface.damage_buffer(0, 0, 1, 1);
    child.surface.commit();
    sync(loop_, runtime, client);
    let child_id = child.id(dispatcher.as_source_ref().server(), owner);
    let mut scene = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(
        runtime.output.renderer(),
        &scene,
        [0xff563412, 0xffffffff, 0xffffffff, 0xff0000ff],
    );
    scene.clear();
    let scale = runtime.output.geometry().scale;
    scene = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), scale)
        .unwrap();
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(runtime, &scene, Color32F::new(0.0, 0.0, 0.0, 1.0));
    let callbacks = dispatcher.as_source_ref().server().capture_frame_callbacks(
        dispatcher
            .as_source_ref()
            .server()
            .popup(&id)
            .unwrap()
            .surface_id(),
        &frame.states,
    );
    let child_callbacks = dispatcher.as_source_ref().server().capture_frame_callbacks(
        dispatcher
            .as_source_ref()
            .server()
            .popup(&child_id)
            .unwrap()
            .surface_id(),
        &frame.states,
    );
    drop(retire_scene(loop_, runtime, frame.sync, scene));
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(2)),
        1
    );
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(child_callbacks, Duration::from_millis(2)),
        1
    );
    sync(loop_, runtime, client);
    assert!(done.load(Ordering::Relaxed));
    assert!(child_done.load(Ordering::Relaxed));
    child.role.destroy();
    sync(loop_, runtime, client);
    child.xdg.destroy();
    child.surface.destroy();
    red.destroy();
    sync(loop_, runtime, client);
    let configuration = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let width = f64::from(configuration.size.w) / configuration.scale;
    let right = width.round() as i32;
    // Membership uses the fractional output extent; constrain configures use
    // integer logical coordinates. Start beyond both extents before the ack.
    let outside = width.ceil() as i32;
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(owner, (outside - 1, 0).into());
    sync(loop_, runtime, client);
    assert_eq!(popup.geometry(), (right - outside - 2, 0, 3, 1));
    assert_eq!(
        dispatcher.as_source_ref().server().popup_location(&id),
        Some((f64::from(outside), 0.0).into())
    );
    assert!(!client.probe.output.members.contains(&popup.surface.id()));
    popup.xdg.ack_configure(popup.serial());
    sync(loop_, runtime, client);
    assert_eq!(
        dispatcher.as_source_ref().server().popup_location(&id),
        Some((f64::from(outside), 0.0).into())
    );
    popup.surface.commit();
    sync(loop_, runtime, client);
    assert_eq!(
        dispatcher.as_source_ref().server().popup_location(&id),
        Some((f64::from(right - 3), 0.0).into())
    );
    assert!(client.probe.output.members.contains(&popup.surface.id()));
    let scene = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(
            runtime.output.renderer(),
            None,
            (right - 4, 0).into(),
            1.0.into(),
        )
        .unwrap();
    check_gpu_pixels(
        runtime.output.renderer(),
        &scene,
        [0xff000000, 0xffffffff, 0xffffffff, 0xffffffff],
    );
    drop(scene);
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_input_active(false);
    sync(loop_, runtime, client);
    assert!(
        !dispatcher
            .as_source_ref()
            .server()
            .popup(&id)
            .unwrap()
            .is_mapped()
    );
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event,Event::Done(pid)if *pid==popup.role.id().protocol_id()))
    );
    popup.role.destroy();
    popup.xdg.destroy();
    popup.surface.destroy();
    fractional.destroy();
    view.destroy();
    white.destroy();
    pos.destroy();
    child_pos.destroy();
    sync(loop_, runtime, client);
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_input_active(true);
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(owner, original);
    sync(loop_, runtime, client);
    println!(
        "passed: nested non-grabbing popups, parent-group pixels, reactive commit ordering, pointer targets, output membership and frame pacing"
    );
    grab::check(loop_, runtime, client, dispatcher, owner, parent);
}
