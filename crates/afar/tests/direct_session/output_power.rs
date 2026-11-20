use super::*;
use smithay::reexports::drm::{self, control::Device as _};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1 as notification;
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1 as manager, zwlr_output_power_v1 as control,
};

#[derive(Default)]
pub(super) struct Power {
    pub manager: Option<manager::ZwlrOutputPowerManagerV1>,
    modes: [Vec<bool>; 2],
    input_idle: usize,
    input_resumed: usize,
}
delegate_noop!(Probe: manager::ZwlrOutputPowerManagerV1);
impl Dispatch<control::ZwlrOutputPowerV1, usize> for Probe {
    fn event(
        state: &mut Self,
        _: &control::ZwlrOutputPowerV1,
        event: control::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            control::Event::Mode { mode } => {
                state.power.modes[*index].push(mode.into_result().unwrap() == control::Mode::On)
            }
            control::Event::Failed => panic!("native output power control unexpectedly failed"),
            _ => unreachable!(),
        }
    }
}
struct InputIdle;
impl Dispatch<notification::ExtIdleNotificationV1, InputIdle> for Probe {
    fn event(
        state: &mut Self,
        _: &notification::ExtIdleNotificationV1,
        event: notification::Event,
        _: &InputIdle,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            notification::Event::Idled => state.power.input_idle += 1,
            notification::Event::Resumed => state.power.input_resumed += 1,
            _ => unreachable!(),
        }
    }
}
pub(super) struct Control(pub(super) File);
impl AsFd for Control {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Control {}
impl drm::control::Device for Control {}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<Probe>,
    resumed: &AtomicUsize,
) {
    let device = Control(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/dri/card0")
            .unwrap(),
    );
    let crtc = *device
        .resource_handles()
        .unwrap()
        .crtcs()
        .iter()
        .find(|id| device.get_crtc(**id).unwrap().framebuffer().is_some())
        .unwrap();
    let manager = state.power.manager.as_ref().unwrap();
    let output = state.lock_test.output.as_ref().unwrap();
    let first = manager.get_output_power(output, qh, 0);
    let second = manager.get_output_power(output, qh, 1);
    until(connection, queue, state, |state| {
        state.power.modes == [vec![true], vec![true]]
    });
    first.set_mode(control::Mode::Off);
    until(connection, queue, state, |state| {
        state.power.modes == [vec![true, false], vec![true, false]]
    });
    assert_eq!(
        device.get_crtc(crtc).unwrap().framebuffer(),
        None,
        "off must follow the completed KMS clear"
    );
    let before = state.frames;
    surface.frame(qh, ());
    surface.commit();
    queue.roundtrip(state).unwrap();
    assert_eq!(
        state.frames, before,
        "dark output must not pace client frames"
    );
    let input = state
        .idle
        .manager
        .as_ref()
        .unwrap()
        .get_input_idle_notification(40, state.seat.as_ref().unwrap(), qh, InputIdle);
    until(connection, queue, state, |state| {
        state.power.input_idle == 1
    });
    let keys = state.keys.len();
    marker("POWER_ACTIVITY");
    until(connection, queue, state, |state| {
        state.power.input_idle == 2 && state.power.input_resumed == 1
    });
    assert!(
        state.keys[keys..].contains(&(surface.id().protocol_id(), 44)),
        "a dark locked output must still route physical input exclusively to the lock"
    );
    assert_eq!(state.frames, before);
    assert_eq!(device.get_crtc(crtc).unwrap().framebuffer(), None);

    let previous_resume = resumed.load(Ordering::SeqCst);
    marker("POWER_VT");
    until(connection, queue, state, |_| {
        resumed.load(Ordering::SeqCst) > previous_resume
    });
    queue.roundtrip(state).unwrap();
    assert_eq!(
        device.get_crtc(crtc).unwrap().framebuffer(),
        None,
        "VT activation must preserve the explicit power-off state"
    );
    assert_eq!(state.frames, before);
    second.set_mode(control::Mode::On);
    until(connection, queue, state, |state| {
        state.frames > before
            && state.power.modes == [vec![true, false, true], vec![true, false, true]]
    });
    assert!(
        device.get_crtc(crtc).unwrap().framebuffer().is_some(),
        "on must follow actual restored KMS presentation"
    );
    assert_eq!(state.focus, Some(surface.id().protocol_id()));
    input.destroy();
    first.destroy();
    second.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: output power follows real KMS state, retains locked input and idle activity, defers frames and stays dark across VT activation"
    );
}

pub(super) fn assert_dark() {
    let device = Control(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/dri/card0")
            .unwrap(),
    );
    for crtc in device.resource_handles().unwrap().crtcs() {
        assert_eq!(
            device.get_crtc(*crtc).unwrap().framebuffer(),
            None,
            "lock confirmation must leave every powered-off CRTC cleared"
        );
    }
}

pub(super) fn lock_while_dark(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
) {
    state.power.modes = Default::default();
    let power = state.power.manager.as_ref().unwrap().get_output_power(
        state.lock_test.output.as_ref().unwrap(),
        qh,
        0,
    );
    until(connection, queue, state, |state| {
        state.power.modes[0] == [true]
    });
    power.set_mode(control::Mode::Off);
    until(connection, queue, state, |state| {
        state.power.modes[0] == [true, false]
    });
    assert_dark();
    println!("native session: requesting lock after completed output power-off");
    let locked = super::session_lock::run(connection, queue, state, qh, Some(&power));
    assert_eq!(state.power.modes[0], [true, false, true]);
    locked.finish(connection, queue, state);
    power.destroy();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: a dark output confirms locking without wake and restores protected input before unlocking"
    );
}
