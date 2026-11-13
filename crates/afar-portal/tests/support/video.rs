use pipewire::{self as pw, properties::properties, spa};
use std::{
    cell::{Cell, RefCell},
    io::Cursor,
    os::fd::OwnedFd,
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};

struct Frame {
    size: (u32, u32),
    pixels: Vec<u8>,
}
#[derive(Default)]
struct State {
    size: Option<(u32, u32)>,
    latest: Option<Frame>,
    error: Option<String>,
}
pub struct Receiver {
    _registry_listener: pw::registry::Listener,
    _registry: pw::registry::RegistryRc,
    observer: pw::core::CoreRc,
    nodes: Rc<Cell<usize>>,
    _listener: pw::stream::StreamListener<Rc<RefCell<State>>>,
    stream: pw::stream::StreamRc,
    loop_: pw::loop_::LoopRc,
    state: Rc<RefCell<State>>,
}
impl Receiver {
    pub fn new(remote: OwnedFd, node: u32) -> Self {
        pw::init();
        let loop_ = pw::loop_::LoopRc::new(None).unwrap();
        let context = pw::context::ContextRc::new(&loop_, None).unwrap();
        let core = context.connect_fd_rc(remote, None).unwrap();
        // The private daemon has no session manager; observe and link its exact port IDs.
        let observer = context.connect_rc(None).unwrap();
        let registry = observer.get_registry_rc().unwrap();
        let ports = Rc::new(RefCell::new(Vec::new()));
        let nodes = Rc::new(Cell::new(0));
        let published = nodes.clone();
        let added = ports.clone();
        let removed = ports.clone();
        let registry_listener = registry
            .add_listener_local()
            .global(move |object| {
                if object.type_ == pw::types::ObjectType::Node
                    && object
                        .props
                        .as_ref()
                        .and_then(|props| props.get("node.name"))
                        == Some("afar-screencast")
                {
                    published.set(published.get() + 1);
                }
                if object.type_ == pw::types::ObjectType::Port
                    && let Some(props) = &object.props
                {
                    let owner: u32 = props.get("node.id").unwrap().parse().unwrap();
                    let direction = props.get("port.direction").unwrap().to_owned();
                    added.borrow_mut().push((object.id, owner, direction));
                }
            })
            .global_remove(move |id| removed.borrow_mut().retain(|(port, _, _)| *port != id))
            .register();
        let stream = pw::stream::StreamRc::new(
            core,
            "Afar portal test receiver",
            properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::NODE_NAME => "afar-portal-test-receiver",
            },
        )
        .unwrap();
        let state = Rc::new(RefCell::new(State::default()));
        let listener = stream
            .add_local_listener_with_user_data(state.clone())
            .state_changed(|_, state, _, new| {
                if let pw::stream::StreamState::Error(error) = new {
                    state.borrow_mut().error = Some(error);
                }
            })
            .param_changed(|_, state, id, param| {
                if id == spa::sys::SPA_PARAM_Format {
                    let mut state = state.borrow_mut();
                    state.size = param.map(|param| {
                        let mut info = spa::param::video::VideoInfoRaw::new();
                        info.parse(param).unwrap();
                        assert_eq!(info.format(), spa::param::video::VideoFormat::BGRA);
                        (info.size().width, info.size().height)
                    });
                }
            })
            .process(|stream, state| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let data = &mut buffer.datas_mut()[0];
                let offset = data.chunk().offset() as usize;
                let stride = data.chunk().stride() as usize;
                if data.chunk().size() == 0 {
                    return;
                }
                let mut state = state.borrow_mut();
                let size = state.size.unwrap();
                let bytes = data.data().unwrap();
                let mut pixels = Vec::with_capacity((size.0 * size.1 * 4) as usize);
                for row in 0..size.1 as usize {
                    let start = offset + row * stride;
                    pixels.extend_from_slice(&bytes[start..start + size.0 as usize * 4]);
                }
                state.latest = Some(Frame { size, pixels });
            })
            .register()
            .unwrap();
        let properties = [
            (
                spa::sys::SPA_FORMAT_mediaType,
                spa::sys::SPA_MEDIA_TYPE_video,
            ),
            (
                spa::sys::SPA_FORMAT_mediaSubtype,
                spa::sys::SPA_MEDIA_SUBTYPE_raw,
            ),
            (
                spa::sys::SPA_FORMAT_VIDEO_format,
                spa::param::video::VideoFormat::BGRA.as_raw(),
            ),
        ]
        .map(|(key, id)| spa::pod::Property {
            key,
            flags: spa::pod::PropertyFlags::empty(),
            value: spa::pod::Value::Id(spa::utils::Id(id)),
        })
        .to_vec();
        let params = spa::pod::serialize::PodSerializer::serialize(
            Cursor::new(Vec::new()),
            &spa::pod::Value::Object(spa::pod::Object {
                type_: spa::sys::SPA_TYPE_OBJECT_Format,
                id: spa::sys::SPA_PARAM_EnumFormat,
                properties,
            }),
        )
        .unwrap()
        .0
        .into_inner();
        stream
            .connect(
                spa::utils::Direction::Input,
                Some(node),
                pw::stream::StreamFlags::MAP_BUFFERS,
                &mut [spa::pod::Pod::from_bytes(&params).unwrap()],
            )
            .unwrap();
        let receiver = Self {
            _registry_listener: registry_listener,
            _registry: registry,
            observer,
            nodes,
            _listener: listener,
            stream,
            loop_,
            state,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            receiver.dispatch();
            let ports = ports.borrow();
            let output = ports
                .iter()
                .find(|(_, owner, direction)| *owner == node && direction == "out");
            let input = ports.iter().find(|(_, owner, direction)| {
                *owner == receiver.stream.node_id() && direction == "in"
            });
            if let (Some((output, _, _)), Some((input, _, _))) = (output, input) {
                assert!(
                    Command::new("pw-link")
                        .args([output.to_string(), input.to_string()])
                        .status()
                        .unwrap()
                        .success()
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "receiver ports did not appear: target={node}, receiver={}, ports={ports:?}",
                receiver.stream.node_id()
            );
        }
        receiver
    }
    pub fn published_nodes(&self) -> usize {
        let pending = self.observer.sync(0).unwrap();
        let done = Rc::new(Cell::new(false));
        let reply = done.clone();
        let _listener = self
            .observer
            .add_listener_local()
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    reply.set(true);
                }
            })
            .register();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !done.get() {
            self.dispatch();
            assert!(
                Instant::now() < deadline,
                "PipeWire registry sync timed out"
            );
        }
        self.nodes.get()
    }
    fn dispatch(&self) {
        assert!(
            self.loop_
                .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)))
                >= 0
        );
        assert!(
            self.state.borrow().error.is_none(),
            "PipeWire receiver: {:?}",
            self.state.borrow().error
        );
    }
    pub fn expect(&self, size: (u32, u32), pixels: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.dispatch();
            if let Some(frame) = self.state.borrow_mut().latest.take()
                && frame.size == size
                && frame.pixels == pixels
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no matching video frame at {size:?}"
            );
        }
    }
}
