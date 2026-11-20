use std::io;

use calloop::timer::{TimeoutAction, Timer};
use smithay::backend::renderer::Color32F;

use super::{DeviceState, FailedFrame, Session};
use crate::Result;

impl Session {
    pub(super) fn cancel_cursor_timers(&mut self) {
        if let Some(device) = &mut self.device {
            for output in device.outputs.values_mut() {
                if let Some(token) = output.cursor_timer.take() {
                    self.handle.remove(token);
                }
            }
        }
    }

    pub(super) fn draw(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        let selected = self.device.as_mut().unwrap();
        let graphics = selected.graphics.clone();
        let mut graphics = graphics.as_source_mut();
        let device = graphics.device_mut();
        let source = self.wayland.clone();
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        for (connector, output) in &mut selected.outputs {
            let Some(binding) = &output.binding else {
                continue;
            };
            if !binding.desktop_enabled {
                continue;
            }
            let Some(id) = &binding.kms else {
                continue;
            };
            if output.flight.is_some() || !device.frame_requested(id) {
                continue;
            }
            if let Some(token) = output.cursor_timer.take() {
                self.handle.remove(token);
            }
            if !server.output_power_enabled(&binding.identity) {
                continue;
            }
            let configuration = server
                .outputs()
                .find_map(|(identity, configuration)| {
                    (identity == &binding.identity).then_some(configuration)
                })
                .expect("an active output binding is published");
            let (cursor, next) =
                self.cursor
                    .as_mut()
                    .unwrap()
                    .prepare(server, configuration, device.renderer())?;
            let frame = device.render(
                id,
                Some(&binding.identity),
                server,
                Color32F::new(0.055, 0.06, 0.07, 1.),
                cursor,
            )?;
            let Some(frame) = frame else {
                continue;
            };
            let completion = match frame.completion() {
                Ok(completion) => completion,
                Err(error) => {
                    let message = error.to_string();
                    self.failed_frame =
                        Some(FailedFrame::Frame(std::mem::ManuallyDrop::new(error)));
                    return Err(io::Error::other(message).into());
                }
            };
            let port = *connector;
            match self
                .handle
                .insert_source(completion, move |(frame, result), _, session| {
                    let selected = session
                        .device
                        .as_mut()
                        .expect("GPU completion retains its device owner");
                    let output = selected
                        .outputs
                        .get_mut(&port)
                        .expect("GPU completion retains its output owner");
                    assert!(output.flight.take().is_some());
                    if selected.state != DeviceState::Connected || output.binding.is_none() {
                        log::debug!("Retired output frame completed: {result:?}");
                        drop(frame);
                        selected.outputs.remove(&port);
                        session.redraw_ping.ping();
                        return;
                    }
                    let current = output.binding.as_ref().unwrap().kms.clone();
                    let graphics = selected.graphics.clone();
                    if let Err(error) = result {
                        drop(frame);
                        session.graphics_failed(error.into());
                        return;
                    }
                    let mut graphics = graphics.as_source_mut();
                    let device = graphics.device_mut();
                    let progress = device.gpu_ready(frame);
                    match progress {
                        Ok(progress) => {
                            if progress.redraw
                                || current
                                    .as_ref()
                                    .is_some_and(|id| device.frame_requested(id))
                                || session
                                    .wayland
                                    .as_source_ref()
                                    .server()
                                    .pending_output_change()
                                    .is_some()
                            {
                                session.queue_render();
                            }
                        }
                        Err(error) => session.graphics_failed(error.into()),
                    }
                }) {
                Ok(token) => output.flight = Some(token),
                Err(error) => {
                    self.failed_frame = Some(FailedFrame::Completion(Box::new(error.inserted)));
                    return Err(error.error.into());
                }
            }
            if let Some(delay) = next {
                output.cursor_timer = Some(
                    self.handle
                        .insert_source(Timer::from_duration(delay), move |_, _, session| {
                            session
                                .device
                                .as_mut()
                                .expect("cursor timer retains its device owner")
                                .outputs
                                .get_mut(&port)
                                .expect("cursor timer retains its output owner")
                                .cursor_timer = None;
                            if !session.closing {
                                session.redraw_output(port);
                            }
                            TimeoutAction::Drop
                        })
                        .map_err(|error| error.error)?,
                );
            }
        }
        server.flush()?;
        Ok(())
    }
}
