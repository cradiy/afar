use super::*;
use crate::wayland::{
    WindowMode,
    tests::toplevel_management::{Event, Watcher, events, snapshot},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
};

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (12, 8).into(),
            scale: 1.,
            refresh_millihertz: 0,
            location: (0, 0).into(),
        },
    );
    server
}

fn apply(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    size: (i32, i32),
) -> TestBuffer {
    client.sync(server);
    let serial = *native.events.lock().unwrap().serials.last().unwrap();
    native.xdg.ack_configure(serial);
    native.xdg.set_window_geometry(0, 0, size.0, size.1);
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(server);
    buffer
}

#[test]
fn shell_controls_share_core_activation_and_publish_modes_only_after_acknowledged_commits() {
    let mut server = server();
    let mut watcher = Watcher::new(&mut server);
    let mut app = TestClient::connect(&mut server);
    let first = Native::new(&app);
    let second = Native::new(&app);
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    first.map(&mut app, &mut server, &image);
    second.map(&mut app, &mut server, &image);
    watcher.sync(&mut server);
    let handles = watcher.handles();
    assert_eq!(handles.len(), 2);
    let first_id = first.id(&server, &app);
    let second_id = second.id(&server, &app);
    let seat = watcher.client.probe.seat.as_ref().unwrap().clone();
    handles[0].activate(&seat);
    watcher.sync(&mut server);
    assert!(
        server.keyboard_focus().is_none(),
        "unplaced targets are ineligible"
    );
    server.place_window(&first_id, (0, 0).into());
    server.place_window(&second_id, (4, 2).into());
    handles[0].activate(&seat);
    watcher.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&first_id));
    assert_eq!(server.stacked_windows().next().unwrap().id(), &first_id);
    assert_eq!(
        snapshot(&handles[0]).states,
        [handle::State::Activated as u32]
    );
    handles[1].activate(&seat);
    watcher.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&second_id));
    assert!(snapshot(&handles[0]).states.is_empty());
    assert!(server.activate_window(&first_id));
    watcher.sync(&mut server);
    assert!(snapshot(&handles[1]).states.is_empty());
    let mut version1 = Watcher::with_role(&mut server, ClientRole::Shell, 1);
    let mut version2 = Watcher::with_role(&mut server, ClientRole::Shell, 2);
    handles[0].set_maximized();
    handles[0].set_maximized();
    watcher.sync(&mut server);
    assert_eq!(
        server.window(&first_id).unwrap().mode(),
        WindowMode::Floating
    );
    assert_eq!(
        snapshot(&handles[0]).states,
        [handle::State::Activated as u32]
    );
    app.sync(&mut server);
    let serial = *first.events.lock().unwrap().serials.last().unwrap();
    first.xdg.ack_configure(serial);
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert!(
        !snapshot(&handles[0])
            .states
            .contains(&(handle::State::Maximized as u32))
    );
    let maximized = app.buffer(12, 8, wl_shm::Format::Xrgb8888);
    first.xdg.set_window_geometry(0, 0, 12, 8);
    maximized.attach(&first.surface);
    first.surface.commit();
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(
        snapshot(&handles[0]).states,
        [
            handle::State::Maximized as u32,
            handle::State::Activated as u32
        ]
    );
    let configures = first.events.lock().unwrap().serials.len();
    let updates = events(&handles[0]).lock().unwrap().events.len();
    handles[0].set_maximized();
    handles[0].set_minimized();
    handles[0].unset_minimized();
    watcher.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(first.events.lock().unwrap().serials.len(), configures);
    assert_eq!(events(&handles[0]).lock().unwrap().events.len(), updates);
    handles[0].set_fullscreen(None);
    handles[0].unset_maximized();
    watcher.sync(&mut server);
    let _fullscreen = apply(&first, &mut app, &mut server, (12, 8));
    watcher.sync(&mut server);
    assert_eq!(
        server.window(&first_id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert_eq!(
        snapshot(&handles[0]).states,
        [
            handle::State::Activated as u32,
            handle::State::Fullscreen as u32
        ]
    );
    version1.sync(&mut server);
    version2.sync(&mut server);
    assert_eq!(
        snapshot(&version1.handles()[0]).states,
        [handle::State::Activated as u32]
    );
    assert_eq!(
        snapshot(&version2.handles()[0]).states,
        snapshot(&handles[0]).states
    );
    assert!(
        !events(&version1.handles()[0])
            .lock()
            .unwrap()
            .events
            .contains(&Event::Parent)
    );
    assert!(
        !events(&version2.handles()[0])
            .lock()
            .unwrap()
            .events
            .contains(&Event::Parent)
    );
    handles[0].set_maximized();
    watcher.sync(&mut server);
    let _remaximized = apply(&first, &mut app, &mut server, (12, 8));
    watcher.sync(&mut server);
    assert_eq!(
        server.window(&first_id).unwrap().mode(),
        WindowMode::Maximized
    );
    handles[0].unset_maximized();
    watcher.sync(&mut server);
    let _unmaximized = apply(&first, &mut app, &mut server, (4, 2));
    watcher.sync(&mut server);
    assert_eq!(
        server.window(&first_id).unwrap().mode(),
        WindowMode::Floating
    );
    handles[0].set_fullscreen(None);
    watcher.sync(&mut server);
    let _fullscreen_again = apply(&first, &mut app, &mut server, (12, 8));
    watcher.sync(&mut server);
    handles[0].unset_fullscreen();
    watcher.sync(&mut server);
    let _restored = apply(&first, &mut app, &mut server, (4, 2));
    watcher.sync(&mut server);
    assert_eq!(
        server.window(&first_id).unwrap().mode(),
        WindowMode::Floating
    );
    handles[0].close();
    watcher.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(first.events.lock().unwrap().closes, 1);
    assert!(server.window(&first_id).unwrap().is_mapped());
    first.surface.attach(None, 0, 0);
    first.surface.commit();
    app.sync(&mut server);
    first.map(&mut app, &mut server, &image);
    server.place_window(&first_id, (0, 0).into());
    server.activate_window(&second_id);
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 3);
    assert_eq!(
        events(&handles[0]).lock().unwrap().events.last(),
        Some(&Event::Closed)
    );
    handles[0].activate(&seat);
    handles[0].set_maximized();
    handles[0].close();
    handles[0].set_rectangle(&watcher.client.create_surface(), 0, 0, -1, -1);
    watcher.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&second_id));
    assert!(!server.window(&first_id).unwrap().is_changing_mode());
    assert_eq!(first.events.lock().unwrap().closes, 1);
    watcher.handles()[2].activate(&seat);
    watcher.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&first_id));
    let initially_maximized = Native::new(&app);
    initially_maximized.top.set_maximized();
    let large = app.buffer(12, 8, wl_shm::Format::Xrgb8888);
    initially_maximized.map(&mut app, &mut server, &large);
    watcher.sync(&mut server);
    let handle = watcher.handles()[3].clone();
    assert_eq!(events(&handle).lock().unwrap().snapshots.len(), 1);
    assert_eq!(snapshot(&handle).states, [handle::State::Maximized as u32]);
}

#[test]
fn subscriptions_scope_parent_handles_and_follow_output_membership_stop_and_reconnect() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let parent = Native::new(&app);
    parent.top.set_title("Parent".into());
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    parent.map(&mut app, &mut server, &image);
    let child = Native::new(&app);
    child.top.set_title("Child".into());
    child.top.set_parent(Some(&parent.top));
    child.map(&mut app, &mut server, &image);
    let parent_id = parent.id(&server, &app);
    let child_id = child.id(&server, &app);
    server.place_window(&parent_id, (0, 0).into());
    server.place_window(&child_id, (4, 2).into());
    let mut watcher = Watcher::new(&mut server);
    let handles = watcher.handles();
    assert_eq!(snapshot(&handles[0]).title, "Parent");
    assert_eq!(snapshot(&handles[1]).parent, Some(handles[0].id()));
    assert!(snapshot(&handles[0]).outputs.is_empty());
    let (_registry, second) = Watcher::bind(&watcher.client, 3);
    watcher.sync(&mut server);
    watcher.sync(&mut server);
    let other = second.lock().unwrap().handles.clone();
    assert_ne!(handles[0].id(), other[0].id());
    assert_eq!(snapshot(&other[1]).parent, Some(other[0].id()));
    let parent_events = events(&other[1])
        .lock()
        .unwrap()
        .events
        .iter()
        .filter(|event| **event == Event::Parent)
        .count();
    other[0].destroy();
    child.top.set_title("Updated child".into());
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(snapshot(&other[1]).title, "Updated child");
    assert_eq!(
        events(&other[1])
            .lock()
            .unwrap()
            .events
            .iter()
            .filter(|event| **event == Event::Parent)
            .count(),
        parent_events
    );
    let output = watcher.output();
    let output2 = watcher.output();
    watcher.sync(&mut server);
    assert_eq!(snapshot(&handles[0]).outputs, [output.id(), output2.id()]);
    assert_eq!(snapshot(&other[1]).outputs, [output.id(), output2.id()]);
    let updates = events(&handles[0]).lock().unwrap().events.len();
    parent.surface.commit();
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(events(&handles[0]).lock().unwrap().events.len(), updates);
    server.place_window(&parent_id, (20, 0).into());
    watcher.sync(&mut server);
    assert!(snapshot(&handles[0]).outputs.is_empty());
    assert_eq!(snapshot(&handles[1]).outputs.len(), 2);
    server.place_window(&parent_id, (0, 0).into());
    watcher.sync(&mut server);
    assert_eq!(snapshot(&handles[0]).outputs.len(), 2);
    let manager = watcher
        .log
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .upgrade()
        .unwrap();
    manager.stop();
    watcher.sync(&mut server);
    assert_eq!(watcher.log.lock().unwrap().finished, 1);
    assert!(!manager.is_alive());
    let later = Native::new(&app);
    later.top.set_title("Later".into());
    later.map(&mut app, &mut server, &image);
    watcher.sync(&mut server);
    assert_eq!(watcher.handles().len(), 2);
    assert_eq!(second.lock().unwrap().handles.len(), 3);
    parent.surface.destroy();
    app.sync(&mut server);
    watcher.sync(&mut server);
    assert_eq!(
        events(&handles[0]).lock().unwrap().events.last(),
        Some(&Event::Closed)
    );
    assert!(snapshot(&handles[1]).parent.is_none());
    assert!(snapshot(&other[1]).parent.is_none());
    let configuration = server.output_configuration().unwrap();
    assert!(server.replace_output(OutputDescription::nested(), configuration));
    watcher.sync(&mut server);
    assert!(snapshot(&handles[1]).outputs.is_empty());
    handles[1].set_fullscreen(Some(&output));
    watcher.sync(&mut server);
    assert!(
        !server.window(&child_id).unwrap().is_changing_mode(),
        "a retired output hint cannot select its replacement"
    );
    let current_output = watcher.output();
    watcher.sync(&mut server);
    assert_eq!(snapshot(&handles[1]).outputs, [current_output.id()]);
    assert!(server.remove_output());
    watcher.sync(&mut server);
    assert!(snapshot(&handles[1]).outputs.is_empty());
    assert!(
        !events(&handles[1])
            .lock()
            .unwrap()
            .events
            .contains(&Event::Closed)
    );
    handles[1].close();
    watcher.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(child.events.lock().unwrap().closes, 1);
    watcher.client.disconnect(&mut server);
    let replacement = Watcher::new(&mut server);
    let mut titles: Vec<_> = replacement
        .handles()
        .iter()
        .map(|handle| snapshot(handle).title)
        .collect();
    titles.sort();
    assert_eq!(titles, ["Later", "Updated child"]);
}

#[test]
fn shell_requests_respect_inactive_input_lock_exclusive_focus_and_grabbed_modes() {
    use smithay::backend::input::{ButtonState, InputTime};
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1 as layer_shell, zwlr_layer_surface_v1 as layer,
    };
    let mut server = server();
    server.enable_session_lock();
    let mut app = TestClient::connect(&mut server);
    let native = Native::new(&app);
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut app, &mut server, &image);
    let id = native.id(&server, &app);
    server.place_window(&id, (0, 0).into());
    let mut watcher = Watcher::new(&mut server);
    let handle = watcher.handles()[0].clone();
    let seat = watcher.client.probe.seat.as_ref().unwrap().clone();
    server.set_input_active(false);
    handle.activate(&seat);
    handle.set_maximized();
    handle.close();
    watcher.sync(&mut server);
    app.sync(&mut server);
    assert!(server.keyboard_focus().is_none());
    assert!(!server.window(&id).unwrap().is_changing_mode());
    assert_eq!(native.events.lock().unwrap().closes, 0);
    server.set_input_active(true);
    server.pointer_motion((1., 1.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    assert!(server.pointer_grabbed());
    handle.set_maximized();
    watcher.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_changing_mode());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    let mut shell = super::layer::Shell::new(&mut server, ClientRole::Shell);
    let panel = shell.layer(
        layer_shell::Layer::Overlay,
        (0, 2),
        layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right,
        0,
        layer::KeyboardInteractivity::Exclusive,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 2), 0xff00ff00);
    handle.activate(&seat);
    watcher.sync(&mut server);
    assert!(server.keyboard_focus().is_none());
    shell.client.disconnect(&mut server);
    let _locker = super::session_lock::Locker::new(&mut server);
    assert!(server.session_locked());
    handle.activate(&seat);
    handle.set_fullscreen(None);
    handle.close();
    watcher.sync(&mut server);
    app.sync(&mut server);
    assert!(server.keyboard_focus().is_none());
    assert!(!server.window(&id).unwrap().is_changing_mode());
    assert_eq!(native.events.lock().unwrap().closes, 0);
}

#[test]
fn ordinary_clients_cannot_bind_management_and_invalid_rectangles_isolate_the_offender() {
    let mut server = server();
    let watcher = Watcher::new(&mut server);
    let name = watcher.log.lock().unwrap().name.unwrap();
    for role in [ClientRole::Application, ClientRole::InputMethod] {
        let mut other = Watcher::with_role(&mut server, role, 3);
        assert!(other.log.lock().unwrap().manager.is_none());
        let _: manager::ZwlrForeignToplevelManagerV1 =
            other
                .registry
                .bind(name, 3, &other.client.queue.handle(), other.log.clone());
        other.client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            other
                .client
                .queue
                .roundtrip(&mut other.client.probe)
                .is_err()
        );
    }
    let mut app = TestClient::connect(&mut server);
    let native = Native::new(&app);
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    native.map(&mut app, &mut server, &image);
    let mut invalid = Watcher::new(&mut server);
    let surface = invalid.client.create_surface();
    invalid.handles()[0].set_rectangle(&surface, 0, 0, -1, 1);
    invalid.client.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(
        invalid
            .client
            .queue
            .blocking_dispatch(&mut invalid.client.probe)
            .is_err()
    );
    let error = invalid.client.connection.protocol_error().unwrap();
    assert_eq!(error.code, handle::Error::InvalidRectangle as u32);
    assert_eq!(error.object_interface, "zwlr_foreign_toplevel_handle_v1");
    app.sync(&mut server);
    assert!(
        server
            .window(&native.id(&server, &app))
            .unwrap()
            .is_mapped()
    );
}
