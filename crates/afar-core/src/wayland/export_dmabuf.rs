use std::{io, sync::Mutex, time::Duration};

use smithay::{
    backend::{
        allocator::{
            Allocator, Buffer as _, Format,
            dmabuf::{AsDmabuf, Dmabuf},
        },
        renderer::ErasedContextId,
    },
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols_wlr::export_dmabuf::v1::server::{
            zwlr_export_dmabuf_frame_v1::{self as frame, ZwlrExportDmabufFrameV1},
            zwlr_export_dmabuf_manager_v1::{self as manager, ZwlrExportDmabufManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
            backend::ClientId,
        },
    },
    wayland::image_copy_capture::CaptureFailureReason,
};

use super::{ClientState, OutputConfiguration, State, WaylandServer};

// Each export owns a fresh GPU buffer; bound outstanding allocations as well as requests.
const MAX_FRAMES_PER_CLIENT: usize = 4;
const MAX_FRAMES: usize = 16;

#[derive(Clone)]
struct Specification {
    output: Output,
    configuration: OutputConfiguration,
    generation: u64,
    context: ErasedContextId,
    format: Format,
    cursor: bool,
}

#[derive(PartialEq)]
enum Phase {
    Queued,
    InFlight,
    Done,
}

pub(super) struct FrameData {
    specification: Option<Specification>,
    phase: Mutex<Phase>,
}

#[derive(Default)]
pub(super) struct Exports {
    frames: Vec<Weak<ZwlrExportDmabufFrameV1>>,
}

impl Exports {
    pub fn ready(&self, identity: &WeakOutput) -> bool {
        self.frames
            .iter()
            .filter_map(|frame| frame.upgrade().ok())
            .any(|frame| {
                let data = frame.data::<FrameData>().unwrap();
                data.specification
                    .as_ref()
                    .is_some_and(|spec| spec.output == *identity)
                    && *data.phase.lock().unwrap() == Phase::Queued
            })
    }

    pub fn paint_cursor(&self, identity: &WeakOutput) -> bool {
        self.frames
            .iter()
            .filter_map(|frame| frame.upgrade().ok())
            .any(|frame| {
                let data = frame.data::<FrameData>().unwrap();
                data.specification
                    .as_ref()
                    .is_some_and(|spec| spec.output == *identity && spec.cursor)
                    && *data.phase.lock().unwrap() != Phase::Done
            })
    }

    pub fn take_requests(&mut self, identity: &WeakOutput) -> Vec<Request> {
        let mut requests = Vec::new();
        for frame in self.frames.iter().filter_map(|frame| frame.upgrade().ok()) {
            let data = frame.data::<FrameData>().unwrap();
            let mut phase = data.phase.lock().unwrap();
            if *phase == Phase::Queued
                && data
                    .specification
                    .as_ref()
                    .is_some_and(|spec| spec.output == *identity)
            {
                *phase = Phase::InFlight;
                requests.push(Request {
                    specification: data.specification.clone().unwrap(),
                    frame: frame.clone(),
                });
            }
        }
        requests
    }
}

fn cancel(frame: &ZwlrExportDmabufFrameV1, reason: frame::CancelReason) {
    let mut phase = frame.data::<FrameData>().unwrap().phase.lock().unwrap();
    if *phase != Phase::Done {
        *phase = Phase::Done;
        if frame.is_alive() {
            frame.cancel(reason);
        }
    }
}

pub(crate) struct Request {
    frame: ZwlrExportDmabufFrameV1,
    specification: Specification,
}

impl Request {
    pub fn configuration(&self) -> OutputConfiguration {
        self.specification.configuration
    }
    pub fn paint_cursor(&self) -> bool {
        self.specification.cursor
    }
    pub fn failed(&self) -> bool {
        !self.frame.is_alive()
            || *self
                .frame
                .data::<FrameData>()
                .unwrap()
                .phase
                .lock()
                .unwrap()
                == Phase::Done
    }
    pub fn fail(self, reason: CaptureFailureReason) {
        cancel(
            &self.frame,
            match reason {
                CaptureFailureReason::BufferConstraints => frame::CancelReason::Resizing,
                _ => frame::CancelReason::Temporary,
            },
        );
    }
    pub fn allocate(&self, server: &WaylandServer) -> io::Result<Dmabuf> {
        let capabilities = server
            .state
            .capture_dmabuf
            .as_ref()
            .expect("queued exports have an active producer");
        let size = self.configuration().size;
        let format = self.specification.format;
        let buffer = capabilities
            .allocator
            .borrow_mut()
            .create_buffer(
                size.w as u32,
                size.h as u32,
                format.code,
                &[format.modifier],
            )
            .map_err(io::Error::other)?;
        let buffer = buffer.export().map_err(io::Error::other)?;
        if buffer.format() != format {
            return Err(io::Error::other(
                "export allocator did not produce the verified capture format",
            ));
        }
        Ok(buffer)
    }
    fn success(self, buffer: &Dmabuf, stamp: Duration) -> io::Result<()> {
        if self.failed() {
            return Ok(());
        }
        let sizes: Vec<u32> = buffer
            .handles()
            .map(|fd| {
                let size = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0))?;
                u32::try_from(size).map_err(|_| {
                    io::Error::other("export DMA-BUF object exceeds protocol size range")
                })
            })
            .collect::<io::Result<_>>()?;
        let format = buffer.format();
        let modifier = u64::from(format.modifier);
        let size = buffer.size();
        *self
            .frame
            .data::<FrameData>()
            .unwrap()
            .phase
            .lock()
            .unwrap() = Phase::Done;
        // Publish FDs only after the fenced copy and the final permission check.
        // Buffers are never reused: retaining or modifying one cannot affect another frame.
        // The XML declares a flags enum without a zero entry or bitfield marker.
        self.frame
            .send_event(frame::Event::Frame {
                width: size.w as u32,
                height: size.h as u32,
                offset_x: 0,
                offset_y: 0,
                buffer_flags: buffer.flags().bits(),
                flags: WEnum::Unknown(0),
                format: format.code as u32,
                mod_high: (modifier >> 32) as u32,
                mod_low: modifier as u32,
                num_objects: buffer.num_planes() as u32,
            })
            .map_err(io::Error::other)?;
        for (index, (((fd, size), offset), stride)) in buffer
            .handles()
            .zip(sizes)
            .zip(buffer.offsets())
            .zip(buffer.strides())
            .enumerate()
        {
            self.frame
                .object(index as u32, fd, size, offset, stride, index as u32);
        }
        self.frame.ready(
            (stamp.as_secs() >> 32) as u32,
            stamp.as_secs() as u32,
            stamp.subsec_nanos(),
        );
        Ok(())
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        cancel(&self.frame, frame::CancelReason::Temporary);
    }
}

impl WaylandServer {
    pub(super) fn enable_export_dmabuf(&mut self) {
        if self.state.export_dmabuf.is_none() {
            self.display
                .handle()
                .create_global::<State, ZwlrExportDmabufManagerV1, _>(1, ());
            self.state.export_dmabuf = Some(Exports::default());
        }
    }

    pub(crate) fn complete_export_capture(
        &mut self,
        request: Request,
        buffer: &Dmabuf,
        stamp: Duration,
    ) -> io::Result<()> {
        self.state.refresh_export_dmabuf();
        request.success(buffer, stamp)
    }
}

impl State {
    pub(super) fn refresh_export_dmabuf(&mut self) {
        let allowed = !self.session_lock.active() && self.rendering_active;
        let outputs = &self.outputs;
        let capabilities = self.capture_dmabuf.as_ref();
        let Some(export) = &mut self.export_dmabuf else {
            return;
        };
        export.frames.retain(|frame| {
            let Ok(frame) = frame.upgrade() else {
                return false;
            };
            let data = frame.data::<FrameData>().unwrap();
            let spec = data.specification.as_ref().unwrap();
            let current = outputs.get(&spec.output.downgrade());
            let configuration = allowed
                .then(|| current.and_then(|output| output.readback_configuration()))
                .flatten();
            let reason = if current.is_none() {
                Some(frame::CancelReason::Permanent)
            } else if configuration.is_none()
                || capabilities
                    .is_none_or(|cap| cap.context != spec.context || cap.format != spec.format)
            {
                Some(frame::CancelReason::Temporary)
            } else if configuration != Some(spec.configuration)
                || current.is_some_and(|output| output.frame_generation != spec.generation)
            {
                Some(frame::CancelReason::Resizing)
            } else {
                None
            };
            if let Some(reason) = reason {
                cancel(&frame, reason);
            }
            *data.phase.lock().unwrap() != Phase::Done
        });
    }

    fn export_frame(
        &mut self,
        manager: &ZwlrExportDmabufManagerV1,
        output: smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        cursor: bool,
        id: New<ZwlrExportDmabufFrameV1>,
        init: &mut DataInit<'_, Self>,
    ) {
        self.refresh_export_dmabuf();
        let client = manager.client().unwrap();
        let specification = (|| {
            let output = Output::from_resource(&output).ok_or(frame::CancelReason::Permanent)?;
            if self.outputs.get(&output.downgrade()).is_none() {
                return Err(frame::CancelReason::Permanent);
            }
            let configuration = self
                .readback_configuration(&output.downgrade())
                .ok_or(frame::CancelReason::Temporary)?;
            let capabilities = self
                .capture_dmabuf
                .as_ref()
                .ok_or(frame::CancelReason::Temporary)?;
            Ok(Specification {
                configuration,
                generation: self
                    .outputs
                    .get(&output.downgrade())
                    .unwrap()
                    .frame_generation,
                output,
                context: capabilities.context.clone(),
                format: capabilities.format,
                cursor,
            })
        })();
        let export = self.export_dmabuf.as_ref().unwrap();
        let exhausted = export.frames.len() >= MAX_FRAMES
            || export
                .frames
                .iter()
                .filter_map(|frame| frame.upgrade().ok())
                .filter(|frame| {
                    frame
                        .client()
                        .is_some_and(|owner| owner.id() == client.id())
                })
                .count()
                >= MAX_FRAMES_PER_CLIENT;
        let (specification, failure) = match specification {
            Ok(specification) => (Some(specification), None),
            Err(reason) => (None, Some(reason)),
        };
        let frame = init.init(
            id,
            FrameData {
                specification,
                phase: Mutex::new(Phase::Queued),
            },
        );
        if let Some(reason) = failure {
            cancel(&frame, reason);
        } else if exhausted {
            cancel(&frame, frame::CancelReason::Temporary);
        } else {
            self.export_dmabuf
                .as_mut()
                .unwrap()
                .frames
                .push(frame.downgrade());
            self.output_update = true;
        }
    }
}

impl GlobalDispatch<ZwlrExportDmabufManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrExportDmabufManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_unrestricted(&client)
    }
}

impl Dispatch<ZwlrExportDmabufManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ZwlrExportDmabufManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => state.export_frame(resource, output, overlay_cursor != 0, frame, init),
            manager::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwlrExportDmabufFrameV1, FrameData> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZwlrExportDmabufFrameV1,
        request: frame::Request,
        data: &FrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            frame::Request::Destroy => *data.phase.lock().unwrap() = Phase::Done,
            _ => unreachable!(),
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &ZwlrExportDmabufFrameV1, data: &FrameData) {
        *data.phase.lock().unwrap() = Phase::Done;
    }
}
