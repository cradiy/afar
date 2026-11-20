use smithay::{
    backend::input::{ButtonState, InputTime},
    reexports::calloop::{Dispatcher, EventLoop, PostAction},
};

use super::*;
use wayland_client::protocol::wl_pointer;

struct Owner {
    loop_: EventLoop<'static, Vec<WaylandEvent>>,
    source: Dispatcher<'static, WaylandSource, Vec<WaylandEvent>>,
    events: Vec<WaylandEvent>,
}
impl Owner {
    fn new(server: WaylandServer) -> Self {
        let loop_ = EventLoop::try_new().unwrap();
        let source = Dispatcher::new(
            WaylandSource::new(server).unwrap(),
            |event, _, events: &mut Vec<WaylandEvent>| {
                events.push(event);
                Ok(PostAction::Continue)
            },
        );
        loop_.handle().register_dispatcher(source.clone()).unwrap();
        Self {
            loop_,
            source,
            events: Vec::new(),
        }
    }
    fn sync(&mut self, client: &mut TestClient) -> Vec<WaylandEvent> {
        client.sync_with(|| {
            self.loop_
                .dispatch(Duration::from_millis(20), &mut self.events)
                .unwrap()
        });
        self.take()
    }
    fn take(&mut self) -> Vec<WaylandEvent> {
        self.loop_
            .dispatch(Duration::ZERO, &mut self.events)
            .unwrap();
        std::mem::take(&mut self.events)
    }
}

#[test]
fn placement_work_excludes_pixel_cursor_and_motion_updates_but_includes_window_lifecycle() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (100, 80).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let buffer = client.buffer(10, 8, wl_shm::Format::Xrgb8888);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    server.set_keyboard_focus(Some(&id));
    let (pointer, pointers) = pointer::bind(&mut client, &mut server);
    let mut owner = Owner::new(server);
    assert_eq!(
        owner
            .take()
            .iter()
            .filter(|event| event.placement_update)
            .count(),
        1,
        "mapping and output changes coalesce into one owner placement pass"
    );

    native.surface.damage_buffer(0, 0, 10, 8);
    native
        .surface
        .frame(&client.queue.handle(), Arc::new(AtomicBool::new(false)));
    native.surface.commit();
    let redraw = owner.sync(&mut client);
    assert!(redraw.iter().any(|event| event.output_update));
    assert!(redraw.iter().all(|event| !event.placement_update));
    owner
        .source
        .as_source_mut()
        .server_mut()
        .pointer_motion((11., 11.).into(), InputTime::now());
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .all(|event| !event.placement_update)
    );
    let serial = pointer::take(&pointers)
        .into_iter()
        .find_map(|event| {
            if let pointer::Event::Enter(_, _, _, serial) = event {
                Some(serial)
            } else {
                None
            }
        })
        .unwrap();
    let cursor = client.create_surface();
    let image = client.buffer(2, 2, wl_shm::Format::Argb8888);
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    image.attach(&cursor);
    cursor.commit();
    let cursor = owner.sync(&mut client);
    assert!(cursor.iter().any(|event| event.output_update));
    assert!(cursor.iter().all(|event| !event.placement_update));
    owner
        .source
        .as_source_mut()
        .server_mut()
        .pointer_motion((12., 12.).into(), InputTime::now());
    let motion = owner.sync(&mut client);
    assert!(motion.iter().any(|event| event.output_update));
    assert!(motion.iter().all(|event| !event.placement_update));

    native.surface.attach(None, 0, 0);
    native.surface.commit();
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .any(|event| event.placement_update)
    );
    native.top.destroy();
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .any(|event| event.placement_update)
    );
    assert!(
        owner.take().is_empty(),
        "consumed placement work must not keep an idle loop awake"
    );
}

#[test]
fn placement_work_survives_render_consumption_and_tracks_completed_client_geometry() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (100, 80).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let buffer = client.buffer(10, 8, wl_shm::Format::Xrgb8888);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 10).into());
    server.set_keyboard_focus(Some(&id));
    let (_pointer, pointers) = pointer::bind(&mut client, &mut server);
    let mut owner = Owner::new(server);
    owner.take();
    {
        let mut source = owner.source.as_source_mut();
        let server = source.server_mut();
        server.set_keyboard_focus(None);
        assert!(server.take_output_update());
    }
    let focus = owner.take();
    assert_eq!(focus.len(), 1);
    assert!(focus[0].placement_update && !focus[0].output_update && focus[0].requests == 0);
    assert!(owner.take().is_empty());
    {
        let mut source = owner.source.as_source_mut();
        let server = source.server_mut();
        server.set_keyboard_focus(Some(&id));
        server.pointer_motion((11., 11.).into(), InputTime::now());
        server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    }
    owner.sync(&mut client);
    let serial = pointer::take(&pointers)
        .into_iter()
        .find_map(|event| {
            if let pointer::Event::Button(_, wl_pointer::ButtonState::Pressed, serial) = event {
                Some(serial)
            } else {
                None
            }
        })
        .unwrap();
    native.top.resize(
        client.probe.seat.as_ref().unwrap(),
        serial,
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .all(|event| !event.placement_update)
    );
    owner.source.as_source_mut().server_mut().pointer_button(
        0x110,
        ButtonState::Released,
        InputTime::now(),
    );
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .any(|event| event.placement_update)
    );
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    buffer.attach(&native.surface);
    native.surface.commit();
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .any(|event| event.placement_update),
        "the final resize commit must wake deferred placement after the grab ended"
    );
    native.surface.commit();
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .all(|event| !event.placement_update)
    );

    native.top.set_maximized();
    owner.sync(&mut client);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    let maximized = client.buffer(100, 80, wl_shm::Format::Xrgb8888);
    maximized.attach(&native.surface);
    native.surface.commit();
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .any(|event| event.placement_update)
    );
    native.top.unset_maximized();
    owner.sync(&mut client);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    buffer.attach(&native.surface);
    native.surface.commit();
    assert!(
        owner
            .sync(&mut client)
            .iter()
            .any(|event| event.placement_update),
        "a floating restore must revisit placement even if mapping did not change"
    );
    let identity = owner
        .source
        .as_source_ref()
        .server()
        .output_identity()
        .unwrap();
    owner.source.as_source_mut().server_mut().configure_output(
        &identity,
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (120, 90).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    assert!(
        owner
            .take()
            .iter()
            .any(|event| event.placement_update && event.requests == 0)
    );
    assert!(owner.take().is_empty());
}
