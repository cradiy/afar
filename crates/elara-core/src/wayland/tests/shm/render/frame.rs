use crate::composition::{OutputCompositor, OutputGeometry};
use smithay::{
    backend::renderer::element::RenderElementStates,
    reexports::wayland_server::protocol::wl_callback::WlCallback as ServerCallback,
    wayland::compositor::{Barrier, add_blocker},
};

use super::*;

mod snapshot;

type Events = Arc<Mutex<Vec<(u32, u32)>>>;

struct FrameRequest {
    sequence: u32,
    events: Events,
}

impl Dispatch<wl_callback::WlCallback, FrameRequest> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        request: &FrameRequest,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_callback::Event::Done { callback_data } = event else {
            panic!("unexpected callback event");
        };
        request
            .events
            .lock()
            .unwrap()
            .push((request.sequence, callback_data));
    }
}

impl TestClient {
    pub(super) fn request_frame(
        &self,
        surface: &wl_surface::WlSurface,
        sequence: u32,
        events: &Events,
    ) -> wl_callback::WlCallback {
        surface.frame(
            &self.queue.handle(),
            FrameRequest {
                sequence,
                events: events.clone(),
            },
        )
    }

    fn callback_id(&self, server: &WaylandServer, callback: &wl_callback::WlCallback) -> ObjectId {
        server
            .display
            .handle()
            .backend_handle()
            .object_for_protocol_id(
                self.id.clone(),
                ServerCallback::interface(),
                callback.id().protocol_id(),
            )
            .unwrap()
    }
}

fn output() -> OutputCompositor {
    OutputCompositor::new(OutputGeometry {
        size: (4, 1).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    })
}

fn visibility(
    server: &WaylandServer,
    id: &ObjectId,
    output: &mut OutputCompositor,
    renderer: &mut PixmanRenderer,
    image: &mut Image<'static, 'static>,
) -> (RenderElementStates, bool) {
    let elements = tree::tree(server, id, renderer);
    let mut target = renderer.bind(image).unwrap();
    let result = output
        .render(
            renderer,
            &mut target,
            1,
            &elements,
            Color32F::new(1.0, 1.0, 1.0, 1.0),
        )
        .unwrap();
    result.sync.wait().unwrap();
    (result.states, result.damage.is_some())
}

fn pace(
    server: &mut WaylandServer,
    root: &ObjectId,
    visibility: &RenderElementStates,
    time: Duration,
) -> usize {
    let callbacks = server.capture_frame_callbacks(root, visibility);
    server.send_frame_callbacks(callbacks, time)
}

fn buffer(client: &TestClient, width: i32) -> TestBuffer {
    let buffer = client.buffer(width, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![0xff123456; width as usize]);
    buffer
}

fn image(renderer: &mut PixmanRenderer) -> Image<'static, 'static> {
    renderer
        .create_buffer(Fourcc::Argb8888, (4, 1).into())
        .unwrap()
}

#[test]
fn frame_hints_wait_for_commit_and_backend_pacing_even_when_no_repaint_is_needed() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let surface = client.create_surface();
    buffer(&client, 1).attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);

    let first = client.request_frame(&surface, 1, &events);
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(10)),
        0
    );
    surface.commit();
    let second = client.request_frame(&surface, 2, &events);
    surface.commit();
    client.sync(&mut server);
    let first_id = client.callback_id(&server, &first);
    let second_id = client.callback_id(&server, &second);
    let (visible, repainted) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    client.sync(&mut server);
    assert!(!repainted);
    assert!(events.lock().unwrap().is_empty());

    let time = Duration::from_millis(u32::MAX as u64 + 7);
    assert_eq!(pace(&mut server, &id, &visible, time), 2);
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 6), (2, 6)]);
    let handle = server.display.handle().backend_handle();
    assert!(handle.object_info(first_id).is_err());
    assert!(handle.object_info(second_id).is_err());
    assert_eq!(pace(&mut server, &id, &visible, time), 0);
}

#[test]
fn synchronized_callbacks_wait_for_parent_and_never_include_uncommitted_requests() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    buffer(&client, 2).attach(&parent);
    buffer(&client, 1).attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);

    client.request_frame(&child, 1, &events);
    child.commit();
    client.request_frame(&child, 2, &events);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(1)),
        0
    );
    parent.commit();
    client.sync(&mut server);
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(2)),
        2
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2), (2, 2)]);

    client.request_frame(&child, 3, &events);
    parent.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(3)),
        0
    );
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(4)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2), (2, 2), (3, 4)]);

    client.request_frame(&child, 4, &events);
    child.commit();
    client.request_frame(&child, 5, &events);
    role.set_desync();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(5)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2), (2, 2), (3, 4), (4, 5)]);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(6)),
        1
    );
    client.sync(&mut server);
    assert_eq!(events.lock().unwrap().last(), Some(&(5, 6)));

    role.set_sync();
    client.sync(&mut server);
    let barrier = Barrier::new(false);
    add_blocker(&client.server_surface(&server, &child), barrier.clone());
    role.set_desync();
    client.sync(&mut server);
    client.request_frame(&child, 6, &events);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(7)),
        0
    );
    barrier.signal();
    let data = client.data.upgrade().unwrap();
    let dh = server.display.handle();
    data.downcast_ref::<ClientState>()
        .unwrap()
        .compositor
        .blocker_cleared(&mut server.state, &dh);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(8)),
        1
    );
    client.sync(&mut server);
    assert_eq!(events.lock().unwrap().last(), Some(&(6, 8)));
}

#[test]
fn leaving_inherited_sync_releases_desync_descendants_but_keeps_sync_children_cached() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let parent = client.create_surface();
    let child = client.create_surface();
    let desync = client.create_surface();
    let sync = client.create_surface();
    let child_role = client.subsurface(&child, &parent);
    let desync_role = client.subsurface(&desync, &child);
    let sync_role = client.subsurface(&sync, &child);
    desync_role.set_desync();
    sync_role.set_position(1, 0);
    for (surface, width) in [(&parent, 4), (&child, 3), (&desync, 1), (&sync, 1)] {
        buffer(&client, width).attach(surface);
    }
    desync.commit();
    sync.commit();
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    client.request_frame(&desync, 1, &events);
    desync.commit();
    client.request_frame(&sync, 2, &events);
    sync.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(1)),
        0
    );
    child_role.set_desync();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(2)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2)]);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(3)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(1, 2), (2, 3)]);
}

#[test]
fn occluded_offscreen_and_unmapped_surfaces_wait_until_visible_again() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let events = Events::default();
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let parent_buffer = buffer(&client, 2);
    let child_buffer = buffer(&client, 2);
    parent_buffer.attach(&parent);
    child_buffer.attach(&child);
    client.request_frame(&parent, 1, &events);
    client.request_frame(&child, 2, &events);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(1)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(2, 1)]);

    role.set_position(4, 0);
    client.request_frame(&child, 3, &events);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(2)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(2, 1), (1, 2)]);
    role.set_position(0, 0);
    parent.commit();
    client.sync(&mut server);
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(3)),
        1
    );
    client.sync(&mut server);

    client.request_frame(&child, 4, &events);
    child.commit();
    parent.attach(None, 0, 0);
    parent.commit();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(4)),
        0
    );
    let child_id = client.server_surface(&server, &child).id();
    assert_eq!(
        pace(&mut server, &child_id, &visible, Duration::from_millis(4)),
        0
    );
    parent_buffer.attach(&parent);
    parent.commit();
    client.sync(&mut server);
    let (visible, _) = visibility(&server, &id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &id, &visible, Duration::from_millis(5)),
        1
    );
    client.sync(&mut server);
    assert_eq!(&*events.lock().unwrap(), &[(2, 1), (1, 2), (3, 3), (4, 5)]);

    client.request_frame(&child, 5, &events);
    child.commit();
    parent.commit();
    parent.destroy();
    client.sync(&mut server);
    assert_eq!(
        pace(&mut server, &child_id, &visible, Duration::from_millis(6)),
        0
    );
}

#[test]
fn destroying_surfaces_discards_pending_current_and_cached_callbacks_without_done() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let events = Events::default();
    let surface = client.create_surface();
    let current = client.request_frame(&surface, 1, &events);
    surface.commit();
    let pending = client.request_frame(&surface, 2, &events);
    client.sync(&mut server);
    let held_surface = client.server_surface(&server, &surface);
    let ids = [
        client.callback_id(&server, &current),
        client.callback_id(&server, &pending),
    ];
    surface.destroy();
    client.sync(&mut server);
    let handle = server.display.handle().backend_handle();
    for id in ids {
        assert!(
            handle.object_info(id).is_err(),
            "destroyed surface retained a callback object"
        );
    }
    assert!(!held_surface.is_alive());

    let parent = client.create_surface();
    let child = client.create_surface();
    let _role = client.subsurface(&child, &parent);
    let first = client.request_frame(&child, 3, &events);
    child.commit();
    let second = client.request_frame(&child, 4, &events);
    child.commit();
    let pending = client.request_frame(&child, 5, &events);
    client.sync(&mut server);
    let ids = [&first, &second, &pending].map(|callback| client.callback_id(&server, callback));
    child.destroy();
    client.sync(&mut server);
    for id in ids {
        assert!(
            handle.object_info(id).is_err(),
            "destroyed synchronized child retained a callback object"
        );
    }
    assert!(events.lock().unwrap().is_empty());
}

#[test]
fn visibility_from_another_client_cannot_release_callbacks_with_colliding_protocol_ids() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer);
    let mut output = output();
    let first_events = Events::default();
    let second_events = Events::default();
    let first_surface = first.create_surface();
    let second_surface = second.create_surface();
    buffer(&first, 1).attach(&first_surface);
    buffer(&second, 1).attach(&second_surface);
    let first_callback = first.request_frame(&first_surface, 1, &first_events);
    let second_callback = second.request_frame(&second_surface, 2, &second_events);
    first_surface.commit();
    second_surface.commit();
    first.sync(&mut server);
    second.sync(&mut server);
    assert_eq!(
        first_callback.id().protocol_id(),
        second_callback.id().protocol_id()
    );
    let first_id = first.server_surface(&server, &first_surface).id();
    let second_id = second.server_surface(&server, &second_surface).id();
    let (visible, _) = visibility(&server, &first_id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &second_id, &visible, Duration::from_millis(1)),
        0
    );
    assert_eq!(
        pace(&mut server, &first_id, &visible, Duration::from_millis(1)),
        1
    );
    first.sync(&mut server);
    second.sync(&mut server);
    assert_eq!(&*first_events.lock().unwrap(), &[(1, 1)]);
    assert!(second_events.lock().unwrap().is_empty());
    let (visible, _) = visibility(&server, &second_id, &mut output, &mut renderer, &mut target);
    assert_eq!(
        pace(&mut server, &second_id, &visible, Duration::from_millis(2)),
        1
    );
    second.sync(&mut server);
    assert_eq!(&*second_events.lock().unwrap(), &[(2, 2)]);
}
