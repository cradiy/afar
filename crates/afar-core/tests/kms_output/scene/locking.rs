use super::*;
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1 as manager, ext_session_lock_v1 as lock,
};

#[derive(Default)]
pub(super) struct LockProbe {
    manager: Option<manager::ExtSessionLockManagerV1>,
    confirmed: usize,
}
impl LockProbe {
    pub fn global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        interface: &str,
        qh: &QueueHandle<NativeState>,
    ) {
        if interface == "ext_session_lock_manager_v1" {
            self.manager = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(NativeState: manager::ExtSessionLockManagerV1);
impl Dispatch<lock::ExtSessionLockV1, ()> for NativeState {
    fn event(
        state: &mut Self,
        _: &lock::ExtSessionLockV1,
        event: lock::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            lock::Event::Locked => state.locking.confirmed += 1,
            lock::Event::Finished => panic!("isolated KMS output rejected its lock"),
            _ => unreachable!(),
        }
    }
}

pub(super) fn disabled_output(
    output: &mut DirectOutput,
    kms: &Dispatcher<'static, KmsSource<GbmFrame>, Observed>,
    graphics: &mut DeviceRenderer,
    wayland: &Dispatcher<'static, WaylandSource, Observed>,
    client: &mut NativeClient,
    event_loop: &mut EventLoop<Observed>,
    observed: &mut Observed,
) {
    let path = std::env::var_os("AFAR_KMS_TEST_DEVICE").unwrap();
    let control = Control(DeviceFd::from(OwnedFd::from(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap(),
    )));
    let crtc = *control
        .resource_handles()
        .unwrap()
        .crtcs()
        .iter()
        .find(|crtc| control.get_crtc(**crtc).unwrap().framebuffer().is_some())
        .unwrap();
    assert!(output.request_update());
    let stale = draw(output, kms, graphics, wayland);
    let lock = client
        .state
        .locking
        .manager
        .as_ref()
        .unwrap()
        .lock(&client.queue.handle(), ());
    client.sync(event_loop, observed);
    let identity = wayland.as_source_ref().server().output_identity().unwrap();
    output.confirm_lock_on_disabled_output(
        kms.as_source_ref().device(),
        wayland.as_source_mut().server_mut(),
        &identity,
    );
    client.sync(event_loop, observed);
    assert_eq!(
        client.state.locking.confirmed, 0,
        "an enabled output must wait for a protected frame"
    );
    assert!(
        !output
            .set_enabled(kms.as_source_mut().device_mut(), false)
            .unwrap()
    );
    assert_eq!(control.get_crtc(crtc).unwrap().framebuffer(), None);
    let identity = wayland.as_source_ref().server().output_identity().unwrap();
    output.confirm_lock_on_disabled_output(
        kms.as_source_ref().device(),
        wayland.as_source_mut().server_mut(),
        &identity,
    );
    client.sync(event_loop, observed);
    assert_eq!(client.state.locking.confirmed, 1);
    assert_eq!(control.get_crtc(crtc).unwrap().framebuffer(), None);
    assert!(
        !output
            .set_enabled(kms.as_source_mut().device_mut(), true)
            .unwrap()
    );
    let stale = gpu_complete(event_loop, observed, stale);
    assert_pixels(graphics, &stale, true);
    assert!(
        output
            .gpu_ready(stale, kms.as_source_mut().device_mut())
            .unwrap()
            .redraw
    );
    assert!(
        observed.events.is_empty(),
        "a pre-lock GPU frame must not reach KMS after acknowledgement"
    );
    assert_eq!(control.get_crtc(crtc).unwrap().framebuffer(), None);

    let frame = draw(output, kms, graphics, wayland);
    let frame = gpu_complete(event_loop, observed, frame);
    assert_pixels(graphics, &frame, false);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(event_loop, observed);
    output
        .kms_event(
            event,
            kms.as_source_mut().device_mut(),
            wayland.as_source_mut().server_mut(),
            graphics,
            Duration::from_millis(31),
        )
        .unwrap();
    client.sync(event_loop, observed);
    assert_eq!(client.state.locking.confirmed, 1);
    lock.unlock_and_destroy();
    client.sync(event_loop, observed);
    assert!(output.request_update());
    let frame = draw(output, kms, graphics, wayland);
    let frame = gpu_complete(event_loop, observed, frame);
    assert_pixels(graphics, &frame, true);
    output
        .gpu_ready(frame, kms.as_source_mut().device_mut())
        .unwrap();
    let event = next_event(event_loop, observed);
    output
        .kms_event(
            event,
            kms.as_source_mut().device_mut(),
            wayland.as_source_mut().server_mut(),
            graphics,
            Duration::from_millis(32),
        )
        .unwrap();
}
