use super::*;
use crate::wayland::{
    WindowMode,
    tests::toplevel_management::{Event, Watcher, events, snapshot},
};
use smithay::backend::renderer::element::RenderElementStates;
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1 as handle;

fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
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
fn task_rectangle_animates_minimize_and_restore_while_preserving_input_and_callbacks() {
    let mut canvas = scene::Canvas::new((360, 240), (20, 30), 1.5);
    check_task_rectangle_animation(|server, output| canvas.render_on(server, Some(output)));
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; verifies both animated surface paths on GLES"]
fn task_rectangle_minimize_and_restore_render_on_gles() {
    let mut canvas = background::Canvas::new((360, 240), 1.5, smithay::utils::Transform::Normal);
    check_task_rectangle_animation(|server, output| {
        canvas.render_on(server, Some(output), (20, 30).into())
    });
}

fn check_task_rectangle_animation(
    mut draw: impl FnMut(
        &WaylandServer,
        &smithay::output::WeakOutput,
    ) -> (Vec<u32>, bool, RenderElementStates),
) {
    use std::time::Instant;
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };

    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (360, 240), 1.5, (20, 30));
    let output = server.output_identity().unwrap();
    let mut app = TestClient::connect(&mut server);
    let window = Native::new(&app);
    let red = scene::solid(&app, (60, 40), 0xffff0000);
    window.map(&mut app, &mut server, &red);
    let id = window.id(&server, &app);
    server.place_window(&id, (40, 45).into());
    let mut shell = layer::Shell::new(&mut server);
    let (_registry, tasks) = Watcher::bind(&shell.client, 3);
    shell.client.sync(&mut server);
    shell.client.sync(&mut server);
    let handle = tasks.lock().unwrap().handles[0].clone();
    let dock = shell.layer(
        Layer::Top,
        (0, 12),
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        -1,
        KeyboardInteractivity::None,
    );
    let _green = dock.map(&mut shell, &mut server, (240, 12), 0xff00ff00);
    handle.set_rectangle(&dock.surface, 5, 2, 10, 8);
    handle.set_rectangle(&dock.surface, 145, 2, 14, 8);
    shell.client.sync(&mut server);
    dock.role.set_margin(0, 0, 18, 0);
    dock.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        server.state.minimize_destination(&id.surface),
        Some(Rectangle::new((165., 162.).into(), (14., 8.).into())),
    );

    server.enable_motion();
    let original = draw(&server, &output).0;
    handle.set_minimized();
    shell.client.sync(&mut server);
    assert!(server.window(&id).unwrap().is_minimized());
    assert!(server.window_under((50., 50.).into()).is_none());
    let callbacks = Arc::new(Mutex::new(Vec::new()));
    app.request_frame(&window.surface, 1, &callbacks);
    window.surface.commit();
    app.sync(&mut server);
    let now = Instant::now();
    assert!(server.advance_motion(now));
    assert_eq!(draw(&server, &output).0, original);
    assert!(server.advance_motion(now + Duration::from_millis(80)));
    let (shrinking, _, visibility) = draw(&server, &output);
    let shrinking = red_bounds(&shrinking);
    assert!(!shrinking.is_empty() && shrinking.size.w < 90 && shrinking.size.h < 60);
    assert!(Rectangle::new((130, 100).into(), (110, 96).into()).contains_rect(shrinking));
    assert!(
        server
            .capture_scene_frame_callbacks(Some(&output), &visibility)
            .is_empty()
    );

    handle.unset_minimized();
    shell.client.sync(&mut server);
    let (reversing, _, visibility) = draw(&server, &output);
    let reversing = red_bounds(&reversing);
    assert!(!reversing.is_empty());
    assert!((shrinking.loc.x - reversing.loc.x).abs() <= 1);
    assert!((shrinking.loc.y - reversing.loc.y).abs() <= 1);
    assert!((shrinking.size.w - reversing.size.w).abs() <= 1);
    assert!((shrinking.size.h - reversing.size.h).abs() <= 1);
    let center = (reversing.loc.to_f64() + reversing.size.to_f64().to_point().upscale(0.5))
        .to_logical(1.5)
        + smithay::utils::Point::from((20., 30.));
    let hit = server.window_under(center).unwrap();
    assert_eq!(hit.window, id);
    assert!((hit.position.x - 30.).abs() < 2. && (hit.position.y - 20.).abs() < 2.);
    assert!(server.window_under((50., 50.).into()).is_none());
    let (_pointer, pointer_events) = pointer::bind(&mut app, &mut server);
    server.pointer_motion(center, smithay::backend::input::InputTime::now());
    app.sync(&mut server);
    assert!(pointer::take(&pointer_events).iter().any(|event| {
        matches!(event, pointer::Event::Enter(_, x, y, _) if (*x - 30.).abs() < 2. && (*y - 20.).abs() < 2.)
    }));
    for batch in server.capture_scene_frame_callbacks(Some(&output), &visibility) {
        server.send_frame_callbacks(batch, Duration::from_millis(90));
    }
    app.sync(&mut server);
    assert_eq!(*callbacks.lock().unwrap(), [(1, 90)]);
    assert!(server.keyboard_focus().is_none());

    assert!(server.advance_motion(now + Duration::from_millis(90)));
    assert!(!server.advance_motion(now + Duration::from_secs(1)));
    assert_eq!(draw(&server, &output).0, original);

    handle.set_minimized();
    shell.client.sync(&mut server);
    assert!(server.advance_motion(now + Duration::from_secs(1)));
    assert!(!server.advance_motion(now + Duration::from_secs(2)));
    handle.unset_minimized();
    shell.client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().displayed_location(),
        Some((165., 162.).into())
    );
    assert!(red_bounds(&draw(&server, &output).0).is_empty());
    assert!(server.advance_motion(now + Duration::from_secs(2)));
    assert!(!server.advance_motion(now + Duration::from_secs(3)));
    assert_eq!(draw(&server, &output).0, original);

    handle.set_rectangle(&dock.surface, 0, 0, 0, 0);
    handle.set_minimized();
    shell.client.sync(&mut server);
    assert!(!server.advance_motion(now + Duration::from_secs(3)));
    assert!(red_bounds(&draw(&server, &output).0).is_empty());

    handle.unset_minimized();
    handle.set_rectangle(&dock.surface, 145, 2, 14, 8);
    shell.client.sync(&mut server);
    assert_eq!(draw(&server, &output).0, original);
    dock.role.destroy();
    dock.surface.destroy();
    shell.client.sync(&mut server);
    assert!(server.set_window_minimized(&id, true));
    assert!(!server.advance_motion(now + Duration::from_secs(3)));
}

fn red_bounds(pixels: &[u32]) -> Rectangle<i32, smithay::utils::Physical> {
    Rectangle::bounding_box(pixels.iter().enumerate().filter_map(|(index, color)| {
        (color & 0x00ff0000 != 0).then_some(((index % 360) as i32, (index / 360) as i32).into())
    }))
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
    let mut version1 = Watcher::with_version(&mut server, 1);
    let mut version2 = Watcher::with_version(&mut server, 2);
    handles[0].set_maximized();
    handles[0].set_maximized();
    watcher.sync(&mut server);
    assert_eq!(server.window(&first_id).unwrap().mode(), WindowMode::Normal);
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
    assert_eq!(server.window(&first_id).unwrap().mode(), WindowMode::Normal);
    handles[0].set_fullscreen(None);
    watcher.sync(&mut server);
    let _fullscreen_again = apply(&first, &mut app, &mut server, (12, 8));
    watcher.sync(&mut server);
    handles[0].unset_fullscreen();
    watcher.sync(&mut server);
    let _restored = apply(&first, &mut app, &mut server, (4, 2));
    watcher.sync(&mut server);
    assert_eq!(server.window(&first_id).unwrap().mode(), WindowMode::Normal);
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
fn shell_fullscreen_uses_the_windows_output_when_another_output_has_focus() {
    let mut server = server();
    let mut watcher = Watcher::new(&mut server);
    let left_output = watcher.output();
    let mut app = TestClient::connect(&mut server);
    let image = app.buffer(4, 2, wl_shm::Format::Xrgb8888);
    let left = Native::new(&app);
    left.map(&mut app, &mut server, &image);
    let left_id = left.id(&server, &app);
    assert!(server.place_window(&left_id, (0, 0).into()));

    let right_configuration = OutputConfiguration {
        size: (45, 30).into(),
        scale: 1.5,
        location: (20, 4).into(),
        ..server.output_configuration().unwrap()
    };
    let right_output = output::additional(&mut server, "DP-1", right_configuration);
    watcher.sync(&mut server);
    let right_resource = watcher.output();
    assert!(server.select_output(&right_output));
    let right = Native::new(&app);
    right.map(&mut app, &mut server, &image);
    let right_id = right.id(&server, &app);
    assert!(server.place_window(&right_id, (22, 6).into()));
    assert!(server.activate_window(&left_id));
    watcher.sync(&mut server);
    let handle = watcher.handles()[1].clone();
    assert_eq!(snapshot(&handle).outputs, [right_resource.id()]);

    handle.set_fullscreen(Some(&right_resource));
    watcher.sync(&mut server);
    app.sync(&mut server);
    let (_, size, states) = mode::latest(&right);
    assert_eq!(size, (30, 20));
    assert!(states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    let _fullscreen = apply(&right, &mut app, &mut server, size);
    watcher.sync(&mut server);
    let window = server.window(&right_id).unwrap();
    assert_eq!(window.location(), Some((20, 4).into()));
    assert_eq!(window.geometry().unwrap().size, size.into());
    assert_eq!(snapshot(&handle).states, [handle::State::Fullscreen as u32]);
    assert_eq!(server.keyboard_focus(), Some(&left_id));

    handle.unset_fullscreen();
    watcher.sync(&mut server);
    let _restored = apply(&right, &mut app, &mut server, (4, 2));
    handle.set_fullscreen(Some(&left_output));
    watcher.sync(&mut server);
    assert!(!server.window(&right_id).unwrap().is_changing_mode());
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
    assert!(server.replace_output(
        &server.output_identity().unwrap(),
        OutputDescription::nested(),
        configuration
    ));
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
    assert!(server.remove_output(&server.output_identity().unwrap()));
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
    let mut shell = super::layer::Shell::new(&mut server);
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
fn invalid_rectangles_isolate_the_offender() {
    let mut server = server();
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

#[test]
fn shell_dock_targets_retarget_live_parabolic_minimize_and_launch_from_app_icon() {
    use crate::wayland::{DockAppTarget, DockWindowTarget};
    use std::time::Instant;

    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (360, 240), 1.0, (10, 20));
    let output = server.output_identity().unwrap();
    server.enable_motion();

    server
        .set_shell_dock_targets(
            7,
            None,
            Vec::new(),
            vec![DockAppTarget {
                app_id: "kitty".into(),
                rect: Rectangle::new((160, 200).into(), (24, 24).into()),
            }],
        )
        .unwrap();

    // 1. Newly launched window matching Dock `apps` emerges from the Dock icon slot.
    let mut app = TestClient::connect(&mut server);
    let win = Native::new(&app);
    win.top.set_app_id("org.kovidgoyal.kitty".into());
    let red = scene::solid(&app, (80, 50), 0xffff0000);
    win.map(&mut app, &mut server, &red);
    let id = win.id(&server, &app);
    server.place_window(&id, (40, 50).into());
    assert_eq!(
        server.window(&id).unwrap().displayed_location(),
        Some((170., 220.).into()),
        "new window must start its launch pop-out at the registered Dock app icon"
    );
    let mut canvas = scene::Canvas::new((360, 240), (10, 20), 1.0);
    let row_red_width = |pixels: &[u32], y: i32| -> usize {
        let row = &pixels[(y as usize * 360)..((y as usize + 1) * 360)];
        row.iter().filter(|&&c| c & 0x00ff0000 != 0).count()
    };
    let t0 = Instant::now();
    assert!(server.advance_motion(t0));
    assert!(server.advance_motion(t0 + Duration::from_millis(45)));
    let launch_pixels = canvas.render_on(&server, Some(&output)).0;
    let launch_box = red_bounds(&launch_pixels);
    assert!(!launch_box.is_empty());
    let launch_crown_w = row_red_width(&launch_pixels, launch_box.loc.y + 1);
    let launch_snout_w = row_red_width(&launch_pixels, launch_box.loc.y + launch_box.size.h - 2);
    assert!(
        launch_crown_w > launch_snout_w + 12,
        "genie launch must fan out wide at the crown ({launch_crown_w}) while tethered narrow at the Dock ({launch_snout_w})"
    );
    assert!(!server.advance_motion(t0 + Duration::from_secs(2)));
    let _ = canvas.render_on(&server, Some(&output));

    // 2. Minimize warps into a narrow Dock-facing funnel and live-tracks a moving Dock icon.
    let mapping_order = server.window(&id).unwrap().mapping_order().unwrap();
    server
        .set_shell_dock_targets(
            7,
            Some("afar-nested-0"),
            vec![DockWindowTarget {
                mapping_order,
                rect: Rectangle::new((40, 205).into(), (24, 24).into()),
            }],
            Vec::new(),
        )
        .unwrap();
    assert!(server.set_window_minimized(&id, true));
    let t1 = t0 + Duration::from_secs(3);
    assert!(server.advance_motion(t1));
    assert!(server.advance_motion(t1 + Duration::from_millis(35)));
    let suck_pixels = canvas.render_on(&server, Some(&output)).0;
    let left_flight = red_bounds(&suck_pixels);
    assert!(!left_flight.is_empty());
    let suck_crown_w = row_red_width(&suck_pixels, left_flight.loc.y + 1);
    let suck_snout_w = row_red_width(&suck_pixels, left_flight.loc.y + left_flight.size.h - 2);
    assert!(
        suck_crown_w > suck_snout_w + 15,
        "genie minimize must pinch the Dock-facing snout ({suck_snout_w}) narrower than the trailing crown ({suck_crown_w})"
    );

    // Shift Dock icon far to the right while the window is still minimizing!
    server
        .set_shell_dock_targets(
            7,
            Some("afar-nested-0"),
            vec![DockWindowTarget {
                mapping_order,
                rect: Rectangle::new((310, 205).into(), (24, 24).into()),
            }],
            Vec::new(),
        )
        .unwrap();
    assert!(server.advance_motion(t1 + Duration::from_millis(95)));
    let right_flight = red_bounds(&canvas.render_on(&server, Some(&output)).0);
    assert!(
        !right_flight.is_empty() && right_flight.loc.x > left_flight.loc.x + 80,
        "parabolic minimize must dynamically track a shifted Dock icon"
    );
    assert!(!server.advance_motion(t1 + Duration::from_secs(2)));

    // 3. Disconnecting the shell connection clears its Dock targets.
    server.retain_shell_dock_connections(|conn| conn != 7);
    assert!(server.state.minimize_destination(&id.surface).is_none());
}

#[test]
fn dock_styles_and_left_right_orientations_render_distinct_silhouettes() {
    use crate::wayland::{Animations, DockAnimation, DockWindowTarget};
    use std::time::Instant;

    let col_red_height = |pixels: &[u32], x: i32| -> usize {
        (0..240)
            .filter(|&y| pixels[y * 360 + x as usize] & 0x00ff0000 != 0)
            .count()
    };

    // 1. Left & Right dock edges orient horizontal Genie pinch toward the Dock side.
    for (label, dock_rect, dock_on_left) in [
        ("left", Rectangle::new((4, 80).into(), (24, 24).into()), true),
        ("right", Rectangle::new((330, 80).into(), (24, 24).into()), false),
    ] {
        let mut server = WaylandServer::new().unwrap();
        mode::output(&mut server, (360, 240), 1.0, (0, 0));
        server.enable_motion();
        let mut app = TestClient::connect(&mut server);
        let win = Native::new(&app);
        let red = scene::solid(&app, (120, 90), 0xffff0000);
        win.map(&mut app, &mut server, &red);
        let id = win.id(&server, &app);
        server.place_window(&id, (110, 60).into());
        let mapping_order = server.window(&id).unwrap().mapping_order().unwrap();
        server
            .set_shell_dock_targets(
                9,
                None,
                vec![DockWindowTarget {
                    mapping_order,
                    rect: dock_rect,
                }],
                Vec::new(),
            )
            .unwrap();
        let mut canvas = scene::Canvas::new((360, 240), (0, 0), 1.0);
        let t0 = Instant::now();
        assert!(server.advance_motion(t0));
        assert!(!server.advance_motion(t0 + Duration::from_secs(2)));
        let _ = canvas.render_on(&server, None);

        assert!(server.set_window_minimized(&id, true));
        let t1 = t0 + Duration::from_secs(3);
        assert!(server.advance_motion(t1));
        assert!(server.advance_motion(t1 + Duration::from_millis(40)));
        let pixels = canvas.render_on(&server, None).0;
        let bounds = red_bounds(&pixels);
        assert!(!bounds.is_empty(), "{label} dock frame must be visible");
        let left_h = col_red_height(&pixels, bounds.loc.x + 1);
        let right_h = col_red_height(&pixels, bounds.loc.x + bounds.size.w - 2);
        if dock_on_left {
            assert!(
                right_h > left_h + 15,
                "{label} dock must pinch left snout ({left_h}) narrower than right crown ({right_h})"
            );
        } else {
            assert!(
                left_h > right_h + 15,
                "{label} dock must pinch right snout ({right_h}) narrower than left crown ({left_h})"
            );
        }
    }

    // 2. Every DockAnimation style minimizes and restores cleanly with live rendered pixels.
    let mut now = Instant::now();
    for style in [
        DockAnimation::Genie,
        DockAnimation::Scale,
        DockAnimation::Card,
        DockAnimation::Suck,
        DockAnimation::Fold,
        DockAnimation::Vortex,
    ] {
        let mut server = WaylandServer::new().unwrap();
        mode::output(&mut server, (360, 240), 1.0, (0, 0));
        server.enable_motion();
        server.set_animations(Animations::new(true, 1.0).unwrap().with_dock(style));
        let mut app = TestClient::connect(&mut server);
        let win = Native::new(&app);
        let red = scene::solid(&app, (100, 80), 0xffff0000);
        win.map(&mut app, &mut server, &red);
        let id = win.id(&server, &app);
        server.place_window(&id, (120, 40).into());
        let mapping_order = server.window(&id).unwrap().mapping_order().unwrap();
        server
            .set_shell_dock_targets(
                9,
                None,
                vec![DockWindowTarget {
                    mapping_order,
                    rect: Rectangle::new((220, 204).into(), (24, 24).into()),
                }],
                Vec::new(),
            )
            .unwrap();
        let mut canvas = scene::Canvas::new((360, 240), (0, 0), 1.0);
        assert!(server.advance_motion(now));
        assert!(!server.advance_motion(now + Duration::from_secs(2)));
        let original = canvas.render_on(&server, None).0;

        assert!(server.set_window_minimized(&id, true));
        now += Duration::from_secs(3);
        assert!(server.advance_motion(now));
        assert!(server.advance_motion(now + Duration::from_millis(35)));
        let min_bounds = red_bounds(&canvas.render_on(&server, None).0);
        assert!(!min_bounds.is_empty(), "{style:?} minimize produced empty frame");

        // Reversing mid-flight restores smoothly back to the full window.
        assert!(server.set_window_minimized(&id, false));
        now += Duration::from_millis(45);
        assert!(server.advance_motion(now));
        let restore_bounds = red_bounds(&canvas.render_on(&server, None).0);
        assert!(!restore_bounds.is_empty(), "{style:?} restore produced empty frame");

        now += Duration::from_secs(2);
        assert!(!server.advance_motion(now));
        assert_eq!(canvas.render_on(&server, None).0, original);
    }
}
