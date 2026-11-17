use super::*;
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    input::keyboard::Keycode,
};
use wayland_client::protocol::wl_pointer;

fn wait(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    condition: impl Fn(&Client) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(client) {
        assert!(
            Instant::now() < deadline,
            "native popup input timed out: keys={:?}, keyboard={:?}, buttons={:?}",
            client.probe.keyboard.keys,
            client.probe.keyboard.surface,
            client.probe.pointer.buttons
        );
        pointer::dispatch_passive(loop_, runtime, client);
    }
}

fn type_key(dispatcher: &Dispatcher<'static, WaylandSource, Runtime>) {
    // A stays held for the focused-role teardown acceptance. Use Shift+B here.
    for (code, state) in [
        (42, KeyState::Pressed),
        (48, KeyState::Pressed),
        (48, KeyState::Released),
        (42, KeyState::Released),
    ] {
        dispatcher.as_source_mut().server_mut().keyboard_key(
            Keycode::new(code + 8),
            state,
            InputTime::now(),
        );
    }
}

fn check_keys(client: &Client) {
    assert_eq!(
        client.probe.keyboard.keys,
        [
            (42, wayland_client::protocol::wl_keyboard::KeyState::Pressed),
            (48, wayland_client::protocol::wl_keyboard::KeyState::Pressed),
            (
                48,
                wayland_client::protocol::wl_keyboard::KeyState::Released
            ),
            (
                42,
                wayland_client::protocol::wl_keyboard::KeyState::Released
            ),
        ]
    );
}

pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    owner: &WindowId,
    parent: &xdg_surface::XdgSurface,
) {
    let physical = std::env::var_os("AFAR_TEST_POPUP_INPUT").is_some();
    let original = dispatcher
        .as_source_ref()
        .server()
        .window(owner)
        .unwrap()
        .location()
        .unwrap();
    let configuration = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let width = (f64::from(configuration.size.w) / configuration.scale).round() as i32;
    let height = (f64::from(configuration.size.h) / configuration.scale).round() as i32;
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(owner, (0, 0).into());
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(owner));
    sync(loop_, runtime, client);
    let root_focus = client.probe.keyboard.surface.clone();
    let old_serial = client.probe.pointer.press_serial;
    if physical {
        println!("ready: native popup press");
    } else {
        let mut source = dispatcher.as_source_mut();
        source.server_mut().pointer_motion(
            (f64::from(width) / 2.0, f64::from(height) / 2.0).into(),
            InputTime::now(),
        );
        source
            .server_mut()
            .pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    }
    wait(loop_, runtime, client, |client| {
        client.probe.pointer.press_serial != old_serial
    });
    let serial = client.probe.pointer.press_serial;
    let cursor = dispatcher
        .as_source_ref()
        .server()
        .cursor_position()
        .unwrap();
    let size = (width / 3, height / 3);
    let location = (
        cursor.x.round() as i32 - size.0 / 2,
        cursor.y.round() as i32 - size.1 / 2,
    );
    let log = Log::default();
    let pos = positioner(client, size, (location.0 - 1, location.1 - 1));
    let popup = Pop::new(client, parent, &pos, &log);
    popup
        .role
        .grab(client.probe.keyboard.seat.as_ref().unwrap(), serial);
    popup.surface.commit();
    sync(loop_, runtime, client);
    popup.xdg.ack_configure(popup.serial());
    let white = bitmap(client, size, 0xffffffff);
    popup.surface.attach(Some(&white), 0, 0);
    popup.surface.damage_buffer(0, 0, size.0, size.1);
    popup.surface.commit();
    sync(loop_, runtime, client);
    assert_eq!(
        client.probe.keyboard.surface.as_ref(),
        Some(&popup.surface.id())
    );
    assert_eq!(popup.geometry(), (location.0, location.1, size.0, size.1));
    let popup_id = popup.id(dispatcher.as_source_ref().server(), owner);
    if physical {
        println!("ready: native popup trigger release");
    } else {
        dispatcher.as_source_mut().server_mut().pointer_button(
            0x110,
            ButtonState::Released,
            InputTime::now(),
        );
    }
    wait(loop_, runtime, client, |client| {
        client.probe.pointer.buttons.last() == Some(&(0x110, wl_pointer::ButtonState::Released))
    });
    let child_size = (size.0 / 3, size.1 / 3);
    let child_pos = positioner(client, child_size, (0, 0));
    let child = Pop::new(client, &popup.xdg, &child_pos, &log);
    child
        .role
        .grab(client.probe.keyboard.seat.as_ref().unwrap(), serial);
    child.surface.commit();
    sync(loop_, runtime, client);
    child.xdg.ack_configure(child.serial());
    let red = bitmap(client, child_size, 0xffff0000);
    child.surface.attach(Some(&red), 0, 0);
    child
        .surface
        .damage_buffer(0, 0, child_size.0, child_size.1);
    child.surface.commit();
    sync(loop_, runtime, client);
    assert_eq!(
        client.probe.keyboard.surface.as_ref(),
        Some(&child.surface.id())
    );
    let pixels = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(
            runtime.output.renderer(),
            None,
            (location.0, location.1 + 1).into(),
            1.0.into(),
        )
        .unwrap();
    check_gpu_pixels(
        runtime.output.renderer(),
        &pixels,
        [0xffffffff, 0xff0000ff, 0xff0000ff, 0xff0000ff],
    );
    drop(pixels);
    let scale = runtime.output.geometry().scale;
    let scene = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (0, 0).into(), scale)
        .unwrap();
    if runtime.schedule.request_update() {
        runtime.output.window().request_redraw();
    }
    let frame = render_scene(runtime, &scene, Color32F::new(0.0, 0.0, 0.0, 1.0));
    drop(retire_scene(loop_, runtime, frame.sync, scene));
    client.probe.keyboard.keys.clear();
    if physical {
        println!("ready: native popup keyboard");
    } else {
        type_key(dispatcher);
    }
    wait(loop_, runtime, client, |client| {
        client.probe.keyboard.keys.len() >= 4
    });
    check_keys(client);
    assert_eq!(
        client.probe.keyboard.surface.as_ref(),
        Some(&child.surface.id())
    );
    assert_eq!(
        dispatcher.as_source_ref().server().pointer_focus(),
        Some(
            dispatcher
                .as_source_ref()
                .server()
                .popup(&popup_id)
                .unwrap()
                .surface_id()
                .clone()
        )
    );
    child.role.destroy();
    sync(loop_, runtime, client);
    assert_eq!(
        client.probe.keyboard.surface.as_ref(),
        Some(&popup.surface.id())
    );
    child.xdg.destroy();
    child.surface.destroy();
    red.destroy();
    child_pos.destroy();
    sync(loop_, runtime, client);

    let before: Vec<_> = dispatcher
        .as_source_ref()
        .server()
        .windows()
        .map(|window| window.id().clone())
        .collect();
    let mut other = Client::connect(dispatcher.as_source_mut().server_mut());
    let surface = other
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&other.queue.handle(), ());
    let xdg =
        other
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &other.queue.handle(), ());
    let top = xdg.get_toplevel(&other.queue.handle(), ());
    surface.commit();
    sync(loop_, runtime, &mut other);
    xdg.ack_configure(*other.probe.configures.last().unwrap());
    let other_size = (width - width * 3 / 4, height);
    let blue = bitmap(&other, other_size, 0xff0000ff);
    surface.attach(Some(&blue), 0, 0);
    surface.damage_buffer(0, 0, other_size.0, other_size.1);
    surface.commit();
    sync(loop_, runtime, &mut other);
    let other_id = dispatcher
        .as_source_ref()
        .server()
        .windows()
        .find(|window| !before.contains(window.id()))
        .unwrap()
        .id()
        .clone();
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&other_id, (width * 3 / 4, 0).into());
    sync(loop_, runtime, &mut other);
    if physical {
        println!("ready: native popup outside");
    } else {
        let mut source = dispatcher.as_source_mut();
        source.server_mut().pointer_motion(
            (f64::from(width) * 0.9, f64::from(height) / 2.0).into(),
            InputTime::now(),
        );
        source
            .server_mut()
            .pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        source
            .server_mut()
            .pointer_button(0x110, ButtonState::Released, InputTime::now());
    }
    wait(loop_, runtime, client, |_| {
        log.lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::Done(id) if *id == popup.role.id().protocol_id()))
    });
    sync(loop_, runtime, &mut other);
    assert!(other.probe.pointer.buttons.is_empty());
    assert_eq!(client.probe.keyboard.surface, root_focus);
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(owner)
    );
    if physical {
        println!("ready: native popup next click");
    } else {
        let mut source = dispatcher.as_source_mut();
        source
            .server_mut()
            .pointer_button(0x110, ButtonState::Pressed, InputTime::now());
        source
            .server_mut()
            .pointer_button(0x110, ButtonState::Released, InputTime::now());
    }
    wait(loop_, runtime, &mut other, |client| {
        client.probe.pointer.buttons.len() == 2
    });
    assert_eq!(
        other.probe.pointer.buttons,
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released)
        ]
    );
    popup.role.destroy();
    popup.xdg.destroy();
    popup.surface.destroy();
    sync(loop_, runtime, client);
    client.probe.keyboard.keys.clear();
    if physical {
        println!("ready: native popup key trigger");
    } else {
        type_key(dispatcher);
    }
    wait(loop_, runtime, client, |client| {
        client.probe.keyboard.keys.len() >= 4
    });
    check_keys(client);
    let keyboard_popup = Pop::new(client, parent, &pos, &log);
    keyboard_popup.role.grab(
        client.probe.keyboard.seat.as_ref().unwrap(),
        client.probe.keyboard.press_serial,
    );
    keyboard_popup.surface.commit();
    sync(loop_, runtime, client);
    keyboard_popup.xdg.ack_configure(keyboard_popup.serial());
    keyboard_popup.surface.attach(Some(&white), 0, 0);
    keyboard_popup.surface.commit();
    sync(loop_, runtime, client);
    assert_eq!(
        client.probe.keyboard.surface.as_ref(),
        Some(&keyboard_popup.surface.id())
    );
    keyboard_popup.role.destroy();
    keyboard_popup.xdg.destroy();
    keyboard_popup.surface.destroy();
    white.destroy();
    pos.destroy();
    top.destroy();
    xdg.destroy();
    surface.destroy();
    blue.destroy();
    sync(loop_, runtime, client);
    sync(loop_, runtime, &mut other);
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(owner, original);
    sync(loop_, runtime, client);
    println!(
        "passed: native pointer and keyboard popup grabs, nested focus and GLES pixels, outside-click isolation and focus restoration"
    );
}
