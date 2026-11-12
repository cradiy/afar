use std::mem::ManuallyDrop;

use super::{DeviceState, DirectFrameError, FailedFrame, Session};
use crate::Result;

impl Session {
    pub(super) fn cleanup(&mut self) -> Result<()> {
        self.cancel_cursor_timer();
        self.wayland
            .as_source_mut()
            .server_mut()
            .set_input_active(false);
        let mut errors: Vec<Box<dyn std::error::Error>> = Vec::new();
        let mut quiesced = false;
        if let Some(device) = &self.device {
            let mut graphics = device.graphics.as_source_mut();
            match graphics.device_mut().renderer().quiesce() {
                Ok(()) => quiesced = true,
                Err(error) => errors.push(error.into()),
            }
        }
        if let Some(token) = self.flight.take() {
            self.handle.remove(token);
        }
        match self.failed_frame.take() {
            Some(FailedFrame::Completion(frame)) => drop(frame),
            Some(FailedFrame::Frame(frame))
                if quiesced || matches!(&*frame, DirectFrameError::Unexportable(_)) =>
            {
                drop(ManuallyDrop::into_inner(frame));
            }
            Some(FailedFrame::Frame(_)) => (),
            None => (),
        }
        if let Some(device) = &self.device {
            let mut graphics = device.graphics.as_source_mut();
            let mut source = self.wayland.as_source_mut();
            if let Err(error) = source
                .server_mut()
                .clear_render_cache(graphics.device_mut().renderer())
            {
                errors.push(error.into());
            }
            source.server_mut().disable_dmabuf();
        }
        self.cursor = None;
        if let Some(device) = self.device.take() {
            device.probe.stop();
            if device.state != DeviceState::Retiring {
                self.handle.remove(device.discovery_token);
                self.handle.remove(device.graphics_token);
            }
            drop(device);
        }
        if let Some((input, token)) = self.input.take() {
            input.as_source_mut().close();
            self.handle.remove(token);
            drop(input);
        }
        if let Some((devices, token)) = self.devices.take() {
            devices.as_source_mut().probes_mut().stop_all();
            self.handle.remove(token);
            drop(devices);
        }
        if let Some(token) = self.input_method_token.take() {
            self.handle.remove(token);
        }
        if let Some(mut service) = self.input_method.take()
            && let Err(error) = service.stop()
        {
            errors.push(error.into());
        }
        if let Some(token) = self.shell_token.take() {
            self.handle.remove(token);
        }
        if let Some(mut service) = self.shell.take()
            && let Err(error) = service.stop()
        {
            errors.push(error.into());
        }
        if let Some(token) = self.wayland_token.take() {
            self.handle.remove(token);
        }
        if let Err(error) = self.wayland.as_source_mut().server_mut().shutdown() {
            errors.push(error.into());
        }
        let mut errors = errors.into_iter();
        let first = errors.next();
        for error in errors {
            log::error!("Session cleanup: {error}");
        }
        first.map_or(Ok(()), Err)
    }
}
