use super::*;
use crate::wayland::{
    WindowMode, WindowModeAction,
    tests::{foreign_toplevel, toplevel_management},
};
use smithay::backend::input::{ButtonState, InputTime};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::State as TaskState;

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

fn app(
    client: &mut TestClient,
    server: &mut WaylandServer,
    size: (i32, i32),
    color: u32,
) -> (Native, TestBuffer, WindowId) {
    let native = Native::new(client);
    let image = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &vec![color; (size.0 * size.1) as usize]);
    native.map(client, server, &image);
    let id = native.id(server, client);
    server.place_window(&id, (0, 0).into());
    (native, image, id)
}

#[test]
fn minimization_preserves_mapping_and_fullscreen_but_retires_visibility_and_old_frame_boundaries() {
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (_lower, _blue, lower_id) = app(&mut client, &mut server, (12, 8), 0xff0000ff);
    let (native, _red, id) = app(&mut client, &mut server, (4, 2), 0xffff0000);
    server.activate_window(&id);
    server.change_window_mode(&id, WindowModeAction::ToggleFullscreen);
    client.sync(&mut server);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    let location = server.window(&id).unwrap().location();
    let mut list = foreign_toplevel::Watcher::new(&mut server);
    let identity = foreign_toplevel::metadata(&list.handles()[1]).identifier;
    let mut tasks = toplevel_management::Watcher::new(&mut server);
    let output = tasks.output();
    tasks.sync(&mut server);
    let handle = tasks.handles()[1].clone();
    assert_eq!(
        toplevel_management::snapshot(&handle).outputs,
        [output.id()]
    );
    let first = Arc::new(AtomicBool::new(false));
    native.surface.frame(&client.queue.handle(), first.clone());
    native.surface.commit();
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((12, 8), (0, 0), 1.);
    let (pixels, _, states) = canvas.render(&server);
    assert_eq!(pixels[0], 0xff000000);
    assert_eq!(pixels[3 * 12 + 4], 0xffff0000);
    let stale = server.capture_scene_frame_callbacks(None, &states);
    let log = toplevel_management::events(&handle);
    let before = log.lock().unwrap().snapshots.len();
    native.top.set_minimized();
    client.sync(&mut server);
    tasks.sync(&mut server);
    list.sync(&mut server);
    let window = server.window(&id).unwrap();
    assert!(window.is_mapped() && window.is_minimized());
    assert_eq!(window.location(), location);
    assert_eq!(window.mode(), WindowMode::Fullscreen);
    assert!(server.keyboard_focus().is_none());
    assert!(!server.set_keyboard_focus(Some(&id)));
    {
        let log = log.lock().unwrap();
        let [minimized] = &log.snapshots[before..] else {
            panic!("minimizing the focused window must publish one completed snapshot");
        };
        assert_eq!(
            minimized.states,
            [TaskState::Minimized as u32, TaskState::Fullscreen as u32]
        );
        assert!(minimized.outputs.is_empty());
    }
    assert_eq!(
        foreign_toplevel::metadata(&list.handles()[1]).identifier,
        identity
    );
    assert!(
        !foreign_toplevel::events(&list.handles()[1])
            .lock()
            .unwrap()
            .events
            .contains(&foreign_toplevel::Event::Closed)
    );
    assert_eq!(canvas.draw(&server).0, [0xff0000ff; 96]);
    server.pointer_motion((4.5, 3.5).into(), InputTime::now());
    assert_eq!(
        server.window_under((4.5, 3.5).into()).unwrap().window,
        lower_id
    );
    let late = Arc::new(AtomicBool::new(false));
    native.surface.frame(&client.queue.handle(), late.clone());
    native.surface.commit();
    client.sync(&mut server);
    let (_, _, hidden) = canvas.render(&server);
    assert!(
        server
            .capture_scene_frame_callbacks(None, &hidden)
            .is_empty()
    );
    handle.unset_minimized();
    tasks.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_minimized());
    assert!(
        server.keyboard_focus().is_none(),
        "restoring alone does not grant focus"
    );
    assert_eq!(
        toplevel_management::snapshot(&handle).states,
        [TaskState::Fullscreen as u32]
    );
    for callbacks in stale {
        assert_eq!(
            server.send_frame_callbacks(callbacks, Duration::from_secs(1)),
            0
        );
    }
    client.sync(&mut server);
    assert!(!first.load(Ordering::Relaxed) && !late.load(Ordering::Relaxed));
    let (_, _, current) = canvas.render(&server);
    let mut delivered = 0;
    for callbacks in server.capture_scene_frame_callbacks(None, &current) {
        delivered += server.send_frame_callbacks(callbacks, Duration::from_secs(2));
    }
    assert_eq!(delivered, 2);
    client.sync(&mut server);
    assert!(first.load(Ordering::Relaxed) && late.load(Ordering::Relaxed));
    handle.set_minimized();
    assert!(server.activate_window(&lower_id));
    tasks.sync(&mut server);
    let previous = tasks.handles()[0].clone();
    assert_eq!(
        toplevel_management::snapshot(&previous).states,
        [TaskState::Activated as u32]
    );
    let before = log.lock().unwrap().snapshots.len();
    handle.activate(tasks.client.probe.seat.as_ref().unwrap());
    tasks.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&id));
    assert!(!server.window(&id).unwrap().is_minimized());
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    assert!(toplevel_management::snapshot(&previous).states.is_empty());
    let log = log.lock().unwrap();
    let [restored] = &log.snapshots[before..] else {
        panic!("activation must publish restored visibility and focus together");
    };
    assert_eq!(
        restored.states,
        [TaskState::Activated as u32, TaskState::Fullscreen as u32]
    );
    assert_eq!(restored.outputs, [output.id()]);
    assert!(!log.events.contains(&toplevel_management::Event::Closed));
}

#[test]
fn inherited_minimization_preserves_independent_children_and_reparents_without_stale_hidden_state()
{
    let mut server = server();
    let mut client = TestClient::connect(&mut server);
    let (parent, _a, parent_id) = app(&mut client, &mut server, (4, 2), 0xffff0000);
    let (child, _b, child_id) = app(&mut client, &mut server, (4, 2), 0xff00ff00);
    child.top.set_parent(Some(&parent.top));
    let (grandchild, _c, grand_id) = app(&mut client, &mut server, (4, 2), 0xff0000ff);
    grandchild.top.set_parent(Some(&child.top));
    client.sync(&mut server);
    assert!(server.set_window_minimized(&child_id, true));
    assert!(server.set_window_minimized(&parent_id, true));
    assert!(server.set_window_minimized(&parent_id, false));
    assert!(!server.window(&parent_id).unwrap().is_minimized());
    assert!(server.window(&child_id).unwrap().is_minimized());
    assert!(server.window(&grand_id).unwrap().is_minimized());
    assert!(server.activate_window(&grand_id));
    assert!(!server.window(&child_id).unwrap().is_minimized());
    assert!(!server.window(&grand_id).unwrap().is_minimized());
    assert!(server.set_window_minimized(&parent_id, true));
    child.top.set_parent(None);
    client.sync(&mut server);
    assert!(!server.window(&child_id).unwrap().is_minimized());
    assert!(!server.window(&grand_id).unwrap().is_minimized());
    child.top.set_parent(Some(&parent.top));
    client.sync(&mut server);
    assert!(server.window(&child_id).unwrap().is_minimized());
    assert!(server.window(&grand_id).unwrap().is_minimized());
    parent.surface.destroy();
    client.sync(&mut server);
    assert!(!server.window(&child_id).unwrap().is_minimized());
    assert!(!server.window(&grand_id).unwrap().is_minimized());
    assert!(server.window(&child_id).unwrap().parent().is_none());
    server.set_window_minimized(&child_id, true);
    server.remove_output(&server.output_identity().unwrap());
    assert!(server.window(&child_id).unwrap().is_minimized());
    child.surface.attach(None, 0, 0);
    child.surface.commit();
    client.sync(&mut server);
    let image = client.buffer(4, 2, wl_shm::Format::Xrgb8888);
    child.map(&mut client, &mut server, &image);
    assert!(!server.window(&child_id).unwrap().is_minimized());
    assert!(!server.window(&grand_id).unwrap().is_minimized());
}

#[test]
fn minimizing_an_interactive_window_cancels_pointer_and_touch_without_orphan_releases() {
    let mut server = server();
    server.state.set_touch_available(true);
    let mut lower = TestClient::connect(&mut server);
    let (_lower, _blue, _) = app(&mut lower, &mut server, (4, 2), 0xff0000ff);
    let (_pointer_b, pointer_b) = pointer::bind(&mut lower, &mut server);
    let (_touch_b, touch_b) = touch::bind(&mut lower, &mut server);
    let mut client = TestClient::connect(&mut server);
    let (native, _red, id) = app(&mut client, &mut server, (4, 2), 0xffff0000);
    let (_pointer, pe) = pointer::bind(&mut client, &mut server);
    let (_touch, te) = touch::bind(&mut client, &mut server);
    server.activate_window(&id);
    server.pointer_motion((1., 1.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    let serial = pointer::take(&pe)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Button(
                _,
                wayland_client::protocol::wl_pointer::ButtonState::Pressed,
                serial,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    assert!(server.pointer_grabbed());
    touch::down(&mut server, 0, 1., 1.);
    server.state.touch_frame();
    client.sync(&mut server);
    touch::take(&te);
    pointer::take(&pe);
    native.top.set_minimized();
    client.sync(&mut server);
    lower.sync(&mut server);
    assert!(!server.pointer_grabbed() && !server.touch_grabbed());
    assert_eq!(touch::take(&te), [touch::Event::Cancel]);
    server.activate_window(&id);
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    touch::up(&mut server, 0);
    server.state.touch_frame();
    client.sync(&mut server);
    lower.sync(&mut server);
    assert!(
        !pointer::take(&pe)
            .iter()
            .any(|event| matches!(event, pointer::Event::Button(..)))
    );
    assert!(
        !pointer::take(&pointer_b)
            .iter()
            .any(|event| matches!(event, pointer::Event::Button(..)))
    );
    assert!(touch::take(&te).is_empty() && touch::take(&touch_b).is_empty());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    assert_eq!(
        pointer::take(&pe)
            .iter()
            .filter(|event| matches!(event, pointer::Event::Button(..)))
            .count(),
        2
    );
}
