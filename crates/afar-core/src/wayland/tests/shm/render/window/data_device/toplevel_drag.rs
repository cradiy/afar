use super::*;
use smithay::backend::input::KeyState;
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1 as Manager},
    xdg_toplevel_drag_v1::{self, XdgToplevelDragV1 as Drag},
};
use wl_data_device_manager::DndAction as Action;

type DragGlobals = Arc<Mutex<Option<Manager>>>;
impl Dispatch<wl_registry::WlRegistry, DragGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &DragGlobals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "xdg_toplevel_drag_manager_v1"
        {
            assert_eq!(version, 1);
            *data.lock().unwrap() = Some(registry.bind(name, 1, qh, ()));
        }
    }
}
delegate_noop!(Probe: Manager);
delegate_noop!(Probe: Drag);

fn bind(app: &mut App, server: &mut WaylandServer) -> Manager {
    let globals = DragGlobals::default();
    app.client
        .connection
        .display()
        .get_registry(&app.client.queue.handle(), globals.clone());
    app.client.sync(server);
    globals.lock().unwrap().clone().unwrap()
}
fn setup() -> (WaylandServer, App, Manager) {
    let mut server = server();
    server.enable_toplevel_drag();
    let mut app = App::new(&mut server, (0, 0));
    let manager = bind(&mut app, &mut server);
    (server, app, manager)
}
fn role(app: &App, manager: &Manager, source: &wl_data_source::WlDataSource) -> Drag {
    manager.get_xdg_toplevel_drag(source, &app.client.queue.handle(), ())
}
fn position(server: &WaylandServer, id: &WindowId) -> (i32, i32) {
    server.window(id).unwrap().location().unwrap().into()
}
fn escape(server: &mut WaylandServer) {
    for state in [KeyState::Pressed, KeyState::Released] {
        keyboard::key(server, 1, state, 10);
    }
}

#[test]
fn attached_windows_move_over_targets_without_intercepting_offers_and_transfer_after_drop() {
    let (mut server, mut a, manager) = setup();
    let mut b = App::new(&mut server, (12, 0));
    a.focus(&mut server);
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Move);
    let drag = role(&a, &manager, &source);
    drag.attach(&a.native.top, 300, 200);
    manager.destroy();
    start(&mut a, &mut server, Some(&source), None);
    assert!(
        a.log.lock().unwrap().entered.is_none(),
        "the dragged window became its own target"
    );
    motion(&mut server, (13.5, 0.5));
    b.client.sync(&mut server);
    assert_eq!(position(&server, &a.id), (13, 0));
    assert_eq!(
        server.window_under((13.5, 0.5).into()).unwrap().window,
        a.id
    );
    let (serial, offer) = dropped_offer(&b);
    offer.accept(serial, Some("text/plain".into()));
    offer.set_actions(Action::Move, Action::Move);
    b.client.sync(&mut server);
    release(&mut server);
    a.client.sync(&mut server);
    b.client.sync(&mut server);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    assert_eq!(b.log.lock().unwrap().drops, 1);
    assert_eq!(position(&server, &a.id), (13, 0));
    drag.destroy();
    let mut reader = receive(&offer, "text/plain");
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let (_, fd) = log.lock().unwrap().sends.pop().unwrap();
    File::from(fd).write_all(b"detached contents").unwrap();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"detached contents");
    offer.finish();
    b.client.sync(&mut server);
    a.client.sync(&mut server);
    let log = log.lock().unwrap();
    assert_eq!((log.dropped, log.finished, log.cancelled), (1, 1, 0));
    assert_eq!(server.keyboard_focus(), Some(&a.id));
}

#[test]
fn unaccepted_targets_do_not_receive_drop_but_attached_windows_can_be_placed() {
    for background in [false, true] {
        let (mut server, mut a, manager) = setup();
        let mut b = App::new(&mut server, (12, 0));
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy | Action::Move);
        let drag = role(&a, &manager, &source);
        drag.attach(&a.native.top, 0, 0);
        start(&mut a, &mut server, Some(&source), None);
        motion(
            &mut server,
            if background {
                (40.5, 20.5)
            } else {
                (12.5, 0.5)
            },
        );
        b.client.sync(&mut server);
        let old = (!background).then(|| dropped_offer(&b).1);
        if let Some(offer) = &old {
            // Selecting Move without accepting a MIME must not authorize a
            // transfer or cause the source to delete detached contents.
            offer.set_actions(Action::Move, Action::Move);
            b.client.sync(&mut server);
            a.client.sync(&mut server);
            assert_eq!(log.lock().unwrap().actions.last(), Some(&Action::Move));
        }
        release(&mut server);
        a.client.sync(&mut server);
        b.client.sync(&mut server);
        assert_eq!(b.log.lock().unwrap().drops, 0);
        {
            let log = log.lock().unwrap();
            assert_eq!((log.dropped, log.finished, log.cancelled), (1, 1, 0));
            assert_eq!(log.actions.last(), Some(&Action::None));
        }
        if let Some(old) = old {
            let mut reader = receive(&old, "text/plain");
            b.client.sync(&mut server);
            a.client.sync(&mut server);
            assert!(log.lock().unwrap().sends.is_empty());
            assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        }
        assert!(!server.window_interacting());
        drag.destroy();
        a.client.sync(&mut server);
    }
}

#[test]
fn newly_attached_windows_keep_geometry_offsets_and_survive_origin_unmap_or_destruction() {
    for destroy in [false, true] {
        let (mut server, mut a, manager) = setup();
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        let drag = role(&a, &manager, &source);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (25., 12.));
        let detached = Native::new(&a.client);
        drag.attach(&detached.top, 2, 1);
        let serial = detached.initial(&mut a.client, &mut server);
        assert!(
            !server.window_interacting(),
            "an empty initial commit mapped the attachment"
        );
        let image = a.client.buffer(10, 5, wl_shm::Format::Xrgb8888);
        write_pixels(&image.file, 0, &[0xff123456; 50]);
        detached.xdg.ack_configure(serial);
        detached.xdg.set_window_geometry(1, 1, 8, 3);
        image.attach(&detached.surface);
        detached.surface.commit();
        a.client.sync(&mut server);
        let id = detached.id(&server, &a.client);
        assert_eq!(position(&server, &id), (23, 11));
        assert_eq!(
            server.window(&id).unwrap().geometry().unwrap().loc,
            (1, 1).into()
        );
        if destroy {
            a.native.destroy();
        } else {
            a.native.surface.attach(None, 0, 0);
            a.native.surface.commit();
        }
        a.client.sync(&mut server);
        motion(&mut server, (30., 18.));
        assert!(server.pointer_grabbed());
        assert_eq!(position(&server, &id), (28, 17));
        release(&mut server);
        a.client.sync(&mut server);
        assert_eq!(log.lock().unwrap().cancelled, 0);
        assert_eq!(log.lock().unwrap().dropped, 1);
        assert_eq!(position(&server, &id), (28, 17));
        drag.destroy();
        a.client.sync(&mut server);
    }
}

#[test]
fn unmapping_detaches_until_explicit_reattachment_even_for_the_same_role() {
    let (mut server, mut a, manager) = setup();
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Copy);
    let drag = role(&a, &manager, &source);
    drag.attach(&a.native.top, 1, 0);
    start(&mut a, &mut server, Some(&source), None);
    motion(&mut server, (15.5, 10.5));
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert!(!server.window_interacting());
    a.native.map(&mut a.client, &mut server, &a._image);
    server.place_window(&a.id, (30, 20).into());
    motion(&mut server, (17.5, 11.5));
    assert_eq!(position(&server, &a.id), (30, 20));
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    drag.attach(&a.native.top, 2, 0);
    a.native.map(&mut a.client, &mut server, &a._image);
    assert_eq!(position(&server, &a.id), (16, 12));
    motion(&mut server, (23.5, 14.5));
    assert_eq!(position(&server, &a.id), (22, 15));
    release(&mut server);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().dropped, 1);
    drag.destroy();
    a.client.sync(&mut server);
}

#[test]
fn cancellation_rolls_back_window_placement_and_releases_drag_ownership() {
    for reason in 0..5 {
        let (mut server, mut a, manager) = setup();
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        let drag = role(&a, &manager, &source);
        drag.attach(&a.native.top, 0, 0);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (22., 12.));
        match reason {
            0 => escape(&mut server),
            1 => server.set_input_active(false),
            2 => {
                server.remove_output(&server.output_identity().unwrap());
            }
            3 => server.handle_pointer_event(
                &smithay::backend::winit::WinitEvent::PointerLeft,
                (0, 0).into(),
                1.0.into(),
            ),
            _ => {
                source.destroy();
                a.client.sync(&mut server);
            }
        }
        a.client.sync(&mut server);
        assert!(
            !server.window_interacting() && !server.pointer_grabbed(),
            "reason {reason}"
        );
        assert_eq!(
            position(&server, &a.id),
            (0, 0),
            "cancel left the moved placement"
        );
        assert_eq!(log.lock().unwrap().dropped, 0);
        if reason != 4 {
            assert_eq!(log.lock().unwrap().cancelled, 1);
        }
        drag.destroy();
        a.client.sync(&mut server);
    }
}

#[test]
fn touch_attachments_follow_only_the_initiating_contact_and_keep_the_pointer_independent() {
    use super::super::touch as input;
    use super::touch::{start_touch, touch_motion};
    let (mut server, mut a, manager) = setup();
    server.state.set_touch_available(true);
    motion(&mut server, (50., 20.));
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Copy);
    let drag = role(&a, &manager, &source);
    drag.attach(&a.native.top, 0, 0);
    let (_touch, _) = start_touch(&mut a, &mut server, Some(&source), None);
    input::down(&mut server, 1, 40., 20.);
    touch_motion(&mut server, 1, (45., 25.));
    assert_eq!(position(&server, &a.id), (0, 0));
    touch_motion(&mut server, 0, (15.5, 10.5));
    assert_eq!(position(&server, &a.id), (15, 10));
    motion(&mut server, (60., 30.));
    assert_eq!(position(&server, &a.id), (15, 10));
    input::up(&mut server, 1);
    assert!(server.window_interacting());
    input::up(&mut server, 0);
    server.state.touch_frame();
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().dropped, 1);
    assert_eq!(log.lock().unwrap().cancelled, 0);
    assert!(!server.window_interacting() && !server.touch_grabbed());
    assert_eq!(server.cursor_position(), Some((60., 30.).into()));
    drag.destroy();
    a.client.sync(&mut server);
}

#[test]
fn invalid_role_lifetimes_report_standard_errors_without_affecting_other_clients() {
    for case in 0..5 {
        let (mut server, mut a, manager) = setup();
        let mut other = App::new(&mut server, (12, 0));
        let serial = a.focus(&mut server);
        let (source, _) = a.source(&["text/plain"]);
        let (interface, code) = match case {
            0 => {
                let drag = role(&a, &manager, &source);
                drag.attach(&a.native.top, 0, 0);
                drag.attach(&a.native.top, 0, 0);
                (
                    "xdg_toplevel_drag_v1",
                    xdg_toplevel_drag_v1::Error::ToplevelAttached as u32,
                )
            }
            1 => {
                let drag = role(&a, &manager, &source);
                drag.destroy();
                ("", xdg_toplevel_drag_v1::Error::OngoingDrag as u32)
            }
            2 => {
                let _drag = role(&a, &manager, &source);
                let _duplicate = role(&a, &manager, &source);
                (
                    "xdg_toplevel_drag_manager_v1",
                    xdg_toplevel_drag_manager_v1::Error::InvalidSource as u32,
                )
            }
            3 => {
                a.device.set_selection(Some(&source), serial);
                a.client.sync(&mut server);
                let _drag = role(&a, &manager, &source);
                (
                    "xdg_toplevel_drag_manager_v1",
                    xdg_toplevel_drag_manager_v1::Error::InvalidSource as u32,
                )
            }
            _ => {
                let _drag = role(&a, &manager, &source);
                a.device.set_selection(Some(&source), serial);
                (
                    "wl_data_source",
                    wl_data_source::Error::InvalidSource as u32,
                )
            }
        };
        rejected(&mut a.client, &mut server, interface, code);
        other.focus(&mut server);
        other.client.sync(&mut server);
        assert_eq!(server.keyboard_focus(), Some(&other.id));
    }
}

#[test]
fn maximized_attachments_restore_asynchronously_and_cancel_to_the_original_mode() {
    use crate::wayland::WindowMode;
    for outcome in 0..4 {
        let (mut server, mut a, manager) = setup();
        a.native.top.set_maximized();
        a.client.sync(&mut server);
        let serial = *a.native.events.lock().unwrap().serials.last().unwrap();
        let maximized = a.client.buffer(80, 40, wl_shm::Format::Xrgb8888);
        write_pixels(&maximized.file, 0, &[0xff123456; 3200]);
        a.native.xdg.ack_configure(serial);
        maximized.attach(&a.native.surface);
        a.native.surface.commit();
        a.client.sync(&mut server);
        assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Maximized);
        let (source, log) = a.source(&["text/plain"]);
        source.set_actions(Action::Copy);
        let drag = role(&a, &manager, &source);
        drag.attach(&a.native.top, 0, 0);
        start(&mut a, &mut server, Some(&source), None);
        motion(&mut server, (40.5, 20.5));
        a.client.sync(&mut server);
        assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Maximized);
        let restore = *a.native.events.lock().unwrap().serials.last().unwrap();
        let commit = |a: &mut App, server: &mut WaylandServer, serial| {
            a.native.xdg.ack_configure(serial);
            a._image.attach(&a.native.surface);
            a.native.surface.commit();
            a.client.sync(server);
        };
        if outcome % 2 == 1 {
            commit(&mut a, &mut server, restore);
            assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Normal);
        }
        if outcome < 2 {
            release(&mut server);
            if outcome == 0 {
                commit(&mut a, &mut server, restore);
            }
            a.client.sync(&mut server);
            assert_eq!(position(&server, &a.id), (40, 20));
            assert_eq!(log.lock().unwrap().dropped, 1);
            assert_eq!(log.lock().unwrap().cancelled, 0);
        } else {
            escape(&mut server);
            if outcome == 2 {
                commit(&mut a, &mut server, restore);
            }
            a.client.sync(&mut server);
            let cancelled = *a.native.events.lock().unwrap().serials.last().unwrap();
            a.native.xdg.ack_configure(cancelled);
            maximized.attach(&a.native.surface);
            a.native.surface.commit();
            a.client.sync(&mut server);
            assert_eq!(server.window(&a.id).unwrap().mode(), WindowMode::Maximized);
            assert_eq!(position(&server, &a.id), (0, 0));
            a.native.top.unset_maximized();
            a.client.sync(&mut server);
            let floating = *a.native.events.lock().unwrap().serials.last().unwrap();
            commit(&mut a, &mut server, floating);
            assert_eq!(position(&server, &a.id), (0, 0));
            assert_eq!(log.lock().unwrap().cancelled, 1);
            assert_eq!(log.lock().unwrap().dropped, 0);
        }
        assert!(!server.window_interacting());
        drag.destroy();
        a.client.sync(&mut server);
    }
}

#[test]
fn unmapping_before_input_admission_also_retires_the_attachment() {
    let (mut server, mut a, manager) = setup();
    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Copy);
    let drag = role(&a, &manager, &source);
    drag.attach(&a.native.top, 0, 0);
    a.native.surface.attach(None, 0, 0);
    a.native.surface.commit();
    a.native.map(&mut a.client, &mut server, &a._image);
    server.place_window(&a.id, (0, 0).into());
    start(&mut a, &mut server, Some(&source), None);
    motion(&mut server, (40., 20.));
    assert_eq!(position(&server, &a.id), (0, 0));
    assert!(!server.window_interacting());
    release(&mut server);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().cancelled, 1);
    assert_eq!(log.lock().unwrap().dropped, 0);
    assert_eq!(log.lock().unwrap().finished, 0);
    drag.destroy();
    a.client.sync(&mut server);
}

#[test]
fn tiled_windows_drag_via_toplevel_drag_and_record_unaccepted_drops() {
    let (mut server, mut a, manager) = setup();
    let mapping = server.window(&a.id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![crate::wayland::WindowPlacement::Tiled {
                target: mapping,
                geometry: Rectangle::new((0, 0).into(), (20, 20).into()),
            }]
        })
        .unwrap();
    a.client.sync(&mut server);
    let serial = *a.native.events.lock().unwrap().serials.last().unwrap();
    let tiled_buf = a.client.buffer(20, 20, wl_shm::Format::Xrgb8888);
    write_pixels(&tiled_buf.file, 0, &[0xff123456; 400]);
    a.native.xdg.ack_configure(serial);
    tiled_buf.attach(&a.native.surface);
    a.native.surface.commit();
    a.client.sync(&mut server);
    assert!(server.window(&a.id).unwrap().tiled_geometry().is_some());

    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Move);
    let drag = role(&a, &manager, &source);
    drag.attach(&a.native.top, 0, 0);
    start(&mut a, &mut server, Some(&source), None);
    assert!(
        server.window_interacting(),
        "tiled window must accept xdg_toplevel_drag_v1 interaction"
    );

    motion(&mut server, (25.5, 10.5));
    assert_eq!(position(&server, &a.id), (25, 10));

    release(&mut server);
    a.client.sync(&mut server);
    assert!(!server.window_interacting() && !server.pointer_grabbed());
    {
        let log = log.lock().unwrap();
        assert_eq!((log.dropped, log.finished, log.cancelled), (1, 1, 0));
    }
    let drop = server
        .take_window_move_drop()
        .expect("unaccepted tiled toplevel drag must record a WindowMove drop");
    assert_eq!(drop.window, a.id);
    assert_eq!(drop.location, (25.5, 10.5).into());
    drag.destroy();
    a.client.sync(&mut server);
}

#[test]
fn newly_detached_windows_honor_pointer_output_and_ssd_titlebar_height() {
    use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode;
    let (mut server, mut a, manager) = setup();
    server.set_titlebar_style(crate::wayland::TitlebarStyle {
        height: 20,
        ..crate::wayland::TitlebarStyle::default()
    });
    server.set_client_window_decorations(true);
    let second = super::super::output::additional(
        &mut server,
        "DP-1",
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (80, 40).into(),
            scale: 1.0,
            location: (80, 0).into(),
        },
    );
    a.focus(&mut server);

    let (source, log) = a.source(&["text/plain"]);
    source.set_actions(Action::Copy);
    let drag = role(&a, &manager, &source);
    start(&mut a, &mut server, Some(&source), None);
    motion(&mut server, (100., 30.));

    let detached = Native::new(&a.client);
    let modes: Arc<Mutex<Vec<Mode>>> = Arc::default();
    let decoration = a
        .client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&detached.top, &a.client.queue.handle(), modes.clone());
    decoration.set_mode(Mode::ServerSide);
    drag.attach(&detached.top, 2, 1);
    let serial = detached.initial(&mut a.client, &mut server);
    let image = a.client.buffer(10, 5, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff123456; 50]);
    detached.xdg.ack_configure(serial);
    detached.xdg.set_window_geometry(0, 0, 10, 5);
    image.attach(&detached.surface);
    detached.surface.commit();
    a.client.sync(&mut server);

    let id = detached.id(&server, &a.client);
    assert_eq!(server.window(&id).unwrap().titlebar_height(), 20);
    assert_eq!(
        server.window(&id).unwrap().output_identity(),
        Some(second),
        "torn-off window must belong to the output under the drag cursor"
    );
    assert_eq!(
        position(&server, &id),
        (98, 9),
        "outer placement must subtract SSD titlebar_height so client content aligns with the drag offset"
    );

    release(&mut server);
    a.client.sync(&mut server);
    assert_eq!(log.lock().unwrap().dropped, 1);
    assert_eq!(log.lock().unwrap().cancelled, 0);
    assert!(server.take_window_move_drop().is_none());
    decoration.destroy();
    drag.destroy();
    a.client.sync(&mut server);
}
