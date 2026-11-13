use super::*;
use wayland_client::protocol::{wl_keyboard, wl_pointer};

struct Popup {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    role: xdg_popup::XdgPopup,
    _image: TestBuffer,
}
fn map_popup(
    shell: &mut Shell,
    server: &mut WaylandServer,
    panel: &Surface,
    parent: Option<&xdg_surface::XdgSurface>,
    serial: u32,
) -> Popup {
    let events = Log::default();
    let qh = shell.client.queue.handle();
    let surface = shell
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, events.clone());
    let xdg =
        shell
            .client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, events.clone());
    let positioner = shell
        .client
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&qh, ());
    positioner.set_size(2, 2);
    positioner.set_anchor_rect(0, 1, 1, 1);
    let role = xdg.get_popup(parent, &positioner, &qh, events.clone());
    if parent.is_none() {
        panel.role.get_popup(&role);
    }
    role.grab(shell.client.probe.seat.as_ref().unwrap(), serial);
    surface.commit();
    shell.client.sync(server);
    assert_eq!(events.lock().unwrap().popup_done, 0);
    xdg.ack_configure(*events.lock().unwrap().popup_serials.last().unwrap());
    let image = shell.client.buffer(2, 2, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xffffffff; 4]);
    image.attach(&surface);
    surface.commit();
    shell.client.sync(server);
    positioner.destroy();
    Popup {
        surface,
        xdg,
        role,
        _image: image,
    }
}
fn focus(server: &WaylandServer) -> Option<ObjectId> {
    server
        .state
        .keyboard
        .current_focus()
        .map(|surface| surface.id())
}

#[test]
fn layer_interactivity_commits_refresh_nested_popup_keyboard_focus_and_restore_the_app() {
    for initial in [
        layer::KeyboardInteractivity::None,
        layer::KeyboardInteractivity::OnDemand,
    ] {
        let mut server = server();
        let (mut application, _native, _image, app_id) = app(&mut server);
        let (_app_keyboard, app_keys) = keyboard::bind(&mut application, &mut server);
        let mut shell = Shell::new(&mut server);
        let panel = shell.layer(
            shell::Layer::Top,
            (0, 2),
            layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
            2,
            initial,
        );
        let _panel_image = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
        let (_keyboard, keys) = keyboard::bind(&mut shell.client, &mut server);
        let (_pointer, pointer_events) = pointer::bind(&mut shell.client, &mut server);
        server.pointer_motion((10.5, 20.5).into(), InputTime::now());
        server.pointer_button(272, ButtonState::Pressed, InputTime::now());
        shell.client.sync(&mut server);
        let serial = pointer::take(&pointer_events)
            .into_iter()
            .find_map(|event| match event {
                pointer::Event::Button(272, wl_pointer::ButtonState::Pressed, serial) => {
                    Some(serial)
                }
                _ => None,
            })
            .unwrap();
        let root = map_popup(&mut shell, &mut server, &panel, None, serial);
        let child = map_popup(&mut shell, &mut server, &panel, Some(&root.xdg), serial);
        let child_id = shell.client.server_surface(&server, &child.surface).id();
        server.pointer_button(272, ButtonState::Released, InputTime::now());
        panel
            .role
            .set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(
            focus(&server),
            Some(app_id.surface.clone()),
            "noninteractive popup trees restore the original application"
        );
        assert!(
            server.state.popup_grab.is_some(),
            "pointer grab remains live"
        );
        panel
            .role
            .set_keyboard_interactivity(layer::KeyboardInteractivity::OnDemand);
        shell.client.sync(&mut server);
        assert_eq!(
            focus(&server),
            Some(app_id.surface.clone()),
            "pending layer state must not affect focus"
        );
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(
            focus(&server),
            Some(child_id.clone()),
            "the mapped topmost grab must receive keyboard focus after the parent commit"
        );
        application.sync(&mut server);
        keyboard::take(&app_keys);
        keyboard::take(&keys);
        for code in [108, 103, 106, 105, 1] {
            keyboard::key(&mut server, code, KeyState::Pressed, 1);
            keyboard::key(&mut server, code, KeyState::Released, 2);
        }
        shell.client.sync(&mut server);
        application.sync(&mut server);
        let delivered = keyboard::take(&keys);
        let presses: Vec<_> = delivered
            .iter()
            .filter_map(|event| match event {
                KeyEvent::Key(code, wl_keyboard::KeyState::Pressed, _, _) => Some(*code),
                _ => None,
            })
            .collect();
        assert_eq!(presses, [108, 103, 106, 105, 1]);
        assert!(
            !keyboard::take(&app_keys)
                .iter()
                .any(|event| matches!(event, KeyEvent::Key(..))),
            "menu keys must not enter the application"
        );
        panel.surface.damage_buffer(0, 0, 1, 1);
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(focus(&server), Some(child_id));
        panel
            .role
            .set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert_eq!(focus(&server), Some(app_id.surface.clone()));
        panel
            .role
            .set_keyboard_interactivity(layer::KeyboardInteractivity::OnDemand);
        panel.surface.commit();
        shell.client.sync(&mut server);
        child.role.destroy();
        shell.client.sync(&mut server);
        assert_eq!(
            focus(&server),
            Some(shell.client.server_surface(&server, &root.surface).id())
        );
        root.role.destroy();
        panel
            .role
            .set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert!(server.state.popup_grab.is_none());
        assert_eq!(focus(&server), Some(app_id.surface.clone()));
    }
}
