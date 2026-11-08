use smithay::backend::input::{ButtonState, InputTime};

use super::*;

fn app(client: &mut TestClient, server: &mut WaylandServer) -> (Native, WindowId, TestBuffer) {
    let native = Native::new(client);
    let buffer = client.buffer(4, 3, wl_shm::Format::Xrgb8888);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (10, 10).into());
    (native, id, buffer)
}

fn latest(native: &Native) -> (u32, (i32, i32), usize) {
    let events = native.events.lock().unwrap();
    (
        *events.serials.last().unwrap(),
        *events.sizes.last().unwrap(),
        events.serials.len(),
    )
}

fn content(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    size: (i32, i32),
) -> TestBuffer {
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(server);
    buffer
}

#[test]
fn relative_size_intents_coalesce_until_commit_and_recheck_committed_constraints() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, id, _buffer) = app(&mut client, &mut server);
    let child = client.create_surface();
    let sub = client.subsurface(&child, &native.surface);
    sub.set_desync();
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    let count = latest(&native).2;
    server.take_placement_update();
    assert!(server.resize_window(&id, (2, 0).into()));
    assert!(server.resize_window(&id, (2, 0).into()));
    assert!(server.resize_window(&id, (0, 2).into()));
    client.sync(&mut server);
    let (serial, size, events) = latest(&native);
    assert_eq!(size, (6, 3));
    assert_eq!(
        events,
        count + 1,
        "a slow client must retain one size configure and one latest intent"
    );
    assert!(server.window(&id).unwrap().is_resizing());
    native.xdg.ack_configure(serial);
    client.sync(&mut server);
    assert!(!server.take_placement_update());
    assert_eq!(
        latest(&native).2,
        events,
        "ack alone must not advance the geometry plan"
    );
    let child_buffer = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    child_buffer.attach(&child);
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        latest(&native).2,
        events,
        "an independent child commit cannot apply its parent's acknowledged resize"
    );
    assert!(!server.take_placement_update());
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 3).into()
    );
    native.top.set_max_size(7, 4);
    assert!(server.resize_window(&id, (1, 0).into()));
    let _chosen = content(&native, &mut client, &mut server, (5, 3));
    assert!(
        server.take_placement_update(),
        "committed owner resizing must wake placement policy"
    );
    let (final_serial, final_size, final_count) = latest(&native);
    assert_eq!(
        final_size,
        (7, 4),
        "queued intent must obey constraints committed with the previous resize"
    );
    assert_eq!(final_count, events + 1);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (5, 3).into()
    );
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 10).into())
    );
    native.xdg.ack_configure(final_serial);
    let _final = content(&native, &mut client, &mut server, final_size);
    assert!(!server.window(&id).unwrap().is_resizing());
    assert!(!server.resize_window(&id, (1, 1).into()));
    native.top.set_min_size(3, 2);
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.resize_window(&id, (-10, -10).into()));
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(size, (3, 2));
    native.xdg.ack_configure(serial);
    let _smaller = content(&native, &mut client, &mut server, (4, 3));
    assert!(server.resize_window(&id, (1, 0).into()));
    client.sync(&mut server);
    assert_eq!(
        latest(&native).1,
        (5, 3),
        "an idle operation must start from actual client geometry"
    );
}

#[test]
fn explicit_configuration_modes_pointer_interactions_and_unmap_retire_queued_size_intents() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            refresh_millihertz: 0,
            size: (32, 24).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (native, id, _buffer) = app(&mut client, &mut server);
    assert!(server.resize_window(&id, (2, 0).into()));
    assert!(server.resize_window(&id, (2, 0).into()));
    client.sync(&mut server);
    let first = latest(&native).0;
    let override_serial = server.configure_window(&id, (5, 3).into()).unwrap();
    client.sync(&mut server);
    let count = latest(&native).2;
    native.xdg.ack_configure(first);
    let _old = content(&native, &mut client, &mut server, (6, 3));
    assert_eq!(
        latest(&native).2,
        count,
        "a late commit cannot resurrect superseded relative intent"
    );
    native.xdg.ack_configure(override_serial.into());
    let _override = content(&native, &mut client, &mut server, (5, 3));
    assert!(server.resize_window(&id, (2, 0).into()));
    assert!(server.resize_window(&id, (2, 0).into()));
    native.top.set_maximized();
    client.sync(&mut server);
    assert!(!server.resize_window(&id, (1, 0).into()));
    let (serial, size, count) = latest(&native);
    native.xdg.ack_configure(serial);
    let _max = content(&native, &mut client, &mut server, size);
    assert!(!server.window(&id).unwrap().is_resizing());
    assert_eq!(latest(&native).2, count);
    assert!(!server.resize_window(&id, (1, 0).into()));
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    native.xdg.ack_configure(serial);
    let _restored = content(&native, &mut client, &mut server, size);

    assert!(server.resize_window(&id, (2, 0).into()));
    assert!(server.resize_window(&id, (2, 0).into()));
    let (_pointer, pointer_events) = pointer::bind(&mut client, &mut server);
    server.pointer_motion((11., 11.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    let serial = pointer_events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Button(_, _, serial) => Some(*serial),
            _ => None,
        })
        .unwrap();
    native.top.resize(
        client.probe.seat.as_ref().unwrap(),
        serial,
        xdg_toplevel::ResizeEdge::BottomRight,
    );
    client.sync(&mut server);
    assert!(!server.resize_window(&id, (1, 0).into()));
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert!(
        !server.resize_window(&id, (1, 0).into()),
        "a pointer release does not complete its final geometry"
    );
    let (serial, size, _) = latest(&native);
    native.xdg.ack_configure(serial);
    let _pointer_final = content(&native, &mut client, &mut server, size);
    assert!(!server.window(&id).unwrap().is_resizing());
    assert!(server.resize_window(&id, (2, 0).into()));
    assert!(server.resize_window(&id, (2, 0).into()));
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert!(!server.resize_window(&id, (1, 0).into()));
    native.map(&mut client, &mut server, &_buffer);
    server.place_window(&id, (10, 10).into());
    assert!(!server.window(&id).unwrap().is_resizing());
    assert!(server.resize_window(&id, (1, 0).into()));
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (5, 3));
    native.top.destroy();
    native.xdg.destroy();
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    let replacement = Native::on_surface(&client, native.surface.clone());
    replacement.map(&mut client, &mut server, &_buffer);
    let fresh_id = replacement.id(&server, &client);
    server.place_window(&fresh_id, (10, 10).into());
    assert!(!server.resize_window(&id, (1, 0).into()));
    assert!(!server.window(&fresh_id).unwrap().is_resizing());
}
