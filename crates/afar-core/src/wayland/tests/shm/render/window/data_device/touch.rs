use super::super::touch as input;
use super::*;
use smithay::backend::input::InputTime;
use wl_data_device_manager::DndAction as Action;

fn touch_press(
    app: &mut App,
    server: &mut WaylandServer,
) -> (wayland_client::protocol::wl_touch::WlTouch, input::Log, u32) {
    let (touch, log) = input::bind(&mut app.client, server);
    input::down(server, 0, 0.5, 0.5);
    server.state.touch_frame();
    app.client.sync(server);
    let serial = input::take(&log)
        .into_iter()
        .find_map(|event| match event {
            input::Event::Down(_, 0, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    (touch, log, serial)
}
pub(super) fn touch_motion(server: &mut WaylandServer, slot: u32, point: (f64, f64)) {
    server
        .state
        .touch_motion(Some(slot).into(), point.into(), InputTime::now());
    server.state.touch_frame();
}
pub(super) fn start_touch(
    app: &mut App,
    server: &mut WaylandServer,
    source: Option<&wl_data_source::WlDataSource>,
    icon: Option<&wl_surface::WlSurface>,
) -> (wayland_client::protocol::wl_touch::WlTouch, input::Log) {
    let (touch, log, serial) = touch_press(app, server);
    app.device
        .start_drag(source, &app.native.surface, icon, serial);
    app.client.sync(server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(input::take(&log), [input::Event::Cancel]);
    (touch, log)
}

#[test]
fn a_stationary_touch_drag_retargets_after_target_loss_and_drops_with_the_original_contact() {
    for reason in 0..3 {
        let mut server = server();
        server.state.set_touch_available(true);
        let mut a = App::new(&mut server, (0, 0));
        let mut c = App::new(&mut server, (12, 0));
        let mut b = App::new(&mut server, (12, 0));
        a.focus(&mut server);
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        let (_touch, _) = start_touch(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (40., 20.));
        touch_motion(&mut server, 0, (12.5, 0.5));
        b.client.sync(&mut server);
        let (serial, old) = dropped_offer(&b);
        old.accept(serial, Some("text/plain".into()));
        old.set_actions(Action::Copy, Action::Copy);
        b.client.sync(&mut server);
        match reason {
            0 => {
                b.native.surface.attach(None, 0, 0);
                b.native.surface.commit();
                b.client.sync(&mut server);
            }
            1 => {
                b.native.destroy();
                b.client.sync(&mut server);
            }
            _ => b.client.disconnect(&mut server),
        }
        c.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(server.state.data_device.drag.is_some());
        assert_eq!(log.lock().unwrap().cancelled, 0);
        let (serial, offer) = dropped_offer(&c);
        offer.accept(serial, Some("text/plain".into()));
        offer.set_actions(Action::Copy, Action::Copy);
        c.client.sync(&mut server);
        input::up(&mut server, 0);
        server.state.touch_frame();
        c.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(server.state.data_device.drag.is_none());
        assert_eq!(c.log.lock().unwrap().drops, 1);
        assert_eq!(b.log.lock().unwrap().drops, 0);
        let mut reader = receive(&offer, "text/plain");
        c.client.sync(&mut server);
        a.client.sync(&mut server);
        let (_, fd) = log.lock().unwrap().sends.pop().unwrap();
        File::from(fd).write_all(b"retargeted touch drag").unwrap();
        let mut payload = Vec::new();
        reader.read_to_end(&mut payload).unwrap();
        assert_eq!(payload, b"retargeted touch drag");
        offer.finish();
        c.client.sync(&mut server);
        a.client.sync(&mut server);
        let source = log.lock().unwrap();
        assert_eq!(
            (source.dropped, source.finished, source.cancelled),
            (1, 1, 0)
        );
        assert_eq!(server.cursor_position(), Some((40., 20.).into()));
        assert_eq!(server.keyboard_focus(), Some(&a.id));
    }
}

#[test]
fn touch_drop_transfers_data_after_its_own_release_without_borrowing_mouse_or_other_fingers() {
    let mut server = server();
    server.state.set_touch_available(true);
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    b.focus(&mut server);
    press(&mut b, &mut server, (12.5, 0.5));
    let (source, source_log) = a.source(&["text/plain"]);
    source.set_actions(Action::Copy);
    let (_touch, touches) = start_touch(&mut a, &mut server, Some(&source), None);
    motion(&mut server, (30., 10.));
    b.client.sync(&mut server);
    assert!(
        b.log.lock().unwrap().entered.is_none(),
        "mouse motion must not steer a touch drag"
    );
    touch_motion(&mut server, 0, (13.25, 0.5));
    b.client.sync(&mut server);
    let (serial, offer) = dropped_offer(&b);
    assert_eq!(
        b.log
            .lock()
            .unwrap()
            .entered
            .as_ref()
            .map(|(_, x, y, _, _)| (*x, *y)),
        Some((1.25, 0.5))
    );
    offer.accept(serial, Some("text/plain".into()));
    offer.set_actions(Action::Copy, Action::Copy);
    b.client.sync(&mut server);
    input::down(&mut server, 1, 50., 30.);
    touch_motion(&mut server, 1, (1., 1.));
    input::up(&mut server, 1);
    release(&mut server);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(b.log.lock().unwrap().drops, 0);
    assert_eq!(server.keyboard_focus(), Some(&b.id));
    input::down(&mut server, 2, 50., 30.);
    input::up(&mut server, 0);
    server.state.touch_frame();
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(b.log.lock().unwrap().drops, 1);
    assert!(
        !server.touch_grabbed(),
        "consumed contacts must not retain drag authority"
    );
    assert!(server.resize_window(&b.id, (1, 0).into()));
    input::up(&mut server, 2);
    server.state.touch_frame();
    let mut reader = receive(&offer, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let (_, fd) = source_log.lock().unwrap().sends.pop().unwrap();
    File::from(fd).write_all(b"touch payload").unwrap();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"touch payload");
    offer.finish();
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert_eq!(source_log.lock().unwrap().finished, 1);
    assert_eq!(source_log.lock().unwrap().cancelled, 0);
    assert!(input::take(&touches).is_empty());
    assert_eq!(server.cursor_position(), Some((30., 10.).into()));
}

#[test]
fn touch_drag_icons_follow_the_finger_offset_and_completed_scene_visibility() {
    let mut server = server();
    server.state.set_touch_available(true);
    let mut app = App::new(&mut server, (0, 0));
    let icon = app.client.create_surface();
    let image = app.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff99; 4]);
    let (_touch, _) = start_touch(&mut app, &mut server, None, Some(&icon));
    let done = Arc::new(AtomicBool::new(false));
    icon.frame(&app.client.queue.handle(), done.clone());
    icon.offset(1, -1);
    image.attach(&icon);
    icon.commit();
    app.client.sync(&mut server);
    touch_motion(&mut server, 0, (13., 2.));
    motion(&mut server, (25., 20.));
    let mut canvas = scene::Canvas::new((32, 8), (0, 0), 1.0);
    let actual = canvas.draw_frame(&mut server);
    app.client.sync(&mut server);
    assert_eq!(actual[32 + 14], 0xff00ff99);
    assert_eq!(actual[64 + 15], 0xff00ff99);
    assert!(done.load(Ordering::Relaxed));
    input::up(&mut server, 0);
    server.state.touch_frame();
    app.client.sync(&mut server);
    let (actual, changed) = canvas.draw(&server);
    assert!(changed);
    assert_ne!(actual[32 + 14], 0xff00ff99);
}

#[test]
fn stale_touch_origins_and_released_initiating_contacts_cannot_authorize_drag() {
    let mut server = server();
    server.state.set_touch_available(true);
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let (_touch, _log, serial) = touch_press(&mut a, &mut server);
    b.device.start_drag(None, &b.native.surface, None, serial);
    b.client.sync(&mut server);
    let sibling = Native::new(&a.client);
    let image = pixels(&a.client, 2);
    sibling.map(&mut a.client, &mut server, &image);
    let id = sibling.id(&server, &a.client);
    server.place_window(&id, (30, 0).into());
    a.device.start_drag(None, &sibling.surface, None, serial);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    input::down(&mut server, 1, 1., 1.);
    input::up(&mut server, 0);
    a.device.start_drag(None, &a.native.surface, None, serial);
    a.client.sync(&mut server);
    assert!(
        server.state.data_device.drag.is_none(),
        "a remaining finger cannot revive a released initiating serial"
    );
}

#[test]
fn touch_drag_cancellation_retires_offers_without_releasing_an_unrelated_mouse_grab() {
    for reason in [0, 3, 4, 5, 6, 7, 8, 9] {
        let mut server = server();
        server.state.set_touch_available(true);
        if reason == 8 {
            server.enable_session_lock();
        }
        let mut a = App::new(&mut server, (0, 0));
        let mut b = App::new(&mut server, (12, 0));
        let mut mouse = App::new(&mut server, (40, 0));
        mouse.focus(&mut server);
        press(&mut mouse, &mut server, (40.5, 0.5));
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        let (_touch, touches) = start_touch(&mut a, &mut server, Some(&source), None);
        touch_motion(&mut server, 0, (12.5, 0.5));
        b.client.sync(&mut server);
        let (serial, offer) = dropped_offer(&b);
        offer.accept(serial, Some("text/plain".into()));
        offer.set_actions(Action::Copy, Action::Copy);
        b.client.sync(&mut server);
        match reason {
            0 => source.destroy(),
            3 => server.set_input_active(false),
            4 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            5 => server.state.cancel_touch(),
            6 => keyboard::key(
                &mut server,
                1,
                smithay::backend::input::KeyState::Pressed,
                10,
            ),
            7 => server.state.set_touch_available(false),
            8 => {
                let _lock = super::super::session_lock::Locker::new(&mut server);
            }
            9 => {
                let mut config = server.output_configuration().unwrap();
                config.scale = 2.;
                server.configure_output(&server.output_identity().unwrap(), config);
            }
            _ => unreachable!(),
        }
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        assert!(server.state.data_device.drag.is_none(), "reason {reason}");
        assert_eq!(b.log.lock().unwrap().drops, 0, "reason {reason}");
        if reason != 0 {
            assert_eq!(log.lock().unwrap().cancelled, 1, "reason {reason}");
        }
        if reason != 3 && reason != 8 {
            assert!(
                server.state.pointer.is_button_pressed(272),
                "reason {reason}"
            );
        }
        server.set_input_active(true);
        touch_motion(&mut server, 0, (13., 1.));
        input::up(&mut server, 0);
        server.state.touch_frame();
        a.client.sync(&mut server);
        b.client.sync(&mut server);
        assert!(input::take(&touches).is_empty());
        let mut reader = receive(&offer, "text/plain");
        b.client.sync(&mut server);
        a.client.sync(&mut server);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert!(
            bytes.is_empty(),
            "cancelled offer remained readable, reason {reason}"
        );
    }
}

#[test]
fn touch_drag_survives_origin_unmap_and_drops_on_target() {
    let mut server = server();
    server.state.set_touch_available(true);
    let mut a = App::new(&mut server, (0, 0));
    let mut b = App::new(&mut server, (12, 0));
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Move);
    let icon = a.client.create_surface();
    let image = a.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff22cc88; 4]);
    image.attach(&icon);
    icon.commit();
    a.client.sync(&mut server);

    let (_touch, _) = start_touch(&mut a, &mut server, Some(&source), Some(&icon));
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_some());
    assert_eq!(log.lock().unwrap().cancelled, 0);

    touch_motion(&mut server, 0, (12.5, 0.5));
    b.client.sync(&mut server);
    let (serial, offer) = dropped_offer(&b);
    offer.accept(serial, Some("text/plain".into()));
    offer.set_actions(Action::Move, Action::Move);
    b.client.sync(&mut server);

    input::up(&mut server, 0);
    server.state.touch_frame();
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    assert!(server.state.data_device.drag.is_none());
    assert_eq!(b.log.lock().unwrap().drops, 1);
    assert_eq!(log.lock().unwrap().dropped, 1);
    assert_eq!(log.lock().unwrap().cancelled, 0);
}
