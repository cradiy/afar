use std::{
    collections::HashMap,
    fs::File,
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{fs::FileExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    delegate_noop, event_created_child,
    protocol::{wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool},
};
use wayland_protocols::ext::{
    foreign_toplevel_list::v1::client::{
        ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list,
    },
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1 as windows,
        ext_image_capture_source_v1 as source,
        ext_output_image_capture_source_manager_v1 as outputs,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as manager,
        ext_image_copy_capture_session_v1 as session,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceTarget {
    Monitor(String),
    Window(String),
}

#[derive(Debug, Clone)]
pub struct Source {
    pub target: SourceTarget,
    pub title: String,
    pub app_id: Option<String>,
}

#[derive(Default)]
struct Output {
    object: Option<wl_output::WlOutput>,
    name: Option<String>,
    description: Option<String>,
}
struct Window {
    object: handle::ExtForeignToplevelHandleV1,
    identifier: String,
    title: String,
    app_id: String,
}

#[derive(Default)]
struct State {
    shm: Option<wl_shm::WlShm>,
    manager: Option<manager::ExtImageCopyCaptureManagerV1>,
    windows_manager: Option<windows::ExtForeignToplevelImageCaptureSourceManagerV1>,
    outputs_manager: Option<outputs::ExtOutputImageCaptureSourceManagerV1>,
    outputs: HashMap<u32, Output>,
    windows: HashMap<ObjectId, Window>,
    size: Option<(u32, u32)>,
    pending_size: Option<(u32, u32)>,
    pending_argb: bool,
    error: Option<String>,
    argb: bool,
    constraints: bool,
    ready: bool,
    failed: Option<frame::FailureReason>,
    stopped: bool,
}

pub(crate) struct CapturedFrame {
    pub size: (u32, u32),
    pub pixels: Vec<u8>,
}

pub(crate) struct Capture {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    _source: Option<source::ExtImageCaptureSourceV1>,
    session: Option<session::ExtImageCopyCaptureSessionV1>,
    frame: Option<frame::ExtImageCopyCaptureFrameV1>,
    buffer: Option<Buffer>,
}
struct Buffer {
    object: wl_buffer::WlBuffer,
    file: File,
    size: (u32, u32),
    bytes: usize,
    initialized: bool,
}
impl Drop for Buffer {
    fn drop(&mut self) {
        self.object.destroy();
    }
}

pub(crate) fn socket() -> io::Result<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY")
        .ok_or_else(|| io::Error::other("WAYLAND_DISPLAY is not set"))?;
    let display = PathBuf::from(display);
    if display.is_absolute() {
        return Ok(display);
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    Ok(PathBuf::from(runtime).join(display))
}

impl Capture {
    pub(crate) fn connect(path: &Path, stop: BorrowedFd<'_>) -> super::Result<Self> {
        let connection = Connection::from_socket(UnixStream::connect(path)?)?;
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            connection,
            queue,
            state: State::default(),
            _source: None,
            session: None,
            frame: None,
            buffer: None,
        };
        client.roundtrip(stop)?;
        client.roundtrip(stop)?;
        if client.state.manager.is_none() || client.state.shm.is_none() {
            return Err(
                "The compositor does not provide standard image copy capture and SHM".into(),
            );
        }
        Ok(client)
    }
    pub(crate) fn sources(&self) -> Vec<Source> {
        let mut sources = Vec::new();
        if self.state.outputs_manager.is_some() {
            sources.extend(self.state.outputs.values().filter_map(|output| {
                Some(Source {
                    target: SourceTarget::Monitor(output.name.clone()?),
                    title: output.description.clone().or_else(|| output.name.clone())?,
                    app_id: None,
                })
            }));
        }
        if self.state.windows_manager.is_some() {
            sources.extend(
                self.state
                    .windows
                    .values()
                    .filter(|window| !window.identifier.is_empty())
                    .map(|window| Source {
                        target: SourceTarget::Window(window.identifier.clone()),
                        title: window.title.clone(),
                        app_id: Some(window.app_id.clone()),
                    }),
            );
        }
        sources.sort_by(|a, b| a.title.cmp(&b.title));
        sources
    }
    pub(crate) fn select(
        &mut self,
        target: &SourceTarget,
        cursor: bool,
        stop: BorrowedFd<'_>,
    ) -> super::Result<()> {
        let qh = self.queue.handle();
        let source = match target {
            SourceTarget::Monitor(name) => {
                let output = self
                    .state
                    .outputs
                    .values()
                    .find(|output| output.name.as_ref() == Some(name))
                    .and_then(|output| output.object.as_ref())
                    .ok_or("The selected output is no longer available")?;
                self.state
                    .outputs_manager
                    .as_ref()
                    .ok_or("Output capture is unavailable")?
                    .create_source(output, &qh, ())
            }
            SourceTarget::Window(identifier) => {
                let window = self
                    .state
                    .windows
                    .values()
                    .find(|window| &window.identifier == identifier)
                    .ok_or("The selected window is no longer available")?;
                self.state
                    .windows_manager
                    .as_ref()
                    .ok_or("Window capture is unavailable")?
                    .create_source(&window.object, &qh, ())
            }
        };
        let options = if cursor {
            manager::Options::PaintCursors
        } else {
            manager::Options::empty()
        };
        self.session = Some(self.state.manager.as_ref().unwrap().create_session(
            &source,
            options,
            &qh,
            (),
        ));
        self._source = Some(source);
        self.roundtrip(stop)?;
        self.size()?;
        Ok(())
    }
    pub(crate) fn size(&self) -> super::Result<(u32, u32)> {
        if self.state.stopped {
            return Err("The capture session stopped".into());
        }
        if !self.state.constraints || !self.state.argb {
            return Err("ARGB8888 capture constraints are unavailable".into());
        }
        let size = self
            .state
            .size
            .ok_or("Capture dimensions are unavailable")?;
        frame_bytes(size)?;
        Ok(size)
    }
    pub(crate) fn in_flight(&self) -> bool {
        self.frame.is_some()
    }
    pub(crate) fn request(&mut self) -> super::Result<()> {
        if self.frame.is_some() {
            return Ok(());
        }
        let size = self.size()?;
        if self
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.size != size)
        {
            let bytes = frame_bytes(size)?;
            let file = File::from(rustix::fs::memfd_create(
                c"afar-screencast",
                rustix::fs::MemfdFlags::CLOEXEC,
            )?);
            file.set_len(bytes as u64)?;
            let pool = self.state.shm.as_ref().unwrap().create_pool(
                file.as_fd(),
                bytes as i32,
                &self.queue.handle(),
                (),
            );
            let object = pool.create_buffer(
                0,
                size.0 as i32,
                size.1 as i32,
                (size.0 * 4) as i32,
                wl_shm::Format::Argb8888,
                &self.queue.handle(),
                (),
            );
            pool.destroy();
            self.buffer = Some(Buffer {
                object,
                file,
                size,
                bytes,
                initialized: false,
            });
        }
        let frame = self
            .session
            .as_ref()
            .unwrap()
            .create_frame(&self.queue.handle(), ());
        let buffer = self.buffer.as_ref().unwrap();
        frame.attach_buffer(&buffer.object);
        if !buffer.initialized {
            frame.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        }
        frame.capture();
        self.frame = Some(frame);
        self.flush()?;
        Ok(())
    }
    pub(crate) fn take_frame(&mut self) -> super::Result<Option<CapturedFrame>> {
        if let Some(error) = self.state.error.take() {
            return Err(error.into());
        }
        if self.state.stopped {
            return Err("The capture session stopped".into());
        }
        if let Some(failed) = self.state.failed.take() {
            self.frame.take().unwrap().destroy();
            if failed == frame::FailureReason::BufferConstraints {
                self.buffer = None;
                return Ok(None);
            }
            return Err(format!("Window capture failed: {failed:?}").into());
        }
        if !std::mem::take(&mut self.state.ready) {
            return Ok(None);
        }
        self.frame.take().unwrap().destroy();
        let buffer = self.buffer.as_mut().unwrap();
        let mut pixels = vec![0; buffer.bytes];
        buffer.file.read_exact_at(&mut pixels, 0)?;
        buffer.initialized = true;
        Ok(Some(CapturedFrame {
            size: buffer.size,
            pixels,
        }))
    }
    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.connection.as_fd()
    }
    pub(crate) fn flush(&self) -> super::Result<()> {
        self.connection.flush()?;
        Ok(())
    }
    pub(crate) fn dispatch_pending(&mut self) -> super::Result<()> {
        self.queue.dispatch_pending(&mut self.state)?;
        Ok(())
    }
    pub(crate) fn read(&mut self) -> super::Result<()> {
        if let Some(read) = self.queue.prepare_read() {
            read.read()?;
        }
        self.dispatch_pending()
    }
    fn roundtrip(&mut self, stop: BorrowedFd<'_>) -> super::Result<()> {
        let done = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.queue.handle(), done.clone());
        let deadline = Instant::now() + Duration::from_secs(3);
        while !done.load(Ordering::Relaxed) {
            self.flush()?;
            self.dispatch_pending()?;
            if done.load(Ordering::Relaxed) {
                break;
            }
            let Some(read) = self.queue.prepare_read() else {
                continue;
            };
            let fd = read.connection_fd();
            let mut fds = [
                PollFd::new(&fd, PollFlags::IN),
                PollFd::new(&stop, PollFlags::IN),
            ];
            let timeout = deadline
                .checked_duration_since(Instant::now())
                .ok_or("Wayland capture handshake timed out")?;
            if poll(&mut fds, Some(&Timespec::try_from(timeout)?))? == 0 {
                return Err("Wayland capture handshake timed out".into());
            }
            if !fds[1].revents().is_empty() {
                return Err("Capture request cancelled".into());
            }
            read.read()?;
            self.dispatch_pending()?;
        }
        Ok(())
    }
}

fn frame_bytes(size: (u32, u32)) -> super::Result<usize> {
    let bytes = u64::from(size.0)
        .checked_mul(u64::from(size.1))
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|bytes| *bytes > 0 && *bytes <= 256 * 1024 * 1024)
        .ok_or("Capture frame exceeds the 256 MiB SHM limit")?;
    Ok(bytes as usize)
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_shm" => state.shm = Some(registry.bind(name, version.min(2), qh, ())),
                "wl_output" if version >= 4 => {
                    state.outputs.insert(
                        name,
                        Output {
                            object: Some(registry.bind(name, 4, qh, name)),
                            ..Output::default()
                        },
                    );
                }
                "ext_foreign_toplevel_list_v1" => {
                    let _: list::ExtForeignToplevelListV1 = registry.bind(name, 1, qh, ());
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, qh, ()))
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.outputs_manager = Some(registry.bind(name, 1, qh, ()))
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.windows_manager = Some(registry.bind(name, 1, qh, ()))
                }
                _ => (),
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.remove(&name);
            }
            _ => unreachable!(),
        }
    }
}
impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.get_mut(id) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = Some(name),
            wl_output::Event::Description { description } => output.description = Some(description),
            _ => (),
        }
    }
}
impl Dispatch<list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &list::ExtForeignToplevelListV1,
        event: list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let list::Event::Toplevel { toplevel } = event {
            state.windows.insert(
                toplevel.id(),
                Window {
                    object: toplevel,
                    identifier: String::new(),
                    title: String::new(),
                    app_id: String::new(),
                },
            );
        }
    }
    event_created_child!(State, list::ExtForeignToplevelListV1, [0 => (handle::ExtForeignToplevelHandleV1, ())]);
}
impl Dispatch<handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        object: &handle::ExtForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, handle::Event::Closed) {
            state.windows.remove(&object.id());
            return;
        }
        let window = state.windows.get_mut(&object.id()).unwrap();
        match event {
            handle::Event::Identifier { identifier } => window.identifier = identifier,
            handle::Event::Title { title } => window.title = title,
            handle::Event::AppId { app_id } => window.app_id = app_id,
            _ => (),
        }
    }
}
impl Dispatch<session::ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &session::ExtImageCopyCaptureSessionV1,
        event: session::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            session::Event::BufferSize { width, height } => {
                state.pending_size = Some((width, height))
            }
            session::Event::ShmFormat {
                format: wayland_client::WEnum::Value(wl_shm::Format::Argb8888),
            } => state.pending_argb = true,
            session::Event::Done => {
                state.size = state.pending_size.take();
                state.argb = std::mem::take(&mut state.pending_argb);
                state.constraints = true;
            }
            session::Event::Stopped => state.stopped = true,
            _ => (),
        }
    }
}
impl Dispatch<frame::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &frame::ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            frame::Event::Ready => state.ready = true,
            frame::Event::Failed { reason } => match reason.into_result() {
                Ok(reason) => state.failed = Some(reason),
                Err(reason) => {
                    state.error = Some(format!("Unknown capture failure reason {reason}"))
                }
            },
            frame::Event::Transform { transform }
                if transform != wayland_client::WEnum::Value(wl_output::Transform::Normal) =>
            {
                state.error =
                    Some("The compositor returned an unsupported capture transform".into())
            }
            _ => (),
        }
    }
}
impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for State {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        done.store(true, Ordering::Relaxed);
    }
}
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: manager::ExtImageCopyCaptureManagerV1);
delegate_noop!(State: windows::ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(State: outputs::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: source::ExtImageCaptureSourceV1);
