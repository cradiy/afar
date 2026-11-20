use super::*;
use smithay::backend::input::InputTime;

mod outputs;

fn app(
    client: &mut TestClient,
    server: &mut WaylandServer,
    x: i32,
) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let buffer = pixels(client, 3);
    native.map(client, server, &buffer);
    let id = native.id(server, client);
    server.place_window(&id, (x, 0).into());
    (native, buffer, id)
}

fn placement(
    server: &WaylandServer,
    id: &WindowId,
    x: i32,
    size: Option<(i32, i32)>,
) -> WindowPlacement {
    WindowPlacement::Floating {
        target: server.window(id).unwrap().mapping().unwrap(),
        location: (x, 0).into(),
        size: size.map(Into::into),
    }
}

#[test]
fn a_later_invalid_target_rejects_every_placement_and_configure_in_the_batch() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (100, 100).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (a, _ab, aid) = app(&mut client, &mut server, 0);
    let (b, bb, bid) = app(&mut client, &mut server, 10);
    b.top.set_min_size(3, 1);
    b.top.set_max_size(3, 1);
    b.surface.commit();
    client.sync(&mut server);
    let count = a.events.lock().unwrap().serials.len();
    for (target, size, error) in [
        (bid.clone(), (4, 1), LayoutError::ConstraintConflict),
        (bid.clone(), (0, 1), LayoutError::InvalidSize),
        (aid.clone(), (3, 1), LayoutError::DuplicateWindow),
    ] {
        let first = WindowPlacement::Tiled {
            target: server.window(&aid).unwrap().mapping().unwrap(),
            geometry: Rectangle::new((20, 0).into(), (5, 2).into()),
        };
        let second = placement(&server, &target, 30, Some(size));
        assert_eq!(server.arrange_windows(|_| vec![first, second]), Err(error));
        client.sync(&mut server);
        assert_eq!(server.window(&aid).unwrap().location(), Some((0, 0).into()));
        assert_eq!(
            server.window(&bid).unwrap().location(),
            Some((10, 0).into())
        );
        assert_eq!(a.events.lock().unwrap().serials.len(), count);
        assert!(server.window(&aid).unwrap().tiled_geometry().is_none());
    }
    let old_mapping = server.window(&bid).unwrap().mapping().unwrap();
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    client.sync(&mut server);
    b.map(&mut client, &mut server, &bb);
    server.place_window(&bid, (10, 0).into());
    let first = placement(&server, &aid, 20, Some((5, 2)));
    let stale = WindowPlacement::Floating {
        target: old_mapping,
        location: (30, 0).into(),
        size: None,
    };
    assert_eq!(
        server.arrange_windows(|_| vec![first, stale]),
        Err(LayoutError::Operation(OperationError::StaleTarget))
    );
    client.sync(&mut server);
    assert_eq!(server.window(&aid).unwrap().location(), Some((0, 0).into()));
    assert_eq!(
        server.window(&bid).unwrap().location(),
        Some((10, 0).into())
    );
    assert_eq!(a.events.lock().unwrap().serials.len(), count);
}

#[test]
fn pointer_delivery_observes_only_the_resulting_arrangement() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (100, 100).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (_covered, _cb, cid) = app(&mut client, &mut server, 0);
    let (a, _ab, aid) = app(&mut client, &mut server, 0);
    let (b, _bb, bid) = app(&mut client, &mut server, 4);
    let (_pointer, events) = pointer::bind(&mut client, &mut server);
    server.pointer_motion((1., 0.5).into(), InputTime::now());
    client.sync(&mut server);
    pointer::take(&events);
    let first = placement(&server, &aid, 10, None);
    let second = placement(&server, &bid, 0, None);
    assert_eq!(
        server.arrange_windows(|_| vec![first, second]),
        Ok(OperationOutcome::Applied)
    );
    client.sync(&mut server);
    let observed = pointer::take(&events);
    let mut transitions = observed
        .iter()
        .filter(|event| matches!(event, pointer::Event::Enter(..) | pointer::Event::Leave(..)));
    assert!(
        matches!(transitions.next(), Some(pointer::Event::Leave(id)) if *id == a.surface.id().protocol_id()),
        "{observed:?}"
    );
    assert!(
        matches!(transitions.next(), Some(pointer::Event::Enter(id, 1., 0.5, _)) if *id == b.surface.id().protocol_id()),
        "{observed:?}"
    );
    assert!(
        transitions.next().is_none(),
        "intermediate pointer target: {observed:?}"
    );
    assert_eq!(server.window_under((1., 0.5).into()).unwrap().window, bid);
    assert_eq!(server.window(&cid).unwrap().location(), Some((0, 0).into()));
}

#[test]
fn busy_targets_reject_the_batch_without_cancelling_user_input_and_unrelated_sizes_coalesce() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (100, 100).into(),
            scale: 1.,
            location: (0, 0).into(),
        },
    );
    let mut client = TestClient::connect(&mut server);
    let (a, _ab, aid) = app(&mut client, &mut server, 0);
    let (_b, _bb, bid) = app(&mut client, &mut server, 10);
    server.set_keyboard_focus(Some(&bid));
    assert!(server.begin_keyboard_window_interaction(&bid, KeyboardWindowOperation::Move));
    let first = placement(&server, &aid, 20, Some((5, 2)));
    let second = placement(&server, &bid, 30, None);
    let count = a.events.lock().unwrap().serials.len();
    assert_eq!(
        server.arrange_windows(|_| vec![first, second]),
        Err(LayoutError::Operation(OperationError::Busy))
    );
    client.sync(&mut server);
    assert_eq!(server.window(&aid).unwrap().location(), Some((0, 0).into()));
    assert_eq!(a.events.lock().unwrap().serials.len(), count);
    let first = placement(&server, &aid, 20, Some((5, 2)));
    assert_eq!(
        server.arrange_windows(|_| vec![first]),
        Ok(OperationOutcome::Accepted)
    );
    let latest = placement(&server, &aid, 20, Some((7, 2)));
    assert_eq!(
        server.arrange_windows(|_| vec![latest]),
        Ok(OperationOutcome::Accepted)
    );
    client.sync(&mut server);
    assert_eq!(server.keyboard_window_interaction().unwrap().0, &bid);
    let serial = {
        let events = a.events.lock().unwrap();
        assert_eq!(events.serials.len(), count + 1);
        assert_eq!(events.sizes.last(), Some(&(5, 2)));
        *events.serials.last().unwrap()
    };
    a.xdg.ack_configure(serial);
    let buffer = client.buffer(5, 2, wl_shm::Format::Xrgb8888);
    buffer.attach(&a.surface);
    a.surface.commit();
    client.sync(&mut server);
    assert_eq!(a.events.lock().unwrap().sizes.last(), Some(&(7, 2)));
    assert_eq!(
        server.window(&aid).unwrap().geometry().unwrap().size,
        (5, 2).into()
    );
    assert_eq!(server.keyboard_window_interaction().unwrap().0, &bid);
}

fn tile(server: &mut WaylandServer, id: &WindowId, rect: (i32, i32, i32, i32)) {
    let target = server.window(id).unwrap().mapping().unwrap();
    assert_eq!(
        server.arrange_windows(|_| vec![WindowPlacement::Tiled {
            target,
            geometry: Rectangle::new((rect.0, rect.1).into(), (rect.2, rect.3).into()),
        }]),
        Ok(OperationOutcome::Accepted)
    );
}

fn commit_size(
    client: &mut TestClient,
    server: &mut WaylandServer,
    native: &Native,
    serial: u32,
    size: (i32, i32),
) -> TestBuffer {
    native.xdg.ack_configure(serial);
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(server);
    buffer
}

#[test]
fn tiled_reflows_and_floating_restore_coalesce_without_overwriting_the_saved_geometry() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (100, 100), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = app(&mut client, &mut server, 10);
    let saved = Rectangle::new((10, 0).into(), (3, 1).into());
    tile(&mut server, &id, (0, 0, 8, 6));
    client.sync(&mut server);
    let (serial, size, states) = mode::latest(&native);
    assert_eq!(size, (8, 6));
    assert!(states.contains(&(xdg_toplevel::State::TiledLeft as u32)));
    assert!(states.contains(&(xdg_toplevel::State::TiledBottom as u32)));
    let count = native.events.lock().unwrap().serials.len();
    tile(&mut server, &id, (4, 5, 10, 7));
    assert_eq!(server.window(&id).unwrap().floating_geometry(), Some(saved));
    assert_eq!(
        server.execute_window_operation(&id, WindowOperation::Move((20, 20).into())),
        Err(OperationError::Unsupported)
    );
    assert!(!server.resize_window(&id, (1, 1).into()));
    assert!(!server.begin_keyboard_window_interaction(&id, KeyboardWindowOperation::Move));
    assert!(server.configure_window(&id, (20, 20).into()).is_none());
    let target = server.window(&id).unwrap().mapping().unwrap();
    assert_eq!(
        server.arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }]),
        Ok(OperationOutcome::Accepted)
    );
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count);
    assert_eq!(server.window(&id).unwrap().location(), Some(saved.loc));
    assert!(server.window(&id).unwrap().tiled_geometry().is_none());
    let _old_tile = commit_size(&mut client, &mut server, &native, serial, size);
    let (serial, size, states) = mode::latest(&native);
    assert_eq!(
        size,
        (3, 1),
        "the late tile buffer must not replace floating restore intent"
    );
    assert!(!states.contains(&(xdg_toplevel::State::TiledLeft as u32)));
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 1);
    let _restored = commit_size(&mut client, &mut server, &native, serial, size);
    assert_eq!(server.window(&id).unwrap().floating_geometry(), Some(saved));
    assert!(!server.window(&id).unwrap().is_resizing());
    assert_eq!(
        server.execute_window_operation(&id, WindowOperation::Move((20, 20).into())),
        Ok(OperationOutcome::Applied)
    );
}

#[test]
fn tile_slots_survive_modes_and_pending_normal_buffers_cannot_change_mode_restore_intent() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (100, 100), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (native, _buffer, id) = app(&mut client, &mut server, 10);
    let saved = Rectangle::new((10, 0).into(), (3, 1).into());
    let slot = Rectangle::new((4, 5).into(), (8, 6).into());
    tile(&mut server, &id, (4, 5, 8, 6));
    client.sync(&mut server);
    let (tile_serial, tile_size, _) = mode::latest(&native);
    native.top.set_maximized();
    client.sync(&mut server);
    let (max_serial, max_size, states) = mode::latest(&native);
    assert!(!states.contains(&(xdg_toplevel::State::TiledLeft as u32)));
    let _late = commit_size(&mut client, &mut server, &native, tile_serial, tile_size);
    let _max = commit_size(&mut client, &mut server, &native, max_serial, max_size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(server.window(&id).unwrap().tiled_geometry(), Some(slot));
    assert_eq!(server.window(&id).unwrap().floating_geometry(), Some(saved));
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, states) = mode::latest(&native);
    assert_eq!(size, (8, 6));
    assert!(states.contains(&(xdg_toplevel::State::TiledLeft as u32)));
    let _tile_again = commit_size(&mut client, &mut server, &native, serial, size);
    assert_eq!(server.window(&id).unwrap().location(), Some(slot.loc));
    let target = server.window(&id).unwrap().mapping().unwrap();
    assert_eq!(
        server.arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }]),
        Ok(OperationOutcome::Accepted)
    );
    client.sync(&mut server);
    let (float_serial, float_size, _) = mode::latest(&native);
    native.top.set_maximized();
    client.sync(&mut server);
    let (max_serial, max_size, _) = mode::latest(&native);
    let _late_float = commit_size(&mut client, &mut server, &native, float_serial, float_size);
    let _max_again = commit_size(&mut client, &mut server, &native, max_serial, max_size);
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = mode::latest(&native);
    assert_eq!(size, (3, 1));
    let _restored = commit_size(&mut client, &mut server, &native, serial, size);
    assert_eq!(server.window(&id).unwrap().floating_geometry(), Some(saved));
}

#[test]
fn hint_only_arrangements_and_remapping_do_not_retain_a_previous_tile_lifetime() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (native, buffer, id) = app(&mut client, &mut server, 10);
    tile(&mut server, &id, (10, 0, 3, 1));
    client.sync(&mut server);
    let (serial, size, states) = mode::latest(&native);
    assert!(states.contains(&(xdg_toplevel::State::TiledRight as u32)));
    let _tile = commit_size(&mut client, &mut server, &native, serial, size);
    let old = server.window(&id).unwrap().mapping().unwrap();
    let target = old.clone();
    assert_eq!(
        server.arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }]),
        Ok(OperationOutcome::Accepted)
    );
    client.sync(&mut server);
    let (serial, size, states) = mode::latest(&native);
    assert!(!states.contains(&(xdg_toplevel::State::TiledRight as u32)));
    let _float = commit_size(&mut client, &mut server, &native, serial, size);
    tile(&mut server, &id, (20, 20, 8, 6));
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    native.map(&mut client, &mut server, &buffer);
    assert!(server.place_window(&id, (30, 30).into()));
    assert_eq!(
        server.arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target: old }]),
        Err(LayoutError::Operation(OperationError::StaleTarget))
    );
    assert!(server.window(&id).unwrap().tiled_geometry().is_none());
    assert_eq!(
        server.window(&id).unwrap().floating_geometry(),
        Some(Rectangle::new((30, 30).into(), (3, 1).into()))
    );
    client.sync(&mut server);
    let (_, _, states) = mode::latest(&native);
    assert!(!states.contains(&(xdg_toplevel::State::TiledRight as u32)));
}
