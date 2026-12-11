use afar_core::{
    backend::{SeatInputEvent, SeatInputSource, SeatInputState},
    wayland::WaylandServer,
};
use calloop::Dispatcher;
use smithay::backend::{
    input::{
        InputEvent, InputTime, KeyboardKeyEvent, Switch, SwitchState, SwitchToggleEvent,
    },
    session::Event as SeatEvent,
};

use super::{DeviceState, Session, bindings::KeyAction};
use crate::Result;

impl Session {
    pub(super) fn seat_event(&mut self, event: SeatEvent) -> Result<()> {
        self.wayland
            .as_source_mut()
            .server_mut()
            .set_rendering_active(false);
        self.wayland
            .as_source_mut()
            .server_mut()
            .set_input_active(false);
        self.active = false;
        self.cancel_cursor_timers();
        match event {
            SeatEvent::PauseSession => {
                self.bindings.reset(
                    self.wayland
                        .as_source_mut()
                        .server_mut()
                        .physical_keyboard_modifiers(),
                );
                self.policy.set_keyboard_owner_busy(false);
                if let Some((input, _)) = &self.input {
                    input.as_source_mut().seat_event(event)?;
                }
                if let Some(device) = self
                    .device
                    .as_ref()
                    .filter(|device| device.state == DeviceState::Connected)
                {
                    let revoked = device
                        .graphics
                        .as_source_mut()
                        .device_mut()
                        .revoke_all_drm_leases();
                    let mut source = self.wayland.as_source_mut();
                    let server = source.server_mut();
                    for id in revoked {
                        server.finish_drm_lease(id);
                    }
                    server.set_drm_lease_suspended(true);
                    drop(source);
                    device
                        .graphics
                        .as_source_mut()
                        .device_mut()
                        .seat_event(event)?;
                }
            }
            SeatEvent::ActivateSession => {
                if let Some(device) = self
                    .device
                    .as_ref()
                    .filter(|device| device.state == DeviceState::Connected)
                {
                    let wake = device
                        .graphics
                        .as_source_mut()
                        .device_mut()
                        .seat_event(event)?;
                    if wake {
                        self.queue_render();
                    }
                } else {
                    self.attach_available()?;
                }
                if let Some((input, _)) = &self.input {
                    input.as_source_mut().seat_event(event)?;
                } else {
                    let mut input = SeatInputSource::new(&self.seat)?;
                    input.set_configuration(self.policy.input_configuration());
                    input.set_led_state(self.wayland.as_source_mut().server_mut().keyboard_leds());
                    let input = Dispatcher::new(input, |event, state, session: &mut Session| {
                        if session.closing {
                            return;
                        }
                        if let Err(error) = session.input_event(event, state) {
                            session.fail(error);
                        }
                    });
                    let token = self.handle.register_dispatcher(input.clone())?;
                    self.input = Some((input, token));
                }
                let source = self.wayland.clone();
                self.sync_lid_state_flag();
                let mut source = source.as_source_mut();
                let server = source.server_mut();
                self.activate_input(server);
                self.update(server, true, true)?;
            }
        }
        let mut source = self.wayland.as_source_mut();
        let server = source.server_mut();
        server.flush()?;
        if let Some((input, _)) = &self.input {
            input.as_source_mut().set_led_state(server.keyboard_leds());
        }
        Ok(())
    }

    pub(super) fn activate_input(&mut self, server: &mut WaylandServer) {
        let was_active = self.active;
        self.active = self.seat.is_active()
            && self.device.as_ref().is_some_and(|device| {
                device.state == DeviceState::Connected && {
                    let graphics = device.graphics.as_source_ref();
                    graphics.device().kms().is_active()
                        && device
                            .outputs
                            .values()
                            .filter_map(|output| output.binding.as_ref())
                            .any(|binding| binding.desktop_enabled && binding.kms.is_some())
                }
            });
        server.set_input_active(self.active);
        server.set_rendering_active(self.active);
        if self.active && !was_active {
            self.bindings.reset(server.physical_keyboard_modifiers());
            self.policy.set_keyboard_owner_busy(false);
        }
        if self.active {
            if !self.pointer_initialized {
                let output = server.output_configuration().unwrap();
                let bounds = output.bounds();
                server.pointer_motion(
                    (
                        bounds.loc.x + bounds.size.w / 2.,
                        bounds.loc.y + bounds.size.h / 2.,
                    )
                        .into(),
                    InputTime::now(),
                );
                self.pointer_initialized = true;
            } else {
                server.refresh_physical_pointer(InputTime::now());
            }
            self.policy.pointer_motion(server);
            self.policy.reconcile_windows(server, true);
        }
    }

    pub(super) fn input_event(
        &mut self,
        event: SeatInputEvent,
        state: &mut SeatInputState,
    ) -> Result<()> {
        let event = match event {
            SeatInputEvent::Input(event) => event,
            SeatInputEvent::OpenFailed(error) => {
                log::error!("{error}");
                return Ok(());
            }
        };
        let mut consumed = false;
        if let InputEvent::Keyboard { event } = &event {
            self.wayland
                .as_source_mut()
                .server_mut()
                .notify_seat_activity();
            let action = self.bindings.key(
                u32::from(event.key_code()) - 8,
                event.state(),
                event.count(),
            );
            self.policy
                .set_keyboard_owner_busy(self.bindings.keys_held());
            match action {
                KeyAction::Switch(vt) => {
                    if let Err(error) = self.seat.change_vt(vt) {
                        log::warn!("Cannot switch VT: {error}");
                    }
                    return Ok(());
                }
                KeyAction::Consume => consumed = true,
                KeyAction::Forward => (),
            }
        }
        if let InputEvent::SwitchToggle { event } = &event {
            if self.seat.is_active() && SwitchToggleEvent::switch(event) == Some(Switch::Lid) {
                let closed = SwitchToggleEvent::state(event) == SwitchState::On;
                if closed != self.lid_closed {
                    log::info!(
                        "Laptop lid {}",
                        if closed { "closed" } else { "opened" }
                    );
                    self.lid_closed = closed;
                    self.lid_pending = true;
                    let source = self.wayland.clone();
                    let mut source = source.as_source_mut();
                    let server = source.server_mut();
                    self.update_with_input(server, Some(state), true, true)?;
                }
            }
            return Ok(());
        }
        if matches!(&event, InputEvent::DeviceAdded { .. })
            && self.seat.is_active()
            && self.sync_lid_state_flag()
        {
            let source = self.wayland.clone();
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            self.update_with_input(server, Some(state), true, true)?;
        }
        if !matches!(
            &event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) && self.lid_closed
            && self.seat.is_active()
            && self.sync_lid_state_flag()
        {
            let source = self.wayland.clone();
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            self.update_with_input(server, Some(state), true, true)?;
        }
        if !self.active
            && !matches!(
                &event,
                InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
            )
        {
            return Ok(());
        }
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        if !consumed {
            server.handle_libinput_event(
                &event,
                |server, button, time| self.policy.pointer_press(server, button, time),
                crate::policy::focus_touch,
            );
            if matches!(
                event,
                InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. }
            ) {
                self.policy.pointer_motion(server);
            }
            self.policy.sync_screenshot(server);
        }
        let commands = self.policy.dispatch_shortcuts(server)?;
        self.bindings.refresh(
            server.physical_keyboard_keymap(),
            server.physical_keyboard_modifiers(),
        )?;
        self.launch_shortcuts()?;
        let screenshots = self.process_screenshots(server);
        if self.policy.take_quit_requested() {
            self.close();
            return Ok(());
        }
        if commands
            || matches!(
                event,
                InputEvent::PointerButton { .. }
                    | InputEvent::TabletToolTip { .. }
                    | InputEvent::TouchDown { .. }
                    | InputEvent::TouchUp { .. }
            )
        {
            self.policy.recover_windows(server);
        }
        if commands
            || screenshots
            || matches!(
                event,
                InputEvent::TabletToolAxis { .. }
                    | InputEvent::TabletToolProximity { .. }
                    | InputEvent::PointerMotion { .. }
                    | InputEvent::PointerMotionAbsolute { .. }
                    | InputEvent::PointerButton { .. }
                    | InputEvent::TabletToolTip { .. }
                    | InputEvent::TouchDown { .. }
            )
        {
            self.redraw();
        }
        server.flush()?;
        state.leds = server.keyboard_leds();
        state.configuration = self.policy.input_configuration();
        Ok(())
    }

    pub(super) fn sync_lid_state_flag(&mut self) -> bool {
        let Some(closed) = read_hardware_lid_closed() else {
            return false;
        };
        if closed == self.lid_closed {
            return false;
        }
        log::info!(
            "Laptop lid {} (synced from system state)",
            if closed { "closed" } else { "opened" }
        );
        self.lid_closed = closed;
        self.lid_pending = true;
        true
    }
}

pub(super) fn read_hardware_lid_closed() -> Option<bool> {
    read_lid_state_from_dir(std::path::Path::new("/proc/acpi/button/lid"))
}

fn read_lid_state_from_dir(dir: &std::path::Path) -> Option<bool> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut saw_open = false;
    let mut saw_closed = false;
    for entry in entries.flatten() {
        let Ok(content) = std::fs::read_to_string(entry.path().join("state")) else {
            continue;
        };
        for line in content.lines() {
            let Some((_, value)) = line.split_once(':') else {
                continue;
            };
            let trimmed = value.trim();
            if trimmed.eq_ignore_ascii_case("open") {
                saw_open = true;
            } else if trimmed.eq_ignore_ascii_case("closed") {
                saw_closed = true;
            }
        }
    }
    if saw_open {
        Some(false)
    } else if saw_closed {
        Some(true)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::read_lid_state_from_dir;

    #[test]
    fn reads_acpi_lid_state_directory() {
        let missing = tempfile::tempdir().unwrap();
        let nonexistent = missing.path().join("absent");
        assert_eq!(read_lid_state_from_dir(&nonexistent), None);

        let open_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(open_dir.path().join("LID0")).unwrap();
        std::fs::write(open_dir.path().join("LID0/state"), "state:      open\n").unwrap();
        assert_eq!(read_lid_state_from_dir(open_dir.path()), Some(false));

        let closed_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(closed_dir.path().join("LID0")).unwrap();
        std::fs::write(closed_dir.path().join("LID0/state"), "state:      closed\n").unwrap();
        assert_eq!(read_lid_state_from_dir(closed_dir.path()), Some(true));

        let mixed_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(mixed_dir.path().join("LID0")).unwrap();
        std::fs::create_dir(mixed_dir.path().join("LID1")).unwrap();
        std::fs::write(mixed_dir.path().join("LID0/state"), "state:      closed\n").unwrap();
        std::fs::write(mixed_dir.path().join("LID1/state"), "state:      open\n").unwrap();
        assert_eq!(read_lid_state_from_dir(mixed_dir.path()), Some(false));

        let invalid_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(invalid_dir.path().join("LID0")).unwrap();
        std::fs::write(invalid_dir.path().join("LID0/state"), "unsupported\n").unwrap();
        assert_eq!(read_lid_state_from_dir(invalid_dir.path()), None);
    }
}
