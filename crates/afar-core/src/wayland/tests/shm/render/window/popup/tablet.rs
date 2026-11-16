use super::super::tablet as pen;
use super::*;
use smithay::{backend::input::ButtonState, input::tablet::tool::AxisFrame};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::{
    self as tool, ZwpTabletToolV2 as Tool,
};

fn bind_pen(client: &mut TestClient, server: &mut WaylandServer) -> Tool {
    let global = pen::bind(client, server);
    server.state.add_tablet(pen::tablet());
    server.state.tablet_proximity_in(
        &pen::tablet(),
        &pen::pen(false),
        (0.5, 0.5).into(),
        AxisFrame::new(),
        InputTime::now(),
    );
    client.sync(server);
    global.lock().unwrap().tools[0].clone()
}

fn tip(server: &mut WaylandServer, down: bool) {
    server
        .state
        .tablet_tip(&pen::pen(false), down, InputTime::now());
}

fn motion(server: &mut WaylandServer, x: f64, y: f64) {
    server.state.tablet_motion(
        &pen::pen(false),
        (x, y).into(),
        AxisFrame::new(),
        InputTime::now(),
    );
}

fn trigger(client: &mut TestClient, server: &mut WaylandServer, tool: &Tool, button: bool) -> u32 {
    if button {
        server.state.tablet_button(
            &pen::pen(false),
            331,
            ButtonState::Pressed,
            InputTime::now(),
        );
    } else {
        tip(server, true);
    }
    client.sync(server);
    pen::events(tool)
        .into_iter()
        .find_map(|event| match event {
            tool::Event::Down { serial } | tool::Event::Button { serial, .. } => Some(serial),
            _ => None,
        })
        .unwrap()
}

#[test]
fn pen_actions_authorize_popup_grabs_and_keep_menus_keyboard_navigable() {
    for (button, released) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut server = server();
        let mut client = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, id) = make_parent(&mut client, &mut server, &log, (0, 0));
        let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
        server.set_keyboard_focus(Some(&id));
        let tool = bind_pen(&mut client, &mut server);
        let mut serial = trigger(&mut client, &mut server, &tool, button);
        if released {
            if button {
                server.state.tablet_button(
                    &pen::pen(false),
                    331,
                    ButtonState::Released,
                    InputTime::now(),
                );
            } else {
                tip(&mut server, false);
            }
            client.sync(&mut server);
            if button {
                serial = pen::events(&tool)
                    .into_iter()
                    .find_map(|event| match event {
                        tool::Event::Button {
                            serial,
                            state: wayland_client::WEnum::Value(tool::ButtonState::Released),
                            ..
                        } => Some(serial),
                        _ => None,
                    })
                    .unwrap();
            }
        }
        let pos = positioner(&client, (3, 2), (0, 0), false);
        let popup = Pop::new(&client, &parent.xdg, &pos, &log);
        popup.role.grab(client.probe.seat.as_ref().unwrap(), serial);
        let buffer = solid(&client, (3, 2), 0xffffffff);
        popup.map(&mut client, &mut server, &buffer);
        if !button && !released {
            assert!(
                matches!(pen::events(&tool).last(), Some(tool::Event::Frame { .. })),
                "replacing an implicit pen grab must finish its synthetic events with a frame"
            );
        }
        assert!(
            server.state.popup_grab.is_some(),
            "button={button}, released={released}"
        );
        assert_eq!(server.keyboard_focus(), Some(&id));
        assert_eq!(
            server.state.keyboard.current_focus(),
            Some(client.server_surface(&server, &popup.surface))
        );
        keyboard::take(&keys);
        for key in [108, 1] {
            keyboard::key(
                &mut server,
                key,
                smithay::backend::input::KeyState::Pressed,
                1,
            );
            keyboard::key(
                &mut server,
                key,
                smithay::backend::input::KeyState::Released,
                2,
            );
        }
        client.sync(&mut server);
        let delivered = keyboard::take(&keys);
        for key in [108, 1] {
            assert_eq!(
                delivered
                    .iter()
                    .filter(
                        |event| matches!(event, keyboard::Event::Key(code, _, _, _) if *code == key)
                    )
                    .count(),
                2
            );
        }
        popup.role.destroy();
        client.sync(&mut server);
        assert_eq!(
            server.state.keyboard.current_focus(),
            Some(client.server_surface(&server, &parent.surface))
        );
        let replay = Pop::new(&client, &parent.xdg, &pos, &log);
        replay
            .role
            .grab(client.probe.seat.as_ref().unwrap(), serial);
        replay.surface.commit();
        client.sync(&mut server);
        assert!(take(&log).contains(&Event::Done(replay.role.id().protocol_id())));
        assert!(server.state.popup_grab.is_none());
    }
}

#[test]
fn a_pen_can_traverse_nested_menus_and_the_dismissing_tip_never_clicks_the_window_behind_them() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let mut other = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, id) = make_parent(&mut client, &mut server, &log, (0, 0));
    let (_other_parent, _other_image, _other_id) =
        make_parent(&mut other, &mut server, &Log::default(), (8, 0));
    let other_pen = pen::bind(&mut other, &mut server);
    server.set_keyboard_focus(Some(&id));
    let tool = bind_pen(&mut client, &mut server);
    other.sync(&mut server);
    let foreign_tool = other_pen.lock().unwrap().tools[0].clone();
    let serial = trigger(&mut client, &mut server, &tool, false);
    let pos = positioner(&client, (3, 2), (0, 0), false);
    let popup = Pop::new(&client, &parent.xdg, &pos, &log);
    popup.role.grab(client.probe.seat.as_ref().unwrap(), serial);
    let buffer = solid(&client, (3, 2), 0xffffffff);
    popup.map(&mut client, &mut server, &buffer);
    motion(&mut server, 1.5, 1.5);
    client.sync(&mut server);
    assert!(pen::events(&tool).iter().any(|event| matches!(event, tool::Event::ProximityIn { surface, .. } if surface == &popup.surface)));
    tip(&mut server, false);
    let child_pos = positioner(&client, (1, 1), (0, 0), false);
    let child = Pop::new(&client, &popup.xdg, &child_pos, &log);
    child.role.grab(client.probe.seat.as_ref().unwrap(), serial);
    let child_buffer = solid(&client, (1, 1), 0xffffffff);
    child.map(&mut client, &mut server, &child_buffer);
    assert_eq!(
        server.state.keyboard.current_focus(),
        Some(client.server_surface(&server, &child.surface))
    );
    motion(&mut server, 8.5, 0.5);
    client.sync(&mut server);
    other.sync(&mut server);
    pen::events(&foreign_tool);
    take(&log);
    tip(&mut server, true);
    client.sync(&mut server);
    other.sync(&mut server);
    assert!(server.state.popup_grab.is_none());
    let done: Vec<_> = take(&log)
        .into_iter()
        .filter_map(|event| {
            if let Event::Done(id) = event {
                Some(id)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        done,
        [child.role.id().protocol_id(), popup.role.id().protocol_id()]
    );
    tip(&mut server, false);
    other.sync(&mut server);
    assert!(
        !pen::events(&foreign_tool)
            .iter()
            .any(|event| matches!(event, tool::Event::Down { .. } | tool::Event::Up))
    );
    assert_eq!(server.keyboard_focus(), Some(&id));
    tip(&mut server, true);
    tip(&mut server, false);
    other.sync(&mut server);
    let delivered = pen::events(&foreign_tool);
    assert!(
        delivered
            .iter()
            .any(|event| matches!(event, tool::Event::Down { .. }))
    );
    assert!(
        delivered
            .iter()
            .any(|event| matches!(event, tool::Event::Up))
    );
}

#[test]
fn stale_foreign_and_suspended_pen_actions_cannot_grab_a_menu() {
    for cause in ["foreign", "focus", "pause", "proximity", "device", "forged"] {
        let mut server = server();
        let mut a = TestClient::connect(&mut server);
        let mut b = TestClient::connect(&mut server);
        let log = Log::default();
        let (parent, _image, id) = make_parent(&mut a, &mut server, &log, (0, 0));
        let (foreign, _foreign_image, _) = make_parent(&mut b, &mut server, &log, (8, 0));
        server.set_keyboard_focus(Some(&id));
        let tool = bind_pen(&mut a, &mut server);
        let mut serial = trigger(&mut a, &mut server, &tool, false);
        tip(&mut server, false);
        match cause {
            "foreign" => (),
            "focus" => {
                motion(&mut server, 8.5, 0.5);
                motion(&mut server, 0.5, 0.5);
            }
            "pause" => {
                server.set_input_active(false);
                server.set_input_active(true);
                motion(&mut server, 0.5, 0.5);
            }
            "proximity" => server
                .state
                .tablet_proximity_out(&pen::pen(false), InputTime::now()),
            "device" => server.state.remove_tablet(&pen::tablet()),
            "forged" => serial = serial.wrapping_add(1000),
            _ => unreachable!(),
        }
        let (client, parent) = if cause == "foreign" {
            (&mut b, &foreign)
        } else {
            (&mut a, &parent)
        };
        let pos = positioner(client, (2, 1), (0, 0), false);
        let popup = Pop::new(client, &parent.xdg, &pos, &log);
        popup.role.grab(client.probe.seat.as_ref().unwrap(), serial);
        popup.surface.commit();
        client.sync(&mut server);
        assert!(
            take(&log).contains(&Event::Done(popup.role.id().protocol_id())),
            "{cause}"
        );
        assert!(server.state.popup_grab.is_none());
    }
}

#[test]
fn dismissed_and_cancelled_side_buttons_do_not_release_into_a_new_target() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, id) = make_parent(&mut a, &mut server, &log, (0, 0));
    let (_other, _other_image, _) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
    let foreign = pen::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&id));
    let tool = bind_pen(&mut a, &mut server);
    b.sync(&mut server);
    let foreign_tool = foreign.lock().unwrap().tools[0].clone();
    let serial = trigger(&mut a, &mut server, &tool, false);
    tip(&mut server, false);
    let pos = positioner(&a, (2, 1), (0, 0), false);
    let popup = Pop::new(&a, &parent.xdg, &pos, &log);
    popup.role.grab(a.probe.seat.as_ref().unwrap(), serial);
    let image = solid(&a, (2, 1), 0xffffffff);
    popup.map(&mut a, &mut server, &image);
    motion(&mut server, 8.5, 0.5);
    server.state.tablet_button(
        &pen::pen(false),
        331,
        ButtonState::Pressed,
        InputTime::now(),
    );
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(server.state.popup_grab.is_none());
    server.set_input_active(false);
    server.set_input_active(true);
    motion(&mut server, 8.5, 0.5);
    server.state.tablet_button(
        &pen::pen(false),
        331,
        ButtonState::Released,
        InputTime::now(),
    );
    b.sync(&mut server);
    assert!(
        !pen::events(&foreign_tool)
            .iter()
            .any(|event| matches!(event, tool::Event::Button { .. }))
    );
    server.state.tablet_button(
        &pen::pen(false),
        331,
        ButtonState::Pressed,
        InputTime::now(),
    );
    b.sync(&mut server);
    assert!(pen::events(&foreign_tool).iter().any(|event| matches!(event, tool::Event::Button { state, .. } if *state == wayland_client::WEnum::Value(tool::ButtonState::Pressed))));
    server.set_input_active(false);
    b.sync(&mut server);
    assert!(pen::events(&foreign_tool).iter().any(|event| matches!(event, tool::Event::Button { state, .. } if *state == wayland_client::WEnum::Value(tool::ButtonState::Released))));
    server.set_input_active(true);
    motion(&mut server, 0.5, 0.5);
    a.sync(&mut server);
    pen::events(&tool);
    server.state.tablet_button(
        &pen::pen(false),
        331,
        ButtonState::Released,
        InputTime::now(),
    );
    a.sync(&mut server);
    assert!(
        !pen::events(&tool)
            .iter()
            .any(|event| matches!(event, tool::Event::Button { .. }))
    );
}

#[test]
fn a_keyboard_menu_cannot_steal_a_foreign_pen_stroke() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, id) = make_parent(&mut a, &mut server, &log, (0, 0));
    let (_other, _other_image, _) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
    let (_keyboard, keys) = keyboard::bind(&mut a, &mut server);
    pen::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&id));
    bind_pen(&mut a, &mut server);
    motion(&mut server, 8.5, 0.5);
    tip(&mut server, true);
    keyboard::take(&keys);
    keyboard::key(
        &mut server,
        30,
        smithay::backend::input::KeyState::Pressed,
        1,
    );
    a.sync(&mut server);
    let serial = keyboard::take(&keys)
        .into_iter()
        .find_map(|event| match event {
            keyboard::Event::Key(30, _, serial, _) => Some(serial),
            _ => None,
        })
        .unwrap();
    let pos = positioner(&a, (2, 1), (0, 0), false);
    let denied = Pop::new(&a, &parent.xdg, &pos, &log);
    denied.role.grab(a.probe.seat.as_ref().unwrap(), serial);
    denied.surface.commit();
    a.sync(&mut server);
    assert!(take(&log).contains(&Event::Done(denied.role.id().protocol_id())));
    assert!(server.state.popup_grab.is_none());
    tip(&mut server, false);
    let accepted = Pop::new(&a, &parent.xdg, &pos, &log);
    accepted.role.grab(a.probe.seat.as_ref().unwrap(), serial);
    let image = solid(&a, (2, 1), 0xffffffff);
    accepted.map(&mut a, &mut server, &image);
    assert!(server.state.popup_grab.is_some());
}

#[test]
fn a_popup_never_restores_the_implicit_pen_grabs_old_foreign_pending_focus() {
    let mut server = server();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let log = Log::default();
    let (parent, _image, id) = make_parent(&mut a, &mut server, &log, (0, 0));
    let (_other, _other_image, _) = make_parent(&mut b, &mut server, &Log::default(), (8, 0));
    let foreign = pen::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&id));
    let tool = bind_pen(&mut a, &mut server);
    let serial = trigger(&mut a, &mut server, &tool, false);
    motion(&mut server, 8.5, 0.5);
    b.sync(&mut server);
    let foreign_tool = foreign.lock().unwrap().tools[0].clone();
    pen::events(&foreign_tool);
    let pos = positioner(&a, (2, 1), (0, 0), false);
    let popup = Pop::new(&a, &parent.xdg, &pos, &log);
    popup.role.grab(a.probe.seat.as_ref().unwrap(), serial);
    let image = solid(&a, (2, 1), 0xffffffff);
    popup.map(&mut a, &mut server, &image);
    b.sync(&mut server);
    assert!(server.state.popup_grab.is_some());
    assert!(!pen::events(&foreign_tool).iter().any(|event| matches!(
        event,
        tool::Event::ProximityIn { .. }
            | tool::Event::Down { .. }
            | tool::Event::Up
            | tool::Event::Button { .. }
    )));
}
