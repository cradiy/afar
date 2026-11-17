use super::*;
use smithay::backend::input::{ButtonState, KeyState};
use wayland_client::protocol::{wl_keyboard, wl_pointer};

fn button(server: &mut WaylandServer, state: ButtonState) {
    server.pointer_button(0x110, state, InputTime::now());
}

fn pointer_trigger(
    client: &mut TestClient,
    server: &mut WaylandServer,
    events: &pointer::Events,
) -> u32 {
    server.pointer_motion((0.5, 0.5).into(), InputTime::now());
    button(server, ButtonState::Pressed);
    client.sync(server);
    pointer::take(events)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Button(_, wl_pointer::ButtonState::Pressed, serial) => Some(serial),
            _ => None,
        })
        .unwrap()
}

fn key_trigger(
    client: &mut TestClient,
    server: &mut WaylandServer,
    events: &keyboard::Events,
) -> u32 {
    keyboard::key(server, 30, KeyState::Pressed, 1);
    client.sync(server);
    let serial = keyboard::take(events)
        .into_iter()
        .find_map(|event| match event {
            keyboard::Event::Key(_, wl_keyboard::KeyState::Pressed, serial, _) => Some(serial),
            _ => None,
        })
        .unwrap();
    keyboard::key(server, 30, KeyState::Released, 2);
    client.sync(server);
    serial
}

fn grab(popup: &Pop, client: &TestClient, serial: u32) {
    popup.role.grab(client.probe.seat.as_ref().unwrap(), serial);
}

fn last_enter(events: &keyboard::Events) -> u32 {
    events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            keyboard::Event::Enter(surface, _, _) => Some(*surface),
            _ => None,
        })
        .unwrap()
}

#[test]
fn minimizing_a_popup_grab_owner_dismisses_its_tree_without_restoring_hidden_focus() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let log = Log::default();
    let (native, _buffer, id) = make_parent(&mut client, &mut server, &log, (0, 0));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.activate_window(&id);
    let serial = key_trigger(&mut client, &mut server, &keys);
    let pos = positioner(&client, (2, 1), (0, 0), false);
    let popup = Pop::new(&client, &native.xdg, &pos, &log);
    grab(&popup, &client, serial);
    let buffer = solid(&client, (2, 1), 0xffffffff);
    popup.map(&mut client, &mut server, &buffer);
    let child = Pop::new(&client, &popup.xdg, &pos, &log);
    grab(&child, &client, serial);
    child.map(&mut client, &mut server, &buffer);
    assert!(server.state.popup_grab.is_some());
    take(&log);
    native.top.set_minimized();
    client.sync(&mut server);
    assert!(server.state.popup_grab.is_none());
    assert!(server.keyboard_focus().is_none());
    let dismissed: Vec<_> = take(&log)
        .into_iter()
        .filter_map(|event| match event {
            Event::Done(id) => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(
        dismissed,
        [child.role.id().protocol_id(), popup.role.id().protocol_id()]
    );
    server.activate_window(&id);
    assert!(server.popup_location(&popup.id(&client, &server)).is_none());
    assert!(server.popup_location(&child.id(&client, &server)).is_none());
    assert_eq!(server.keyboard_focus(), Some(&id));
}

#[test]
fn pointer_grabs_route_to_nested_popups_and_restore_the_original_window_without_raising() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, aid) = make_parent(&mut a, &mut server, &log, (0, 0));
    let (other, _bi, bid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
    let (_pa, pe) = pointer::bind(&mut a, &mut server);
    let (_ka, ke) = keyboard::bind(&mut a, &mut server);
    let (_kb, kb) = keyboard::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&bid));
    let order: Vec<_> = server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect();
    let serial = pointer_trigger(&mut a, &mut server, &pe);
    let pos = positioner(&a, (3, 2), (0, 0), false);
    let popup = Pop::new(&a, &parent.xdg, &pos, &log);
    grab(&popup, &a, serial);
    let image = solid(&a, (3, 2), 0xffffffff);
    popup.map(&mut a, &mut server, &image);
    assert_eq!(last_enter(&ke), popup.surface.id().protocol_id());
    assert_eq!(server.keyboard_focus(), Some(&aid));
    assert_eq!(
        server
            .stacked_windows()
            .map(|w| w.id().clone())
            .collect::<Vec<_>>(),
        order
    );
    button(&mut server, ButtonState::Released);
    let child_pos = positioner(&a, (1, 1), (0, 0), false);
    let child = Pop::new(&a, &popup.xdg, &child_pos, &log);
    grab(&child, &a, serial);
    let child_image = solid(&a, (1, 1), 0xffff0000);
    child.map(&mut a, &mut server, &child_image);
    assert_eq!(last_enter(&ke), child.surface.id().protocol_id());
    let new_serial = key_trigger(&mut a, &mut server, &ke);
    for inherited in [new_serial, serial] {
        let grandchild = Pop::new(&a, &child.xdg, &child_pos, &log);
        grab(&grandchild, &a, inherited);
        grandchild.map(&mut a, &mut server, &child_image);
        assert_eq!(last_enter(&ke), grandchild.surface.id().protocol_id());
        grandchild.role.destroy();
        a.sync(&mut server);
        assert_eq!(last_enter(&ke), child.surface.id().protocol_id());
    }
    keyboard::take(&ke);
    keyboard::key(&mut server, 31, KeyState::Pressed, 3);
    keyboard::key(&mut server, 31, KeyState::Released, 4);
    a.sync(&mut server);
    assert_eq!(
        keyboard::take(&ke)
            .iter()
            .filter(|e| matches!(e, keyboard::Event::Key(31, _, _, _)))
            .count(),
        2
    );
    server.pointer_motion((0.5, 0.5).into(), InputTime::now());
    a.sync(&mut server);
    assert_eq!(
        server.pointer_focus(),
        Some(a.server_surface(&server, &parent.surface).id())
    );
    child.role.destroy();
    a.sync(&mut server);
    assert_eq!(last_enter(&ke), popup.surface.id().protocol_id());
    popup.role.destroy();
    a.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&bid));
    assert_eq!(last_enter(&kb), other.surface.id().protocol_id());
    assert!(server.state.popup_grab.is_none());
}

#[test]
fn keyboard_grab_serials_are_client_and_focus_bound_and_consumed_once() {
    for use_release in [false, true] {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, aid) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (other, _bi, _bid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
        let (_ka, ke) = keyboard::bind(&mut a, &mut server);
        server.set_keyboard_focus(Some(&aid));
        let press = key_trigger(&mut a, &mut server, &ke);
        a.sync(&mut server);
        let release = ke
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                keyboard::Event::Key(_, wl_keyboard::KeyState::Released, serial, _) => {
                    Some(*serial)
                }
                _ => None,
            })
            .unwrap();
        let serial = if use_release { release } else { press };
        let bpos = positioner(&b, (1, 1), (0, 0), false);
        let denied = Pop::new(&b, &other.xdg, &bpos, &log);
        grab(&denied, &b, serial);
        denied.surface.commit();
        b.sync(&mut server);
        assert!(take(&log).contains(&Event::Done(denied.role.id().protocol_id())));
        let pos = positioner(&a, (2, 1), (0, 0), false);
        let popup = Pop::new(&a, &parent.xdg, &pos, &log);
        grab(&popup, &a, serial);
        let image = solid(&a, (2, 1), 0xffffffff);
        popup.map(&mut a, &mut server, &image);
        assert_eq!(last_enter(&ke), popup.surface.id().protocol_id());
        popup.role.destroy();
        a.sync(&mut server);
        for consumed in [press, release] {
            let replay = Pop::new(&a, &parent.xdg, &pos, &log);
            grab(&replay, &a, consumed);
            replay.surface.commit();
            a.sync(&mut server);
            assert!(take(&log).contains(&Event::Done(replay.role.id().protocol_id())));
        }
        let next = key_trigger(&mut a, &mut server, &ke);
        server.set_keyboard_focus(None);
        server.set_keyboard_focus(Some(&aid));
        let stale = Pop::new(&a, &parent.xdg, &pos, &log);
        grab(&stale, &a, next);
        stale.surface.commit();
        a.sync(&mut server);
        assert!(take(&log).contains(&Event::Done(stale.role.id().protocol_id())));
    }
}

#[test]
fn outside_click_dismisses_the_chain_without_leaking_buttons_to_the_other_client() {
    for (outside, held) in [
        ((8.5, 0.5), false),
        ((11.5, 5.5), false),
        ((8.5, 0.5), true),
    ] {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, aid) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (_other, _bi, _bid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
        let (_pa, pe) = pointer::bind(&mut a, &mut server);
        let (_pb, pb) = pointer::bind(&mut b, &mut server);
        server.set_keyboard_focus(Some(&aid));
        let serial = pointer_trigger(&mut a, &mut server, &pe);
        let pos = positioner(&a, (2, 2), (0, 0), false);
        let popup = Pop::new(&a, &parent.xdg, &pos, &log);
        grab(&popup, &a, serial);
        let image = solid(&a, (2, 2), 0xffffffff);
        popup.map(&mut a, &mut server, &image);
        if !held {
            button(&mut server, ButtonState::Released);
        }
        server.pointer_motion(outside.into(), InputTime::now());
        b.sync(&mut server);
        assert!(pointer::take(&pb).is_empty());
        assert!(server.pointer_focus().is_none());
        take(&log);
        let outside_button = if held { 0x111 } else { 0x110 };
        server.pointer_button(outside_button, ButtonState::Pressed, InputTime::now());
        server.pointer_button(outside_button, ButtonState::Released, InputTime::now());
        if held {
            button(&mut server, ButtonState::Released);
        }
        a.sync(&mut server);
        b.sync(&mut server);
        assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
        assert!(pointer::buttons(&pointer::take(&pb)).is_empty());
        server.pointer_motion((8.5, 0.5).into(), InputTime::now());
        button(&mut server, ButtonState::Pressed);
        button(&mut server, ButtonState::Released);
        b.sync(&mut server);
        assert_eq!(
            pointer::buttons(&pointer::take(&pb)),
            [
                (0x110, wl_pointer::ButtonState::Pressed),
                (0x110, wl_pointer::ButtonState::Released)
            ]
        );
        assert!(server.state.popup_grab.is_none());
    }
}

#[test]
fn keyboard_grabs_do_not_interrupt_foreign_or_unfocused_pointer_captures() {
    for outside in [(8.5, 0.5), (11.5, 5.5)] {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, aid) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (_other, _bi, _bid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
        let (_ka, ke) = keyboard::bind(&mut a, &mut server);
        let (_pb, pb) = pointer::bind(&mut b, &mut server);
        server.set_keyboard_focus(Some(&aid));
        let serial = key_trigger(&mut a, &mut server, &ke);
        server.pointer_motion(outside.into(), InputTime::now());
        button(&mut server, ButtonState::Pressed);
        let pos = positioner(&a, (1, 1), (0, 0), false);
        let popup = Pop::new(&a, &parent.xdg, &pos, &log);
        grab(&popup, &a, serial);
        popup.surface.commit();
        a.sync(&mut server);
        assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
        button(&mut server, ButtonState::Released);
        b.sync(&mut server);
        let received = pointer::buttons(&pointer::take(&pb));
        if outside.1 < 1.0 {
            assert_eq!(
                received,
                [
                    (0x110, wl_pointer::ButtonState::Pressed),
                    (0x110, wl_pointer::ButtonState::Released)
                ]
            );
        } else {
            assert!(received.is_empty());
        }
        assert_eq!(server.keyboard_focus(), Some(&aid));
    }
}

#[test]
fn grab_admission_rejects_unrelated_and_wrong_owner_pointer_serials() {
    for case in 0..2 {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, _aid) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (other, _bi, _bid) = make_parent(&mut a, &mut server, &log, (8, 0));
        let (_pa, pe) = pointer::bind(&mut a, &mut server);
        let serial = pointer_trigger(&mut a, &mut server, &pe);
        let pos = positioner(&a, (1, 1), (0, 0), false);
        let popup = Pop::new(
            &a,
            if case == 1 { &other.xdg } else { &parent.xdg },
            &pos,
            &log,
        );
        grab(
            &popup,
            &a,
            if case == 0 {
                serial.wrapping_add(100)
            } else {
                serial
            },
        );
        popup.surface.commit();
        a.sync(&mut server);
        assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
        assert!(server.state.popup_grab.is_none());
    }
}

#[test]
fn invalid_grab_parents_and_mapping_order_are_protocol_errors_isolated_to_the_client() {
    for case in 0..3 {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, _aid) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (_healthy, _hi, hid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
        let (_pa, pe) = pointer::bind(&mut a, &mut server);
        let serial = pointer_trigger(&mut a, &mut server, &pe);
        let pos = positioner(&a, (2, 2), (0, 0), false);
        let popup = Pop::new(&a, &parent.xdg, &pos, &log);
        if case == 1 {
            grab(&popup, &a, serial);
        }
        let image = solid(&a, (2, 2), 0xffffffff);
        popup.map(&mut a, &mut server, &image);
        let bad = if case == 0 {
            Pop::new(&a, &popup.xdg, &pos, &log)
        } else if case == 1 {
            Pop::new(&a, &parent.xdg, &pos, &log)
        } else {
            popup
        };
        grab(&bad, &a, serial);
        bad.surface.commit();
        a.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(a.queue.blocking_dispatch(&mut a.probe).is_err());
        let error = a.connection.protocol_error().unwrap();
        let (interface, code) = match case {
            0 => ("xdg_wm_base", xdg_wm_base::Error::InvalidPopupParent as u32),
            1 => ("xdg_wm_base", xdg_wm_base::Error::NotTheTopmostPopup as u32),
            _ => ("xdg_popup", xdg_popup::Error::InvalidGrab as u32),
        };
        assert_eq!(error.object_interface, interface);
        assert_eq!(error.code, code);
        b.sync(&mut server);
        assert!(server.window(&hid).unwrap().is_mapped());
        assert!(server.state.popup_grab.is_none());
    }
}

#[test]
fn popup_grab_lifecycle_cleanup_does_not_restore_dead_windows_or_leave_input_captured() {
    for case in 0..8 {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, _aid) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (original, _bi, bid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
        let (_pa, pe) = pointer::bind(&mut a, &mut server);
        let (_ka, ke) = keyboard::bind(&mut a, &mut server);
        server.set_keyboard_focus(Some(&bid));
        let serial = pointer_trigger(&mut a, &mut server, &pe);
        let pos = positioner(&a, (2, 2), (0, 0), false);
        let popup = Pop::new(&a, &parent.xdg, &pos, &log);
        grab(&popup, &a, serial);
        let image = solid(&a, (2, 2), 0xffffffff);
        popup.map(&mut a, &mut server, &image);
        if case == 7 {
            let child_pos = positioner(&a, (1, 1), (0, 0), false);
            let child = Pop::new(&a, &popup.xdg, &child_pos, &log);
            grab(&child, &a, serial);
            child.map(&mut a, &mut server, &image);
        }
        keyboard::take(&ke);
        keyboard::key(&mut server, 42, KeyState::Pressed, 3);
        match case {
            0 => {
                parent.surface.attach(None, 0, 0);
                parent.surface.commit();
            }
            1 => parent.top.destroy(),
            2 => a.disconnect(&mut server),
            3 => server.set_input_active(false),
            4 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            5 => server.close_input(),
            6 => {
                original.top.destroy();
                b.sync(&mut server);
                original.xdg.destroy();
                original.surface.attach(None, 0, 0);
                original.surface.commit();
                b.sync(&mut server);
                let fresh = Native::on_surface(&b, original.surface.clone());
                fresh.map(&mut b, &mut server, &_bi);
                let fresh_id = fresh.id(&server, &b);
                server.place_window(&fresh_id, (8, 0).into());
                assert_ne!(fresh_id, bid);
                popup.role.destroy();
            }
            _ => popup.surface.destroy(),
        }
        if case != 2 {
            a.sync(&mut server);
        }
        b.sync(&mut server);
        if case == 7 {
            assert!(!keyboard::take(&ke).iter().any(|event| matches!(event, keyboard::Event::Enter(id, _, _) if *id == popup.surface.id().protocol_id())));
        }
        assert!(server.state.popup_grab.is_none(), "case {case}");
        assert_eq!(
            server.keyboard_focus(),
            if matches!(case, 3 | 5 | 6) {
                None
            } else {
                Some(&bid)
            },
            "case {case}"
        );
        if matches!(case, 3 | 5) {
            assert!(server.state.keyboard.pressed_keys().is_empty());
        }
        button(&mut server, ButtonState::Released);
        assert!(!server.state.pointer.is_grabbed());
    }
}

#[test]
fn explicit_focus_changes_cancel_the_grab_and_foreign_requests_cannot_replace_it() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, aid) = make_parent(&mut a, &mut server, &log, (0, 0));
    let (other, _bi, bid) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
    let (_pa, pe) = pointer::bind(&mut a, &mut server);
    let (_ka, ke) = keyboard::bind(&mut a, &mut server);
    let (_kb, kb) = keyboard::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&bid));
    let serial = pointer_trigger(&mut a, &mut server, &pe);
    let pos = positioner(&a, (2, 1), (0, 0), false);
    let popup = Pop::new(&a, &parent.xdg, &pos, &log);
    grab(&popup, &a, serial);
    let image = solid(&a, (2, 1), 0xffffffff);
    popup.map(&mut a, &mut server, &image);
    let bpos = positioner(&b, (1, 1), (0, 0), false);
    let blog = Log::default();
    let foreign = Pop::new(&b, &other.xdg, &bpos, &blog);
    grab(&foreign, &b, serial);
    foreign.surface.commit();
    b.sync(&mut server);
    assert!(take(&blog).contains(&Event::Done(foreign.role.id().protocol_id())));
    assert_eq!(server.keyboard_focus(), Some(&aid));
    assert!(server.popup(&popup.id(&a, &server)).unwrap().is_mapped());
    server.pointer_motion((1.5, 1.5).into(), InputTime::now());
    let popup_surface = a.server_surface(&server, &popup.surface).id();
    assert_eq!(server.pointer_focus(), Some(popup_surface.clone()));
    assert!(server.set_keyboard_focus(Some(&bid)));
    assert_ne!(server.pointer_focus(), Some(popup_surface));
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
    assert_eq!(last_enter(&kb), other.surface.id().protocol_id());
    keyboard::take(&ke);
    keyboard::take(&kb);
    keyboard::key(&mut server, 48, KeyState::Pressed, 3);
    keyboard::key(&mut server, 48, KeyState::Released, 4);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(keyboard::take(&ke).is_empty());
    assert_eq!(
        keyboard::take(&kb)
            .iter()
            .filter(|event| matches!(event, keyboard::Event::Key(48, _, _, _)))
            .count(),
        2
    );
    assert!(server.state.popup_grab.is_none());
}

#[test]
fn touch_grabs_accept_a_held_second_contact_and_consume_outside_dismissal_without_clickthrough() {
    use super::super::touch;
    let mut server = server();
    server.state.set_touch_available(true);
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, _) = make_parent(&mut a, &mut server, &log, (0, 0));
    let (other, _bi, _) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
    let (_at, ae) = touch::bind(&mut a, &mut server);
    let (_bt, be) = touch::bind(&mut b, &mut server);
    touch::down(&mut server, 0, 1., 1.);
    touch::down(&mut server, 1, 1., 1.);
    touch::up(&mut server, 0);
    server.state.touch_frame();
    a.sync(&mut server);
    let serial = touch::take(&ae)
        .into_iter()
        .find_map(|event| match event {
            touch::Event::Down(_, 1, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    let pos = positioner(&a, (3, 2), (0, 0), false);
    let popup = Pop::new(&a, &parent.xdg, &pos, &log);
    grab(&popup, &a, serial);
    let image = solid(&a, (3, 2), 0xffffffff);
    popup.map(&mut a, &mut server, &image);
    assert!(server.state.popup_grab.is_some());
    touch::up(&mut server, 1);
    server.state.touch_frame();
    touch::down(&mut server, 2, 9., 1.);
    server.state.touch_frame();
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
    assert!(touch::take(&be).is_empty());
    touch::up(&mut server, 2);
    server.state.touch_frame();
    touch::down(&mut server, 3, 9., 1.);
    server.state.touch_frame();
    b.sync(&mut server);
    let serial = touch::take(&be)
        .into_iter()
        .find_map(|event| match event {
            touch::Event::Down(_, 3, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    touch::up(&mut server, 3);
    server.state.touch_frame();
    let denied_log = Log::default();
    let pos = positioner(&b, (1, 1), (0, 0), false);
    let denied = Pop::new(&b, &other.xdg, &pos, &denied_log);
    grab(&denied, &b, serial);
    denied.surface.commit();
    b.sync(&mut server);
    assert!(take(&denied_log).contains(&Event::Done(denied.role.id().protocol_id())));
}

#[test]
fn completed_clicks_authorize_one_popup_only_until_pointer_focus_or_input_is_lost() {
    for use_release in [false, true] {
        for invalidation in 0..3 {
            let mut server = server();
            let mut a = TestClient::connect(&mut server);
            let log = Log::default();
            let (parent, _image, aid) = make_parent(&mut a, &mut server, &log, (0, 0));
            let (_pointer, events) = pointer::bind(&mut a, &mut server);
            server.set_keyboard_focus(Some(&aid));
            let press = pointer_trigger(&mut a, &mut server, &events);
            button(&mut server, ButtonState::Released);
            a.sync(&mut server);
            let release = pointer::take(&events)
                .into_iter()
                .find_map(|event| match event {
                    pointer::Event::Button(_, wl_pointer::ButtonState::Released, serial) => {
                        Some(serial)
                    }
                    _ => None,
                })
                .unwrap();
            if invalidation == 1 {
                server.pointer_motion((11.5, 5.5).into(), InputTime::now());
                server.pointer_motion((0.5, 0.5).into(), InputTime::now());
            } else if invalidation == 2 {
                server.set_input_active(false);
                server.set_input_active(true);
                server.set_keyboard_focus(Some(&aid));
                server.pointer_motion((0.5, 0.5).into(), InputTime::now());
            }
            let pos = positioner(&a, (2, 1), (0, 0), false);
            let popup = Pop::new(&a, &parent.xdg, &pos, &log);
            grab(&popup, &a, if use_release { release } else { press });
            if invalidation == 0 {
                let image = solid(&a, (2, 1), 0xffffffff);
                popup.map(&mut a, &mut server, &image);
                assert!(server.state.popup_grab.is_some());
                popup.role.destroy();
                a.sync(&mut server);
                for consumed in [press, release] {
                    let stale = Pop::new(&a, &parent.xdg, &pos, &log);
                    grab(&stale, &a, consumed);
                    stale.surface.commit();
                    a.sync(&mut server);
                    assert!(take(&log).contains(&Event::Done(stale.role.id().protocol_id())));
                }
            } else {
                popup.surface.commit();
                a.sync(&mut server);
                assert!(take(&log).contains(&Event::Done(popup.role.id().protocol_id())));
                assert!(server.state.popup_grab.is_none());
            }
        }
    }
}
