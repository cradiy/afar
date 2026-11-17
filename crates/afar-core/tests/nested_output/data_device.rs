use super::*;
use std::{
    io::{Read, Write},
    os::fd::OwnedFd,
};
use wayland_client::{
    Proxy, event_created_child,
    protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source},
};

#[derive(Default)]
pub(super) struct DataProbe {
    pub manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    selection: Option<wl_data_offer::WlDataOffer>,
    drag: Option<(u32, wl_data_offer::WlDataOffer)>,
    drops: usize,
    finished: usize,
    cancelled: usize,
    sends: Vec<OwnedFd>,
}
delegate_noop!(Probe: wl_data_device_manager::WlDataDeviceManager);
impl Dispatch<wl_data_device::WlDataDevice, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Selection { id } => probe.data_device.selection = id,
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } => probe.data_device.drag = Some((serial, offer)),
            wl_data_device::Event::Drop => probe.data_device.drops += 1,
            wl_data_device::Event::DataOffer { .. }
            | wl_data_device::Event::Leave
            | wl_data_device::Event::Motion { .. } => (),
            _ => panic!("unexpected data-device event"),
        }
    }
    event_created_child!(Probe, wl_data_device::WlDataDevice, [0 => (wl_data_offer::WlDataOffer, ())]);
}
impl Dispatch<wl_data_offer::WlDataOffer, ()> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(
            event,
            wl_data_offer::Event::Offer { .. }
                | wl_data_offer::Event::Action { .. }
                | wl_data_offer::Event::SourceActions { .. }
        ));
    }
}
impl Dispatch<wl_data_source::WlDataSource, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => probe.data_device.sends.push(fd),
            wl_data_source::Event::DndFinished => probe.data_device.finished += 1,
            wl_data_source::Event::Cancelled => probe.data_device.cancelled += 1,
            wl_data_source::Event::DndDropPerformed
            | wl_data_source::Event::Action { .. }
            | wl_data_source::Event::Target { .. } => (),
            _ => panic!("unexpected source event"),
        }
    }
}
fn sync(loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| loop_.dispatch(Duration::from_millis(20), runtime).unwrap());
}
fn wait(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    condition: impl Fn(&Client) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(client) {
        assert!(
            Instant::now() < deadline,
            "native data-device input timed out"
        );
        pointer::dispatch_passive(loop_, runtime, client);
    }
}
fn transfer(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    source: &mut Client,
    target: &mut Client,
    offer: &wl_data_offer::WlDataOffer,
    mime: &str,
    bytes: &[u8],
) {
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive(mime.into(), writer.as_fd());
    drop(writer);
    sync(loop_, runtime, target);
    sync(loop_, runtime, source);
    let mut writer = File::from(source.probe.data_device.sends.pop().unwrap());
    writer.write_all(bytes).unwrap();
    drop(writer);
    let mut actual = Vec::new();
    reader.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
}
fn icon_pixels(
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    offset: (i32, i32),
) {
    let position = dispatcher
        .as_source_ref()
        .server()
        .cursor_position()
        .unwrap();
    let origin = (
        position.x.ceil() as i32 + offset.0,
        position.y.ceil() as i32 + offset.1,
    )
        .into();
    let elements = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, origin, 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &elements, [0xff00ff00; 4]);
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    target: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    restore: &afar_core::wayland::WindowId,
) {
    let config = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let size = (
        (f64::from(config.size.w) / config.scale * 0.6).ceil() as i32,
        (f64::from(config.size.h) / config.scale).ceil() as i32,
    );
    let mut source = Client::connect(dispatcher.as_source_mut().server_mut());
    let surface = source
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&source.queue.handle(), ());
    let xdg =
        source
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &source.queue.handle(), ());
    let top = xdg.get_toplevel(&source.queue.handle(), ());
    surface.commit();
    sync(loop_, runtime, &mut source);
    xdg.ack_configure(*source.probe.configures.last().unwrap());
    let image = input_method::bitmap(&source, size, 0xff123456);
    surface.attach(Some(&image), 0, 0);
    surface.damage_buffer(0, 0, size.0, size.1);
    surface.commit();
    sync(loop_, runtime, &mut source);
    let owner = dispatcher
        .as_source_ref()
        .server()
        .windows()
        .find(|w| {
            dispatcher
                .as_source_ref()
                .server()
                .surface(w.surface_id())
                .unwrap()
                .client()
                .unwrap()
                .id()
                == source.server_id
        })
        .unwrap()
        .id()
        .clone();
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&owner, (0, 0).into());
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(&owner));
    let manager = source.probe.data_device.manager.as_ref().unwrap().clone();
    let device = manager.get_data_device(
        source.probe.keyboard.seat.as_ref().unwrap(),
        &source.queue.handle(),
        (),
    );
    let target_device = target
        .probe
        .data_device
        .manager
        .as_ref()
        .unwrap()
        .get_data_device(
            target.probe.keyboard.seat.as_ref().unwrap(),
            &target.queue.handle(),
            (),
        );
    sync(loop_, runtime, &mut source);
    sync(loop_, runtime, target);
    let old_press = source.probe.pointer.press_serial;
    println!("ready: native data press");
    wait(loop_, runtime, &mut source, |client| {
        client.probe.pointer.press_serial != old_press
    });
    let serial = source.probe.pointer.press_serial;
    let clipboard = manager.create_data_source(&source.queue.handle(), ());
    clipboard.offer("text/plain;charset=utf-8".into());
    device.set_selection(Some(&clipboard), serial);
    sync(loop_, runtime, &mut source);
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(restore));
    sync(loop_, runtime, target);
    let offer = target.probe.data_device.selection.clone().unwrap();
    transfer(
        loop_,
        runtime,
        &mut source,
        target,
        &offer,
        "text/plain;charset=utf-8",
        "原生剪贴板".as_bytes(),
    );
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(&owner));
    sync(loop_, runtime, &mut source);
    let icon = source
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&source.queue.handle(), ());
    let view = scaling::viewport(&source, &icon, (8, 8));
    let fractional = scaling::fractional(&source, &icon);
    let green = input_method::bitmap(&source, (16, 16), 0xff00ff00);
    icon.attach(Some(&green), 0, 0);
    icon.damage_buffer(0, 0, 16, 16);
    icon.commit();
    let drag = manager.create_data_source(&source.queue.handle(), ());
    drag.offer("text/uri-list".into());
    drag.set_actions(wl_data_device_manager::DndAction::Copy);
    device.start_drag(Some(&drag), &surface, Some(&icon), serial);
    sync(loop_, runtime, &mut source);
    icon.offset(-3, 5);
    let old_done = Arc::new(AtomicBool::new(false));
    icon.frame(&source.queue.handle(), old_done.clone());
    icon.commit();
    sync(loop_, runtime, &mut source);
    let icon_id = dispatcher
        .as_source_ref()
        .server()
        .surfaces()
        .find(|s| {
            s.id().protocol_id() == icon.id().protocol_id()
                && s.client().unwrap().id() == source.server_id
        })
        .unwrap()
        .id();
    icon_pixels(runtime, dispatcher, (-2, 6));
    let stale = compose_callbacks(loop_, runtime, dispatcher, &icon_id);
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(&owner)
    );
    println!("ready: native data drag");
    wait(loop_, runtime, target, |client| {
        client.probe.data_device.drag.is_some()
    });
    let (enter, offer) = target.probe.data_device.drag.clone().unwrap();
    offer.accept(enter, Some("text/uri-list".into()));
    offer.set_actions(
        wl_data_device_manager::DndAction::Copy,
        wl_data_device_manager::DndAction::Copy,
    );
    sync(loop_, runtime, target);
    icon_pixels(runtime, dispatcher, (-2, 6));
    println!("ready: native data release");
    wait(loop_, runtime, target, |client| {
        client.probe.data_device.drops == 1
    });
    transfer(
        loop_,
        runtime,
        &mut source,
        target,
        &offer,
        "text/uri-list",
        b"file:///tmp/afar-native.txt\r\n",
    );
    offer.finish();
    sync(loop_, runtime, target);
    sync(loop_, runtime, &mut source);
    assert_eq!(source.probe.data_device.finished, 1);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(stale, Duration::from_millis(1)),
        0
    );
    assert!(!old_done.load(Ordering::Relaxed));
    let old_press = source.probe.pointer.press_serial;
    println!("ready: native data reuse press");
    wait(loop_, runtime, &mut source, |client| {
        client.probe.pointer.press_serial != old_press
    });
    let next = manager.create_data_source(&source.queue.handle(), ());
    next.offer("text/plain".into());
    next.set_actions(wl_data_device_manager::DndAction::Copy);
    device.start_drag(
        Some(&next),
        &surface,
        Some(&icon),
        source.probe.pointer.press_serial,
    );
    sync(loop_, runtime, &mut source);
    let done = Arc::new(AtomicBool::new(false));
    icon.frame(&source.queue.handle(), done.clone());
    icon.commit();
    sync(loop_, runtime, &mut source);
    icon_pixels(runtime, dispatcher, (1, 1));
    let callbacks = compose_callbacks(loop_, runtime, dispatcher, &icon_id);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(2)),
        2
    );
    sync(loop_, runtime, &mut source);
    assert!(done.load(Ordering::Relaxed) && old_done.load(Ordering::Relaxed));
    let cancellations = source.probe.data_device.cancelled;
    source.probe.keyboard.keys.clear();
    println!("ready: native data cancel");
    wait(loop_, runtime, &mut source, |client| {
        client.probe.data_device.cancelled > cancellations
    });
    assert!(source.probe.keyboard.keys.iter().all(|(key, _)| *key != 1));
    device.release();
    target_device.release();
    clipboard.destroy();
    drag.destroy();
    next.destroy();
    fractional.destroy();
    view.destroy();
    icon.destroy();
    green.destroy();
    top.destroy();
    xdg.destroy();
    surface.destroy();
    image.destroy();
    sync(loop_, runtime, &mut source);
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(restore));
    dispatcher.as_source_mut().server_mut().keyboard_key(
        smithay::input::keyboard::Keycode::new(38),
        smithay::backend::input::KeyState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    println!(
        "passed: native clipboard UTF-8 transfer, host pointer drag/drop, URI transfer, reusable drag-icon GLES pixels, frame ownership and Escape cancellation"
    );
}
