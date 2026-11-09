use elara_core::backend::DeviceRenderer;
use smithay::{
    backend::{
        allocator::{
            Buffer as _, Fourcc,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBufferFlags},
        },
        renderer::{Bind, Color32F, Frame, Renderer},
    },
    reexports::gbm::Device,
    utils::{DeviceFd, Rectangle, Transform},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1 as params;
pub(super) use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1 as manager;

use super::*;

delegate_noop!(Probe: manager::ZwpLinuxDmabufV1);
delegate_noop!(Probe: params::ZwpLinuxBufferParamsV1);

// This connection and its exported buffer survive graphics-device retirement.
// A later import failure must not become a client protocol error or kill the
// compositor. Ordinary SHM clients exercise progress on a separate connection.
pub(super) struct Client {
    connection: Connection,
    queue: EventQueue<Probe>,
    state: Probe,
    surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    _top: xdg_toplevel::XdgToplevel,
    buffer: wl_buffer::WlBuffer,
    dma: Dmabuf,
}

impl Client {
    pub(super) fn new(socket: &std::path::Path, diagnostic: Option<std::path::PathBuf>) -> Self {
        let dma = allocate(std::path::Path::new("/dev/dri/card0"));
        let connection = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let mut state = Probe {
            diagnostic,
            ..Probe::default()
        };
        connection.display().get_registry(&qh, ());
        queue.roundtrip(&mut state).unwrap();
        let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg =
            state
                .xdg
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surface, &qh, surface.id().protocol_id());
        let top = xdg.get_toplevel(&qh, ());
        top.set_title("Persistent GPU buffer".into());
        surface.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.configured.contains(&surface.id().protocol_id())
        });
        let buffer = export(&state, &qh, &dma);
        surface.attach(Some(&buffer), 0, 0);
        let mut client = Self {
            connection,
            queue,
            state,
            surface,
            _xdg: xdg,
            _top: top,
            buffer,
            dma,
        };
        client.present(9500);
        client
    }

    fn present(&mut self, tag: u32) {
        self.state.presentation.as_ref().unwrap().feedback(
            &self.surface,
            &self.queue.handle(),
            tag,
        );
        self.surface.damage_buffer(0, 0, 64, 64);
        self.surface.commit();
        until(
            &self.connection,
            &mut self.queue,
            &mut self.state,
            |state| state.presented.contains_key(&tag),
        );
        assert!(
            self.state.presented[&tag]
                .3
                .contains(wp_presentation_feedback::Kind::HwCompletion)
        );
        println!("native session: persistent GPU buffer presented, tag={tag}");
    }

    pub(super) fn unavailable(&mut self, tag: u32) {
        self.state.expected_discard = Some(tag);
        let frames = self.state.frames;
        self.surface.frame(&self.queue.handle(), ());
        self.state.presentation.as_ref().unwrap().feedback(
            &self.surface,
            &self.queue.handle(),
            tag,
        );
        self.surface.damage_buffer(0, 0, 64, 64);
        self.surface.commit();
        until(
            &self.connection,
            &mut self.queue,
            &mut self.state,
            |state| state.discarded.contains(&tag) && state.frames > frames,
        );
        self.queue.roundtrip(&mut self.state).unwrap();
        assert!(!self.state.presented.contains_key(&tag));
        assert!(!self.state.presentation_outputs.contains_key(&tag));
        self.state.expected_discard = None;
        println!(
            "native session: unavailable GPU content was discarded and paced without disconnecting its client"
        );
    }

    pub(super) fn recover(&mut self, node: &std::path::Path, tag: u32) {
        until(
            &self.connection,
            &mut self.queue,
            &mut self.state,
            |state| state.focus == Some(self.surface.id().protocol_id()),
        );
        let dma = allocate(node);
        let buffer = export(&self.state, &self.queue.handle(), &dma);
        self.surface.attach(Some(&buffer), 0, 0);
        self.present(tag);
        self.buffer.destroy();
        self.buffer = buffer;
        self.dma = dma;
        println!(
            "native session: existing GPU client resumed with a fresh buffer from {}",
            node.display()
        );
    }
}

fn allocate(node: &std::path::Path) -> Dmabuf {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .unwrap();
    let mut device = DeviceRenderer::new(DeviceFd::from(std::os::fd::OwnedFd::from(
        file.try_clone().unwrap(),
    )))
    .unwrap();
    let renderer = device.renderer();
    let modifiers: Vec<_> = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .filter(|format| format.code == Fourcc::Argb8888)
        .map(|format| format.modifier)
        .collect();
    assert!(!modifiers.is_empty());
    let mut allocator = GbmAllocator::new(Device::new(file).unwrap(), GbmBufferFlags::RENDERING);
    let mut dma = allocator
        .create_buffer_with_flags(
            64,
            64,
            Fourcc::Argb8888,
            &modifiers,
            GbmBufferFlags::RENDERING,
        )
        .unwrap()
        .export()
        .unwrap();
    {
        let mut target = renderer.bind(&mut dma).unwrap();
        let mut frame = renderer
            .render(&mut target, (64, 64).into(), Transform::Normal)
            .unwrap();
        frame
            .clear(
                Color32F::new(0.8, 0.2, 0.5, 1.0),
                &[Rectangle::from_size((64, 64).into())],
            )
            .unwrap();
        frame.finish().unwrap().wait().unwrap();
    }
    drop(device);
    drop(allocator);
    dma
}

fn export(state: &Probe, qh: &QueueHandle<Probe>, dma: &Dmabuf) -> wl_buffer::WlBuffer {
    let params = state.dmabuf.as_ref().unwrap().create_params(qh, ());
    let modifier: u64 = dma.format().modifier.into();
    for (i, ((fd, offset), stride)) in dma
        .handles()
        .zip(dma.offsets())
        .zip(dma.strides())
        .enumerate()
    {
        params.add(
            fd,
            i as u32,
            offset,
            stride,
            (modifier >> 32) as u32,
            modifier as u32,
        );
    }
    let buffer = params.create_immed(
        64,
        64,
        dma.format().code as u32,
        params::Flags::empty(),
        qh,
        (),
    );
    params.destroy();
    buffer
}
