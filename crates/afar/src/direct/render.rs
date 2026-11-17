use std::io;

use calloop::timer::{TimeoutAction, Timer};
use smithay::backend::renderer::Color32F;

use super::{DeviceState, FailedFrame, Session};
use crate::Result;

impl Session {
    pub(super) fn cancel_cursor_timer(&mut self) {
        if let Some(token) = self.cursor_timer.take() {
            self.handle.remove(token);
        }
    }

    pub(super) fn draw(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        if self.flight.is_some() {
            self.render_waiting = true;
            return Ok(());
        }
        self.cancel_cursor_timer();
        let selected = self.device.as_ref().unwrap();
        let Some((id, _)) = &selected.output else {
            return Ok(());
        };
        let graphics = selected.graphics.clone();
        let mut graphics = graphics.as_source_mut();
        let device = graphics.device_mut();
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        let Some(output) = server.output_identity() else {
            return Ok(());
        };
        if !server.output_power_enabled(&output) {
            return Ok(());
        }
        let (cursor, next) = self.cursor.as_mut().unwrap().prepare(
            server,
            server
                .outputs()
                .find_map(|(identity, configuration)| {
                    (identity == &output).then_some(configuration)
                })
                .unwrap(),
            device.renderer(),
        )?;
        let frame = device.render(
            id,
            Some(&output),
            server,
            Color32F::new(0.055, 0.06, 0.07, 1.),
            cursor,
        )?;
        server.flush()?;
        let Some(frame) = frame else {
            return Ok(());
        };
        let completion = match frame.completion() {
            Ok(completion) => completion,
            Err(error) => {
                let message = error.to_string();
                self.failed_frame = Some(FailedFrame::Frame(std::mem::ManuallyDrop::new(error)));
                return Err(io::Error::other(message).into());
            }
        };
        match self
            .handle
            .insert_source(completion, |(frame, result), _, session| {
                assert!(session.flight.take().is_some());
                let graphics = session.device.as_ref().unwrap().graphics.clone();
                if session.device.as_ref().unwrap().state != DeviceState::Connected {
                    log::debug!("Retired device frame completed: {result:?}");
                    drop(frame);
                    session.redraw_ping.ping();
                    return;
                }
                if let Err(error) = result {
                    drop(frame);
                    session.graphics_failed(error.into());
                    return;
                }
                let progress = graphics.as_source_mut().device_mut().gpu_ready(frame);
                match progress {
                    Ok(progress) => {
                        let waiting = std::mem::take(&mut session.render_waiting);
                        if progress.redraw || waiting {
                            session.queue_render();
                        }
                    }
                    Err(error) => session.graphics_failed(error.into()),
                }
            }) {
            Ok(token) => self.flight = Some(token),
            Err(error) => {
                self.failed_frame = Some(FailedFrame::Completion(Box::new(error.inserted)));
                return Err(error.error.into());
            }
        }
        if let Some(delay) = next {
            self.cursor_timer = Some(
                self.handle
                    .insert_source(Timer::from_duration(delay), |_, _, session| {
                        session.cursor_timer = None;
                        if !session.closing {
                            session.redraw();
                        }
                        TimeoutAction::Drop
                    })
                    .map_err(|error| error.error)?,
            );
        }
        Ok(())
    }
}
