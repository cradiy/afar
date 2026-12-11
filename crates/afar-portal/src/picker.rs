use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use futures_lite::future;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry,
        wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1},
    viewporter::client::{wp_viewport, wp_viewporter},
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::{
    Result, SourceTarget,
    capture::{Capture, CapturedFrame},
    screenshot::{capture_one_frame_blocking, sample_argb8888_pixel},
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const KEY_ESC: u32 = 1;

/// Interactive screen pixel color picker built entirely on standard Wayland
/// protocols (`ext_image_copy_capture_v1`, `zwlr_layer_shell_v1`, `wl_seat`,
/// `wp_viewporter`, `wp_cursor_shape_v1`).
///
/// Returns `Ok(Some((r, g, b)))` in `0.0..=1.0`, or `Ok(None)` when cancelled.
pub async fn pick_color(
    path: PathBuf,
    cancelled: async_channel::Receiver<()>,
) -> Result<Option<(f64, f64, f64)>> {
    let (stop, control) = UnixStream::pair()?;
    let (send, receive) = async_channel::bounded(1);
    thread::Builder::new()
        .name("afar-color-picker".into())
        .spawn(move || {
            let result =
                pick_color_blocking(&path, control.as_fd()).map_err(|error| error.to_string());
            let _ = send.send_blocking(result);
        })?;
    let outcome = future::or(
        async { Some(receive.recv().await) },
        async {
            let _ = cancelled.recv().await;
            None
        },
    )
    .await;
    drop(stop);
    match outcome {
        None => Ok(None),
        Some(Ok(Ok(color))) => Ok(color),
        Some(Ok(Err(error))) => Err(error.into()),
        Some(Err(error)) => Err(error.into()),
    }
}

fn is_stopped(stop: BorrowedFd<'_>) -> bool {
    let mut fds = [PollFd::new(&stop, PollFlags::IN)];
    matches!(poll(&mut fds, Some(&Timespec::default())), Ok(n) if n > 0 && !fds[0].revents().is_empty())
}

fn pick_color_blocking(path: &Path, stop: BorrowedFd<'_>) -> Result<Option<(f64, f64, f64)>> {
    if is_stopped(stop) {
        return Ok(None);
    }
    // Step 1: capture every active output before showing any overlay surface.
    let capture = match Capture::connect(path, stop) {
        Ok(capture) => capture,
        Err(_) if is_stopped(stop) => return Ok(None),
        Err(error) => return Err(error),
    };
    let monitors: Vec<String> = capture
        .sources()
        .into_iter()
        .filter_map(|source| match source.target {
            SourceTarget::Monitor(name) => Some(name),
            SourceTarget::Window(_) => None,
        })
        .collect();
    drop(capture);
    if monitors.is_empty() {
        return Err("No outputs are available to pick a color from".into());
    }
    let mut frames = HashMap::new();
    for name in monitors {
        match capture_one_frame_blocking(path, &SourceTarget::Monitor(name.clone()), false, stop)? {
            Some(frame) => {
                frames.insert(name, frame);
            }
            None => return Ok(None),
        }
    }
    if frames.is_empty() {
        return Err("Could not capture any output for color picking".into());
    }

    // Step 2: bind Wayland layer-shell + input globals and present frozen overlays.
    let connection = Connection::from_socket(UnixStream::connect(path)?)?;
    let mut queue: EventQueue<PickerState> = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut state = PickerState {
        frames,
        ..PickerState::default()
    };
    roundtrip(&connection, &mut queue, &mut state, stop)?;
    roundtrip(&connection, &mut queue, &mut state, stop)?;
    if state.compositor.is_none() || state.shm.is_none() || state.layer_shell.is_none() {
        return Err(
            "Compositor does not provide wl_compositor, wl_shm, and zwlr_layer_shell_v1".into(),
        );
    }

    let compositor = state.compositor.clone().unwrap();
    let layer_shell = state.layer_shell.clone().unwrap();
    let viewporter = state.viewporter.clone();
    let outputs: Vec<(String, wl_output::WlOutput)> = state
        .outputs
        .values()
        .filter_map(|output| {
            let name = output.name.clone()?;
            state.frames.contains_key(&name).then(|| (name, output.object.clone()))
        })
        .collect();
    if outputs.is_empty() {
        return Err("No captured outputs matched active wl_output globals".into());
    }

    for (name, output) in outputs {
        let surface = compositor.create_surface(&qh, ());
        let surface_id = surface.id();
        let viewport = viewporter
            .as_ref()
            .map(|vp| vp.get_viewport(&surface, &qh, ()));
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            Some(&output),
            zwlr_layer_shell_v1::Layer::Overlay,
            "afar-color-picker".into(),
            &qh,
            surface_id.clone(),
        );
        layer_surface.set_anchor(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        );
        layer_surface.set_exclusive_zone(-1);
        layer_surface
            .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
        layer_surface.set_size(0, 0);
        surface.commit();
        state.overlays.insert(
            surface_id,
            Overlay {
                output_name: name,
                surface,
                layer_surface,
                viewport,
                buffer: None,
                logical_size: (0, 0),
                closed: false,
            },
        );
    }

    let result = loop {
        if is_stopped(stop) {
            break Ok(None);
        }
        queue.dispatch_pending(&mut state)?;
        if let Some(outcome) = state.outcome.take() {
            break Ok(outcome);
        }
        if !state.overlays.is_empty() && state.overlays.values().all(|overlay| overlay.closed) {
            break Ok(None);
        }
        connection.flush()?;
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let fd = read.connection_fd();
        let mut fds = [
            PollFd::new(&stop, PollFlags::IN),
            PollFd::new(&fd, PollFlags::IN),
        ];
        if let Err(err) = poll(&mut fds, None) {
            if err == rustix::io::Errno::INTR {
                continue;
            }
            break Err(err.into());
        }
        if !fds[0].revents().is_empty() {
            break Ok(None);
        }
        if !fds[1].revents().is_empty() {
            read.read()?;
        }
    };

    state.teardown();
    let _ = connection.flush();
    result
}

fn roundtrip(
    connection: &Connection,
    queue: &mut EventQueue<PickerState>,
    state: &mut PickerState,
    stop: BorrowedFd<'_>,
) -> Result<()> {
    let done = Arc::new(AtomicBool::new(false));
    connection.display().sync(&queue.handle(), done.clone());
    let deadline = Instant::now() + Duration::from_secs(3);
    while !done.load(Ordering::Relaxed) {
        connection.flush()?;
        queue.dispatch_pending(state)?;
        if done.load(Ordering::Relaxed) {
            break;
        }
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let fd = read.connection_fd();
        let mut fds = [
            PollFd::new(&fd, PollFlags::IN),
            PollFd::new(&stop, PollFlags::IN),
        ];
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .ok_or("Color picker Wayland handshake timed out")?;
        if poll(&mut fds, Some(&Timespec::try_from(timeout)?))? == 0 {
            return Err("Color picker Wayland handshake timed out".into());
        }
        if !fds[1].revents().is_empty() {
            return Err("Color picker request cancelled".into());
        }
        read.read()?;
        queue.dispatch_pending(state)?;
    }
    Ok(())
}

struct OutputEntry {
    object: wl_output::WlOutput,
    name: Option<String>,
}

struct OverlayBuffer {
    buffer: wl_buffer::WlBuffer,
    _file: File,
}

impl Drop for OverlayBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

struct Overlay {
    output_name: String,
    surface: wl_surface::WlSurface,
    layer_surface: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    viewport: Option<wp_viewport::WpViewport>,
    buffer: Option<OverlayBuffer>,
    logical_size: (u32, u32),
    closed: bool,
}

#[derive(Default)]
struct PickerState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    cursor_shape_manager: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    cursor_shape_device: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    outputs: HashMap<u32, OutputEntry>,
    frames: HashMap<String, CapturedFrame>,
    overlays: HashMap<ObjectId, Overlay>,
    pointer_surface: Option<ObjectId>,
    pointer_pos: (f64, f64),
    outcome: Option<Option<(f64, f64, f64)>>,
}

impl PickerState {
    fn teardown(&mut self) {
        if let Some(device) = self.cursor_shape_device.take() {
            device.destroy();
        }
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        for (_, mut overlay) in self.overlays.drain() {
            overlay.layer_surface.destroy();
            if let Some(viewport) = overlay.viewport.take() {
                viewport.destroy();
            }
            overlay.buffer = None;
            overlay.surface.destroy();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for PickerState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    let manager: wp_cursor_shape_manager_v1::WpCursorShapeManagerV1 =
                        registry.bind(name, 1, qh, ());
                    if let Some(pointer) = &state.pointer
                        && state.cursor_shape_device.is_none()
                    {
                        state.cursor_shape_device = Some(manager.get_pointer(pointer, qh, ()));
                    }
                    state.cursor_shape_manager = Some(manager);
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "wl_output" if version >= 4 => {
                    let object = registry.bind(name, 4, qh, name);
                    state.outputs.insert(
                        name,
                        OutputEntry {
                            object,
                            name: None,
                        },
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for PickerState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name: output_name } = event
            && let Some(entry) = state.outputs.get_mut(name)
        {
            entry.name = Some(output_name);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for PickerState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                let pointer = seat.get_pointer(qh, ());
                if let Some(manager) = &state.cursor_shape_manager {
                    state.cursor_shape_device = Some(manager.get_pointer(&pointer, qh, ()));
                }
                state.pointer = Some(pointer);
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for PickerState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                state.pointer_surface = Some(surface.id());
                state.pointer_pos = (surface_x, surface_y);
                if let Some(device) = &state.cursor_shape_device {
                    device.set_shape(serial, wp_cursor_shape_device_v1::Shape::Crosshair);
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if state.pointer_surface.as_ref() == Some(&surface.id()) {
                    state.pointer_surface = None;
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_pos = (surface_x, surface_y);
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                if button == BTN_RIGHT {
                    state.outcome = Some(None);
                } else if button == BTN_LEFT
                    && let Some(surface_id) = &state.pointer_surface
                    && let Some(overlay) = state.overlays.get(surface_id)
                    && let Some(frame) = state.frames.get(&overlay.output_name)
                {
                    let (x, y) = state.pointer_pos;
                    state.outcome = Some(sample_argb8888_pixel(
                        frame.size,
                        &frame.pixels,
                        x,
                        y,
                        overlay.logical_size,
                    ));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for PickerState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key: KEY_ESC,
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
        {
            state.outcome = Some(None);
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ObjectId> for PickerState {
    fn event(
        state: &mut Self,
        layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        surface_id: &ObjectId,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer_surface.ack_configure(serial);
                let Some(shm) = state.shm.as_ref() else {
                    return;
                };
                let Some(overlay) = state.overlays.get_mut(surface_id) else {
                    return;
                };
                let Some(frame) = state.frames.get(&overlay.output_name) else {
                    return;
                };
                overlay.logical_size = (width, height);
                if overlay.buffer.is_none()
                    && let Ok(mut file) = rustix::fs::memfd_create(
                        c"afar-color-picker",
                        rustix::fs::MemfdFlags::CLOEXEC,
                    )
                    .map(File::from)
                    && file.write_all(&frame.pixels).is_ok()
                {
                    let pool = shm.create_pool(file.as_fd(), frame.pixels.len() as i32, qh, ());
                    let buffer = pool.create_buffer(
                        0,
                        frame.size.0 as i32,
                        frame.size.1 as i32,
                        (frame.size.0 * 4) as i32,
                        wl_shm::Format::Argb8888,
                        qh,
                        (),
                    );
                    pool.destroy();
                    overlay.surface.attach(Some(&buffer), 0, 0);
                    overlay.buffer = Some(OverlayBuffer {
                        buffer,
                        _file: file,
                    });
                }
                if let Some(viewport) = &overlay.viewport
                    && width > 0
                    && height > 0
                {
                    viewport.set_destination(width as i32, height as i32);
                }
                overlay
                    .surface
                    .damage_buffer(0, 0, frame.size.0 as i32, frame.size.1 as i32);
                overlay.surface.commit();
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(overlay) = state.overlays.get_mut(surface_id) {
                    overlay.closed = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for PickerState {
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

delegate_noop!(PickerState: ignore wl_compositor::WlCompositor);
delegate_noop!(PickerState: ignore wl_surface::WlSurface);
delegate_noop!(PickerState: ignore wl_shm::WlShm);
delegate_noop!(PickerState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(PickerState: ignore wl_buffer::WlBuffer);
delegate_noop!(PickerState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(PickerState: ignore wp_viewporter::WpViewporter);
delegate_noop!(PickerState: ignore wp_viewport::WpViewport);
delegate_noop!(PickerState: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(PickerState: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);
