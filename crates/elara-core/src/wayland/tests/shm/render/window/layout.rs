use super::*;
use smithay::backend::input::InputTime;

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
    WindowPlacement {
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
        let first = placement(&server, &aid, 20, Some((5, 2)));
        let second = placement(&server, &target, 30, Some(size));
        assert_eq!(server.arrange_windows(|_| vec![first, second]), Err(error));
        client.sync(&mut server);
        assert_eq!(server.window(&aid).unwrap().location(), Some((0, 0).into()));
        assert_eq!(
            server.window(&bid).unwrap().location(),
            Some((10, 0).into())
        );
        assert_eq!(a.events.lock().unwrap().serials.len(), count);
    }
    let old_mapping = server.window(&bid).unwrap().mapping().unwrap();
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    client.sync(&mut server);
    b.map(&mut client, &mut server, &bb);
    server.place_window(&bid, (10, 0).into());
    let first = placement(&server, &aid, 20, Some((5, 2)));
    let stale = WindowPlacement {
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
