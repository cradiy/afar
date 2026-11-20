use super::scene::Canvas;
use super::*;
use crate::wayland::tests::idle::{Event, Observer};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1 as manager, zwp_idle_inhibitor_v1 as inhibitor,
};

type Globals = Arc<Mutex<Option<manager::ZwpIdleInhibitManagerV1>>>;
impl Dispatch<wl_registry::WlRegistry, Globals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &Globals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_idle_inhibit_manager_v1"
        {
            assert_eq!(version, 1);
            *globals.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: manager::ZwpIdleInhibitManagerV1);
delegate_noop!(Probe: inhibitor::ZwpIdleInhibitorV1);

fn bind_manager(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> manager::ZwpIdleInhibitManagerV1 {
    let globals = Globals::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(server);
    globals.lock().unwrap().take().unwrap()
}
fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 4).into(),
        refresh_millihertz: 0,
        scale: 1.,
        location: (0, 0).into(),
    }
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    server
}
fn solid(client: &TestClient, size: (i32, i32), color: u32) -> TestBuffer {
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![color; (size.0 * size.1) as usize]);
    buffer
}
fn app(server: &mut WaylandServer, color: u32) -> (TestClient, Native, TestBuffer, WindowId) {
    let mut client = TestClient::connect(server);
    let native = Native::new(&client);
    let buffer = solid(&client, (8, 4), color);
    native.map(&mut client, server, &buffer);
    let id = native.id(server, &client);
    server.place_window(&id, (0, 0).into());
    (client, native, buffer, id)
}
fn present(server: &mut WaylandServer, canvas: &mut Canvas) -> Vec<u32> {
    let (pixels, _, states) = canvas.render(server);
    if let Some(visibility) =
        server.capture_scene_visibility(&server.output_identity().unwrap(), &states)
    {
        server.present_scene_visibility(visibility);
    }
    server.flush().unwrap();
    pixels
}
fn activity(server: &mut WaylandServer, observer: &mut Observer) -> Vec<(u32, Event)> {
    server.notify_seat_activity();
    observer.sync(server);
    let mut events = observer.take();
    events.sort_by_key(|(tag, _)| *tag);
    events
}

#[test]
fn minimized_visibility_and_a_late_pre_minimize_frame_cannot_keep_idle_inhibited() {
    let mut server = server();
    let (mut client, native, _buffer, id) = app(&mut server, 0xffff0000);
    let manager = bind_manager(&mut client, &mut server);
    let _inhibitor = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    client.sync(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    let (_, _, states) = canvas.render(&server);
    let displayed = server
        .capture_scene_visibility(&server.output_identity().unwrap(), &states)
        .unwrap();
    let stale = server
        .capture_scene_visibility(&server.output_identity().unwrap(), &states)
        .unwrap();
    server.present_scene_visibility(displayed);
    server.flush().unwrap();
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(0, false, 0, 0);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    server.set_window_minimized(&id, true);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    server.set_window_minimized(&id, false);
    server.present_scene_visibility(stale);
    assert_eq!(
        activity(&mut server, &mut observer),
        [(0, Event::Resumed), (0, Event::Idle)]
    );
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
}

#[test]
fn presented_visibility_counts_inhibitors_without_resuming_already_idle_observers() {
    let mut server = server();
    let (mut client, native, _buffer, _) = app(&mut server, 0xffff0000);
    let manager = bind_manager(&mut client, &mut server);
    let first = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    let last = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    manager.destroy();
    client.sync(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(present(&mut server, &mut canvas), [0xffff0000; 32]);
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(0, false, 0, 0);
    let _input = observer.watch(0, true, 1, 1);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(1, Event::Idle)]);
    first.destroy();
    client.sync(&mut server);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());

    let (mut cover_client, cover, _cover_buffer, _) = app(&mut server, 0xff0000ff);
    assert_eq!(present(&mut server, &mut canvas), [0xff0000ff; 32]);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    cover.surface.attach(None, 0, 0);
    cover.surface.commit();
    cover_client.sync(&mut server);
    assert_eq!(present(&mut server, &mut canvas), [0xffff0000; 32]);
    observer.sync(&mut server);
    assert!(
        observer.take().is_empty(),
        "a late inhibitor must not undo idling"
    );
    assert_eq!(
        activity(&mut server, &mut observer),
        [(0, Event::Resumed), (1, Event::Resumed), (1, Event::Idle),]
    );
    last.destroy();
    client.sync(&mut server);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
}

#[test]
fn a_subsurface_must_itself_be_visible_and_mapped_to_inhibit() {
    let mut server = server();
    let (mut client, native, _buffer, _) = app(&mut server, 0xffff0000);
    let child = client.create_surface();
    let role = client.subsurface(&child, &native.surface);
    role.set_position(10, 0);
    let child_buffer = solid(&client, (2, 1), 0xff0000ff);
    child_buffer.attach(&child);
    child.commit();
    native.surface.commit();
    let manager = bind_manager(&mut client, &mut server);
    let _inhibitor = manager.create_inhibitor(&child, &client.queue.handle(), ());
    client.sync(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    assert_eq!(present(&mut server, &mut canvas), [0xffff0000; 32]);
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(0, false, 0, 0);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    role.set_position(2, 0);
    native.surface.commit();
    client.sync(&mut server);
    let mut expected = [0xffff0000; 32];
    expected[2..4].fill(0xff0000ff);
    assert_eq!(present(&mut server, &mut canvas), expected);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
    child.attach(None, 0, 0);
    child.commit();
    native.surface.commit();
    client.sync(&mut server);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    assert_eq!(present(&mut server, &mut canvas), [0xffff0000; 32]);
}

#[test]
fn old_visibility_and_frame_callbacks_cannot_cross_a_window_remap() {
    let mut server = server();
    let (mut client, native, buffer, id) = app(&mut server, 0xffff0000);
    let manager = bind_manager(&mut client, &mut server);
    let _inhibitor = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    let done = Arc::new(AtomicBool::new(false));
    native.surface.frame(&client.queue.handle(), done.clone());
    native.surface.commit();
    client.sync(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    let (_, _, states) = canvas.render(&server);
    let stale = server
        .capture_scene_visibility(&server.output_identity().unwrap(), &states)
        .unwrap();
    let callbacks = server.capture_scene_frame_callbacks(None, &states);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    native.map(&mut client, &mut server, &buffer);
    server.place_window(&id, (0, 0).into());
    server.present_scene_visibility(stale);
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(0, false, 0, 0);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    assert_eq!(
        callbacks
            .into_iter()
            .map(|batch| { server.send_frame_callbacks(batch, Duration::from_millis(1)) })
            .sum::<usize>(),
        0
    );
    client.sync(&mut server);
    assert!(!done.load(Ordering::Relaxed));
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
    canvas.draw_frame(&mut server);
    client.sync(&mut server);
    assert!(done.load(Ordering::Relaxed));
}

#[test]
fn replaced_outputs_locking_and_client_loss_retire_inhibition() {
    let mut server = server();
    server.enable_session_lock();
    let (mut client, native, _buffer, _) = app(&mut server, 0xffff0000);
    let manager = bind_manager(&mut client, &mut server);
    let inhibitor = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    client.sync(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    let (_, _, states) = canvas.render(&server);
    let stale = server
        .capture_scene_visibility(&server.output_identity().unwrap(), &states)
        .unwrap();
    let old_output = server.state.outputs.focused().unwrap().output.downgrade();
    present(&mut server, &mut canvas);
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(0, false, 0, 0);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    server.remove_output(&server.output_identity().unwrap());
    server.publish_output(OutputDescription::nested(), configuration());
    server.present_scene_visibility(stale);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    assert!(old_output.upgrade().is_none());
    server.confirm_removed_output_lock(&old_output);
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);

    server.set_input_active(false);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    server.set_input_active(true);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);

    let mut locker = session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    assert!(
        server.session_locked(),
        "inhibition must not veto an explicit lock"
    );
    assert_eq!(present(&mut server, &mut canvas), [0xff00ff00; 32]);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    locker.unlock(&mut server);
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
    native.surface.destroy();
    client.sync(&mut server);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    inhibitor.destroy();
    client.sync(&mut server);
    client.disconnect(&mut server);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());

    let (mut client, native, _buffer, _) = app(&mut server, 0xff0000ff);
    let manager = bind_manager(&mut client, &mut server);
    let _inhibitor = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    client.sync(&mut server);
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
    client.disconnect(&mut server);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
}

#[test]
fn powering_off_discards_visibility_until_a_fresh_scene_is_presented() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_power();
    server.publish_output(OutputDescription::nested(), configuration());
    let (mut client, native, _buffer, _) = app(&mut server, 0xffff0000);
    let manager = bind_manager(&mut client, &mut server);
    let _inhibitor = manager.create_inhibitor(&native.surface, &client.queue.handle(), ());
    client.sync(&mut server);
    let mut canvas = Canvas::new((8, 4), (0, 0), 1.);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    present(&mut server, &mut canvas);
    let mut observer = Observer::new(&mut server);
    let _normal = observer.watch(0, false, 0, 0);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    server.set_output_powered(&server.output_identity().unwrap(), false);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    server.set_output_powered(&server.output_identity().unwrap(), true);
    assert_eq!(
        activity(&mut server, &mut observer),
        [(0, Event::Resumed), (0, Event::Idle)]
    );
    present(&mut server, &mut canvas);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
}

#[test]
fn two_outputs_preserve_independent_inhibition_and_reject_old_visibility_after_power_cycles() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_power();
    server.publish_output(OutputDescription::nested(), configuration());
    let first = server.output_identity().unwrap();
    let second = output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            location: (8, 0).into(),
            ..configuration()
        },
    );
    server.set_output_powered(&first, true);
    server.set_output_powered(&second, true);
    let (mut left, left_native, _left_buffer, _) = app(&mut server, 0xffff0000);
    let left_manager = bind_manager(&mut left, &mut server);
    let _left_inhibitor =
        left_manager.create_inhibitor(&left_native.surface, &left.queue.handle(), ());
    left.sync(&mut server);
    server.state.outputs.focus(&second);
    let (mut right, right_native, _right_buffer, right_id) = app(&mut server, 0xff00ff00);
    server.place_window(&right_id, (8, 0).into());
    let right_manager = bind_manager(&mut right, &mut server);
    let _right_inhibitor =
        right_manager.create_inhibitor(&right_native.surface, &right.queue.handle(), ());
    right.sync(&mut server);

    let mut left_canvas = Canvas::new((8, 4), (0, 0), 1.);
    let mut right_canvas = Canvas::new((8, 4), (8, 0), 1.);
    let (_, _, states) = left_canvas.render(&server);
    let left_frame = server.capture_scene_visibility(&first, &states).unwrap();
    let stale_left = server.capture_scene_visibility(&first, &states).unwrap();
    let (_, _, states) = right_canvas.render(&server);
    let right_frame = server.capture_scene_visibility(&second, &states).unwrap();
    server.present_scene_visibility(right_frame);
    server.present_scene_visibility(left_frame);
    let mut observer = Observer::new(&mut server);
    let _notification = observer.watch(0, false, 0, 0);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());

    // A dark or covered second head must not erase the first head's visible inhibitor.
    server.set_output_powered(&second, false);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    server.set_output_powered(&second, true);
    let (_cover_client, _cover, _cover_buffer, cover) = app(&mut server, 0xff0000ff);
    server.place_window(&cover, (8, 0).into());
    let (_, _, states) = right_canvas.render(&server);
    let covered = server.capture_scene_visibility(&second, &states).unwrap();
    server.present_scene_visibility(covered);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());

    server.set_output_powered(&first, false);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(0, Event::Idle)]);
    server.set_output_powered(&first, true);
    server.present_scene_visibility(stale_left);
    assert_eq!(
        activity(&mut server, &mut observer),
        [(0, Event::Resumed), (0, Event::Idle)]
    );
    let (_, _, states) = left_canvas.render(&server);
    let fresh = server.capture_scene_visibility(&first, &states).unwrap();
    server.present_scene_visibility(fresh);
    assert_eq!(activity(&mut server, &mut observer), [(0, Event::Resumed)]);
}
