use super::*;
use wayland_client::{
    event_created_child,
    protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source},
};

type Manager = wl_data_device_manager::WlDataDeviceManager;
type Offer = wl_data_offer::WlDataOffer;
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1 as DragManager,
    xdg_toplevel_drag_v1::XdgToplevelDragV1 as ToplevelDrag,
};
delegate_noop!(Probe: DragManager);
delegate_noop!(Probe: ToplevelDrag);
#[derive(Default)]
pub(super) struct Dnd {
    pub manager: Option<Manager>,
    pub toplevel_drag: Option<DragManager>,
    entered: Option<(u32, Option<Offer>, u32)>,
    dropped: usize,
    source_dropped: usize,
    finished: usize,
    cancelled: usize,
    sent: bool,
}
delegate_noop!(Probe: Manager);
delegate_noop!(Probe: ignore Offer);
impl Dispatch<wl_data_device::WlDataDevice, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                surface,
                id,
                serial,
                ..
            } => state.dnd.entered = Some((surface.id().protocol_id(), id, serial)),
            wl_data_device::Event::Drop => state.dnd.dropped += 1,
            _ => (),
        }
    }
    event_created_child!(Probe, wl_data_device::WlDataDevice, [0 => (Offer, ())]);
}
impl Dispatch<wl_data_source::WlDataSource, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                assert_eq!(mime_type, "text/plain");
                File::from(fd).write_all(b"native touch drag").unwrap();
                state.dnd.sent = true;
            }
            wl_data_source::Event::DndDropPerformed => state.dnd.source_dropped += 1,
            wl_data_source::Event::DndFinished => state.dnd.finished += 1,
            wl_data_source::Event::Cancelled => state.dnd.cancelled += 1,
            _ => (),
        }
    }
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    touchscreen: &mut gestures::VirtualDevice,
    surfaces: (&wl_surface::WlSurface, &wl_surface::WlSurface),
    serial: u32,
) {
    let (origin, target) = surfaces;
    let previous = (
        state.dnd.dropped,
        state.dnd.source_dropped,
        state.dnd.finished,
        state.dnd.cancelled,
    );
    let manager = state.dnd.manager.as_ref().unwrap();
    let device = manager.get_data_device(state.seat.as_ref().unwrap(), qh, ());
    let source = manager.create_data_source(qh, ());
    source.offer("text/plain".into());
    source.set_actions(wl_data_device_manager::DndAction::Copy);
    device.start_drag(Some(&source), origin, None, serial);
    until(connection, queue, state, |state| {
        state.touch.active.is_empty()
    });
    touchscreen.send(b'F');
    until(connection, queue, state, |state| {
        state
            .dnd
            .entered
            .as_ref()
            .is_some_and(|(surface, _, _)| *surface == target.id().protocol_id())
    });
    let (_, offer, serial) = state.dnd.entered.as_ref().unwrap();
    let offer = offer.as_ref().unwrap().clone();
    offer.accept(*serial, Some("text/plain".into()));
    offer.set_actions(
        wl_data_device_manager::DndAction::Copy,
        wl_data_device_manager::DndAction::Copy,
    );
    queue.roundtrip(state).unwrap();
    touchscreen.send(b'U');
    until(connection, queue, state, |state| {
        state.dnd.dropped == previous.0 + 1 && state.dnd.source_dropped == previous.1 + 1
    });
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    offer.receive("text/plain".into(), writer.as_fd());
    drop(writer);
    until(connection, queue, state, |state| state.dnd.sent);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"native touch drag");
    offer.finish();
    until(connection, queue, state, |state| {
        state.dnd.finished == previous.2 + 1
    });
    assert_eq!(state.dnd.cancelled, previous.3);
    offer.destroy();
    source.destroy();
    device.release();
    queue.roundtrip(state).unwrap();
    assert_eq!(state.dnd.dropped, previous.0 + 1);
    assert_eq!(state.dnd.source_dropped, previous.1 + 1);
    assert_eq!(state.dnd.finished, previous.2 + 1);
    println!(
        "native session: physical touch drag crosses window targets, negotiates Copy, transfers the exact payload over its offered FD and finishes once"
    );
}

pub(super) fn pointer_toplevel_drag(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
    top: &xdg_toplevel::XdgToplevel,
) {
    let target = surface.id().protocol_id();
    assert_eq!(state.pointer_surface, Some(target));
    let cancelled = state.dnd.cancelled;
    for (press, drop) in [
        ("TOPLEVEL_DRAG_PRESS", "TOPLEVEL_DRAG_DROP"),
        ("TOPLEVEL_DRAG_RETURN_PRESS", "TOPLEVEL_DRAG_RETURN_DROP"),
    ] {
        let initial = state.pointer_position.unwrap();
        let manager = state.dnd.manager.as_ref().unwrap();
        let source = manager.create_data_source(qh, ());
        source.offer("text/plain".into());
        source.set_actions(wl_data_device_manager::DndAction::Copy);
        let drag = state
            .dnd
            .toplevel_drag
            .as_ref()
            .unwrap()
            .get_xdg_toplevel_drag(&source, qh, ());
        drag.attach(top, 0, 0);
        let device = manager.get_data_device(state.seat.as_ref().unwrap(), qh, ());
        let serial = state.button_serial;
        marker(press);
        until(connection, queue, state, |s| s.button_serial != serial);
        device.start_drag(Some(&source), surface, None, state.button_serial.unwrap());
        until(connection, queue, state, |s| s.pointer_surface.is_none());
        let enters = state.pointer_enters;
        let dropped = state.dnd.source_dropped;
        marker(drop);
        until(connection, queue, state, |s| {
            s.dnd.source_dropped == dropped + 1
                && s.pointer_enters > enters
                && s.pointer_surface == Some(target)
        });
        let point = state.pointer_position.unwrap();
        assert!(
            // Window placement is integral logical pixels; the physical pointer
            // retains subpixel motion after scaling and acceleration.
            (point.0 - initial.0).abs() <= 0.5 + 1. / 256.
                && (point.1 - initial.1).abs() <= 0.5 + 1. / 256.,
            "native data drag moved the pointer without moving the attached window: {initial:?} -> {point:?}"
        );
        assert_eq!(state.dnd.cancelled, cancelled);
        drag.destroy();
        source.destroy();
        device.release();
        queue.roundtrip(state).unwrap();
    }
    println!(
        "native session: physical pointer data drags move an attached toplevel in both directions, preserve its grab point and complete unaccepted placement without cancellation"
    );
}

pub(super) fn touch_toplevel_drag(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    touchscreen: &mut gestures::VirtualDevice,
    window: (&wl_surface::WlSurface, &xdg_toplevel::XdgToplevel),
    serial: u32,
) {
    let (surface, top) = window;
    let target = surface.id().protocol_id();
    let initial = state.pointer_position;
    let dropped = state.dnd.source_dropped;
    let cancelled = state.dnd.cancelled;
    let manager = state.dnd.manager.as_ref().unwrap();
    let source = manager.create_data_source(qh, ());
    source.offer("text/plain".into());
    source.set_actions(wl_data_device_manager::DndAction::Copy);
    let drag = state
        .dnd
        .toplevel_drag
        .as_ref()
        .unwrap()
        .get_xdg_toplevel_drag(&source, qh, ());
    drag.attach(top, 0, 0);
    let device = manager.get_data_device(state.seat.as_ref().unwrap(), qh, ());
    device.start_drag(Some(&source), surface, None, serial);
    until(connection, queue, state, |s| s.touch.active.is_empty());
    touchscreen.send(b'M');
    until(connection, queue, state, |s| {
        s.pointer_surface != Some(target)
    });
    touchscreen.send(b'R');
    until(connection, queue, state, |s| {
        s.pointer_surface == Some(target)
    });
    assert_eq!(state.pointer_position, initial);
    touchscreen.send(b'U');
    until(connection, queue, state, |s| {
        s.dnd.source_dropped == dropped + 1
    });
    assert_eq!(state.dnd.cancelled, cancelled);
    assert_eq!(state.focus, Some(target));
    drag.destroy();
    source.destroy();
    device.release();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: physical touch data drag moves its attached window without warping the stationary pointer; hit testing follows the moved geometry and releasing completes placement"
    );
}
