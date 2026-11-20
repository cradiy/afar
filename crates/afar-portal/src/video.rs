use std::{cell::RefCell, io::Cursor, os::fd::BorrowedFd, rc::Rc, time::Duration};

use pipewire::{
    self as pw,
    properties::properties,
    spa,
    stream::{StreamFlags, StreamListener, StreamRc, StreamState},
};
use spa::pod::{Object, Pod, Property, PropertyFlags, Value, serialize::PodSerializer};

struct State {
    size: (u32, u32),
    latest: Option<Frame>,
    streaming: bool,
    bound: bool,
    negotiated: bool,
    explicit_trigger_enabled: bool,
    error: Option<String>,
}

struct Frame {
    pixels: Vec<u8>,
    pending: bool,
}

impl State {
    fn has_pending_frame(&self) -> bool {
        self.latest.as_ref().is_some_and(|frame| frame.pending)
    }

    fn republish_frame(&mut self) {
        if let Some(frame) = &mut self.latest {
            frame.pending = true;
        }
    }
}

pub(crate) struct Video {
    _listener: StreamListener<Rc<RefCell<State>>>,
    stream: StreamRc,
    loop_: pw::loop_::LoopRc,
    state: Rc<RefCell<State>>,
}

fn property(key: u32, value: Value) -> Property {
    Property {
        key,
        flags: PropertyFlags::empty(),
        value,
    }
}
fn pod(type_: u32, id: u32, properties: Vec<Property>) -> super::Result<Vec<u8>> {
    Ok(PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &Value::Object(Object {
            type_,
            id,
            properties,
        }),
    )?
    .0
    .into_inner())
}
fn format(size: (u32, u32)) -> super::Result<Vec<u8>> {
    pod(
        spa::sys::SPA_TYPE_OBJECT_Format,
        spa::sys::SPA_PARAM_EnumFormat,
        vec![
            property(
                spa::sys::SPA_FORMAT_mediaType,
                Value::Id(spa::utils::Id(spa::sys::SPA_MEDIA_TYPE_video)),
            ),
            property(
                spa::sys::SPA_FORMAT_mediaSubtype,
                Value::Id(spa::utils::Id(spa::sys::SPA_MEDIA_SUBTYPE_raw)),
            ),
            property(
                spa::sys::SPA_FORMAT_VIDEO_format,
                Value::Id(spa::utils::Id(pixel_format().as_raw())),
            ),
            property(
                spa::sys::SPA_FORMAT_VIDEO_size,
                Value::Rectangle(spa::utils::Rectangle {
                    width: size.0,
                    height: size.1,
                }),
            ),
            property(
                spa::sys::SPA_FORMAT_VIDEO_framerate,
                Value::Fraction(spa::utils::Fraction { num: 0, denom: 1 }),
            ),
            property(
                spa::sys::SPA_FORMAT_VIDEO_maxFramerate,
                Value::Fraction(spa::utils::Fraction { num: 60, denom: 1 }),
            ),
        ],
    )
}
fn pixel_format() -> spa::param::video::VideoFormat {
    if cfg!(target_endian = "little") {
        spa::param::video::VideoFormat::BGRA
    } else {
        spa::param::video::VideoFormat::ARGB
    }
}
fn buffers(size: (u32, u32)) -> super::Result<Vec<u8>> {
    pod(
        spa::sys::SPA_TYPE_OBJECT_ParamBuffers,
        spa::sys::SPA_PARAM_Buffers,
        vec![
            property(spa::sys::SPA_PARAM_BUFFERS_buffers, Value::Int(4)),
            property(spa::sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            property(
                spa::sys::SPA_PARAM_BUFFERS_size,
                Value::Int((size.0 * size.1 * 4) as i32),
            ),
            property(
                spa::sys::SPA_PARAM_BUFFERS_stride,
                Value::Int((size.0 * 4) as i32),
            ),
            property(
                spa::sys::SPA_PARAM_BUFFERS_dataType,
                Value::Int((1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr)),
            ),
        ],
    )
}

impl Video {
    pub(crate) fn new(size: (u32, u32)) -> super::Result<Self> {
        pw::init();
        let loop_ = pw::loop_::LoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&loop_, None)?;
        let core = context.connect_rc(None)?;
        let stream = StreamRc::new(
            core,
            "Afar ScreenCast",
            properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Screen",
                *pw::keys::MEDIA_CLASS => "Video/Source",
                *pw::keys::NODE_NAME => "afar-screencast",
                "node.virtual" => "true",
            },
        )?;
        let state = Rc::new(RefCell::new(State {
            size,
            latest: None,
            streaming: false,
            bound: false,
            negotiated: false,
            explicit_trigger_enabled: false,
            error: None,
        }));
        let listener = stream
            .add_local_listener_with_user_data(state.clone())
            .state_changed(|_, state, _, new| {
                log::debug!("PipeWire state: {new:?}");
                let mut state = state.borrow_mut();
                state.streaming = matches!(new, StreamState::Streaming);
                if state.streaming {
                    state.republish_frame();
                }
                if matches!(new, StreamState::Paused | StreamState::Streaming) {
                    state.bound = true;
                }
                match new {
                    StreamState::Error(message) => state.error = Some(message),
                    StreamState::Unconnected if state.bound => {
                        state.error = Some("PipeWire stream disconnected".into())
                    }
                    _ => (),
                }
            })
            .param_changed(|stream, state, id, param| {
                if id != spa::sys::SPA_PARAM_Format {
                    return;
                }
                let mut state = state.borrow_mut();
                state.negotiated = false;
                let Some(param) = param else {
                    return;
                };
                let result = (|| -> super::Result<()> {
                    let mut info = spa::param::video::VideoInfoRaw::new();
                    info.parse(param)?;
                    if info.format() != pixel_format()
                        || (info.size().width, info.size().height) != state.size
                    {
                        return Err("PipeWire negotiated an unsupported video format".into());
                    }
                    let params = buffers(state.size)?;
                    stream.update_params(&mut [
                        Pod::from_bytes(&params).ok_or("Invalid video buffer parameters")?
                    ])?;
                    Ok(())
                })();
                match result {
                    Ok(()) => {
                        state.negotiated = true;
                        state.republish_frame();
                    }
                    Err(error) => state.error = Some(error.to_string()),
                }
            })
            .register()?;
        let format = format(size)?;
        stream.connect(
            spa::utils::Direction::Output,
            None,
            StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS,
            &mut [Pod::from_bytes(&format).ok_or("Invalid video format parameters")?],
        )?;
        Ok(Self {
            _listener: listener,
            stream,
            loop_,
            state,
        })
    }
    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.loop_.fd()
    }
    pub(crate) fn iterate(&self) -> super::Result<()> {
        if self
            .loop_
            .iterate(pw::loop_::Timeout::Finite(Duration::ZERO))
            < 0
        {
            return Err("PipeWire event dispatch failed".into());
        }
        if let Some(error) = self.state.borrow_mut().error.take() {
            return Err(error.into());
        }
        let (prime, drive) = {
            let mut state = self.state.borrow_mut();
            let active = state.streaming && state.negotiated;
            let prime = active && !state.explicit_trigger_enabled;
            state.explicit_trigger_enabled |= active;
            (prime, active && state.has_pending_frame())
        };
        if prime {
            // Opt into explicit driving before the first buffer can auto-trigger a cycle.
            self.stream.trigger_process()?;
        }
        // Queue on this worker before driving the graph; no pixel copy runs in an RT callback.
        if drive && self.queue_frame()? {
            self.stream.trigger_process()?;
        }
        Ok(())
    }
    fn queue_frame(&self) -> super::Result<bool> {
        let Some(mut buffer) = self.stream.dequeue_buffer() else {
            return Ok(false);
        };
        let data = buffer
            .datas_mut()
            .first_mut()
            .ok_or("PipeWire supplied a buffer without image storage")?;
        let destination = data
            .data()
            .ok_or("PipeWire video buffer is not CPU-mapped")?;
        let mut state = self.state.borrow_mut();
        let stride = (state.size.0 * 4) as i32;
        let frame = state.latest.as_mut().unwrap();
        let pixels = &frame.pixels;
        if destination.len() < pixels.len() {
            return Err("PipeWire video buffer is smaller than the negotiated frame".into());
        }
        destination[..pixels.len()].copy_from_slice(pixels);
        let chunk = data.chunk_mut();
        *chunk.offset_mut() = 0;
        *chunk.stride_mut() = stride;
        *chunk.size_mut() = pixels.len() as u32;
        frame.pending = false;
        Ok(true)
    }
    pub(crate) fn node(&self) -> Option<u32> {
        self.state
            .borrow()
            .bound
            .then(|| self.stream.node_id())
            .filter(|id| *id != u32::MAX)
    }
    pub(crate) fn active(&self) -> bool {
        let state = self.state.borrow();
        state.streaming && state.negotiated
    }
    pub(crate) fn wants_frame(&self) -> bool {
        self.active() && !self.state.borrow().has_pending_frame()
    }
    pub(crate) fn submit(&self, size: (u32, u32), pixels: Vec<u8>) -> super::Result<()> {
        if self.state.borrow().size != size {
            let mut state = self.state.borrow_mut();
            state.size = size;
            state.negotiated = false;
            drop(state);
            let format = format(size)?;
            self.stream.update_params(&mut [
                Pod::from_bytes(&format).ok_or("Invalid updated video format")?
            ])?;
        }
        self.state.borrow_mut().latest = Some(Frame {
            pixels,
            pending: true,
        });
        Ok(())
    }
}
