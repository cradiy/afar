use super::*;
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1 as notification, ext_idle_notifier_v1 as notifier,
};

#[derive(Default)]
pub(super) struct Idle {
    pub manager: Option<notifier::ExtIdleNotifierV1>,
    idled: [usize; 2],
    resumed: [usize; 2],
}
delegate_noop!(Probe: notifier::ExtIdleNotifierV1);
impl Dispatch<notification::ExtIdleNotificationV1, usize> for Probe {
    fn event(
        state: &mut Self,
        _: &notification::ExtIdleNotificationV1,
        event: notification::Event,
        target: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            notification::Event::Idled => state.idle.idled[*target] += 1,
            notification::Event::Resumed => state.idle.resumed[*target] += 1,
            _ => unreachable!(),
        }
    }
}
pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
) {
    let manager = state.idle.manager.as_ref().unwrap();
    let seat = state.seat.as_ref().unwrap();
    let normal = manager.get_idle_notification(50, seat, qh, 0);
    let input = manager.get_input_idle_notification(50, seat, qh, 1);
    until(connection, queue, state, |state| state.idle.idled == [1, 1]);
    assert_eq!(state.idle.resumed, [0, 0]);
    marker("IDLE_ACTIVITY");
    until(connection, queue, state, |state| {
        state.idle.resumed == [1, 1] && state.idle.idled == [2, 2]
    });
    normal.destroy();
    input.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: seat idle deadlines wake without client requests and resume after physical input"
    );
}
