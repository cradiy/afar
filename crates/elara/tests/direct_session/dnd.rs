use super::*;
use wayland_client::{
    event_created_child,
    protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source},
};

type Manager = wl_data_device_manager::WlDataDeviceManager;
type Offer = wl_data_offer::WlDataOffer;
#[derive(Default)]
pub(super) struct Dnd {
    pub manager: Option<Manager>,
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
        state.dnd.dropped == 1 && state.dnd.source_dropped == 1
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
    until(connection, queue, state, |state| state.dnd.finished == 1);
    assert_eq!(state.dnd.cancelled, 0);
    offer.destroy();
    source.destroy();
    device.release();
    queue.roundtrip(state).unwrap();
    assert_eq!(state.dnd.dropped, 1);
    assert_eq!(state.dnd.source_dropped, 1);
    assert_eq!(state.dnd.finished, 1);
    println!(
        "native session: physical touch drag crosses window targets, negotiates Copy, transfers the exact payload over its offered FD and finishes once"
    );
}
