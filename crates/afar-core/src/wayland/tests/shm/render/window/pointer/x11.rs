use super::*;
use crate::wayland::tests::xwayland::{attach, cookie, next_event, options, until};
use smithay::reexports::x11rb::{
    connection::Connection as _,
    protocol::{
        Event as XEvent,
        xfixes::ConnectionExt as _,
        xproto::{
            ChangeWindowAttributesAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
            Rectangle as XRectangle, WindowClass,
        },
    },
    rust_connection::{DefaultStream, RustConnection},
};
use std::{os::unix::net::UnixStream, sync::mpsc, thread};

enum Command {
    Color,
    Hide,
    Show,
    Unmap,
    Remap,
    Destroy,
    Disconnect,
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_x11_pointer_cursor_grabs_and_retirement_share_native_routing() {
    use crate::wayland::{OperationOutcome, WindowOperation};

    let directory = tempfile::tempdir().unwrap();
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (300, 150).into(),
            scale: 1.5,
            location: (10, 20).into(),
        },
    );
    let mut native = TestClient::connect(&mut server);
    let (_window, _image, native_id) = placed(&mut native, &mut server, 130);
    server.place_window(&native_id, (130, 24).into());
    let (pointer, native_events) = bind(&mut native, &mut server);
    assert!(server.set_keyboard_focus(Some(&native_id)));
    server.pointer_motion((131., 24.5).into(), time());
    native.sync(&mut server);
    let native_serial = enter(&native_events);
    let forged_cursor = native.create_surface();
    take(&native_events);
    server
        .start_xwayland(options(
            &PathBuf::from(std::env::var_os("AFAR_XWAYLAND_EXECUTABLE").unwrap()),
            directory.path(),
            Duration::from_secs(5),
        ))
        .unwrap();
    let (mut loop_, source) = attach(server);
    let (display, authority) = match next_event(&mut loop_, &source, &mut Vec::new()) {
        XWaylandEvent::Ready {
            display,
            xauthority,
        } => (display, xauthority),
        event => panic!("X11 startup failed: {event:?}"),
    };
    let authentication = cookie(&authority);
    let (commands, receive) = mpsc::channel();
    let (ready, windows) = mpsc::channel();
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    let worker = thread::spawn(move || {
        let stream = DefaultStream::from_unix_stream(
            UnixStream::connect(format!(
                "/tmp/.X11-unix/X{}",
                display.trim_start_matches(':')
            ))
            .unwrap(),
        )
        .unwrap()
        .0;
        let conn = RustConnection::connect_to_stream_with_auth_info(
            stream,
            0,
            b"MIT-MAGIC-COOKIE-1".to_vec(),
            authentication,
        )
        .unwrap();
        conn.xfixes_query_version(5, 0).unwrap().reply().unwrap();
        let root = conn.setup().roots[0].root;
        let mask = EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW
            | EventMask::POINTER_MOTION
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::STRUCTURE_NOTIFY;
        let mut ids = Vec::new();
        for _ in 0..2 {
            let id = conn.generate_id().unwrap();
            conn.create_window(
                0,
                id,
                root,
                0,
                0,
                40,
                30,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new()
                    .background_pixel(0x224466)
                    .event_mask(mask),
            )
            .unwrap();
            conn.map_window(id).unwrap();
            ids.push(id);
        }
        let bitmap = conn.generate_id().unwrap();
        conn.create_pixmap(1, bitmap, root, 6, 6).unwrap();
        let gc = conn.generate_id().unwrap();
        conn.create_gc(gc, bitmap, &CreateGCAux::new().foreground(1))
            .unwrap();
        conn.poly_fill_rectangle(
            bitmap,
            gc,
            &[XRectangle {
                x: 0,
                y: 0,
                width: 6,
                height: 6,
            }],
        )
        .unwrap();
        let mut cursor = conn.generate_id().unwrap();
        conn.create_cursor(cursor, bitmap, bitmap, 65535, 0, 0, 0, 0, 0, 1, 3)
            .unwrap();
        for id in &ids {
            conn.change_window_attributes(*id, &ChangeWindowAttributesAux::new().cursor(cursor))
                .unwrap();
        }
        conn.flush().unwrap();
        ready.send(ids.clone()).unwrap();
        loop {
            if let Ok(command) = receive.try_recv() {
                match command {
                    Command::Color => {
                        let next = conn.generate_id().unwrap();
                        conn.create_cursor(next, bitmap, bitmap, 0, 65535, 0, 0, 0, 0, 3, 1)
                            .unwrap();
                        for id in &ids {
                            conn.change_window_attributes(
                                *id,
                                &ChangeWindowAttributesAux::new().cursor(next),
                            )
                            .unwrap();
                        }
                        conn.free_cursor(cursor).unwrap();
                        cursor = next;
                    }
                    Command::Hide => {
                        conn.xfixes_hide_cursor(ids[0]).unwrap();
                    }
                    Command::Show => {
                        conn.xfixes_show_cursor(ids[0]).unwrap();
                    }
                    Command::Unmap => {
                        conn.unmap_window(ids[0]).unwrap();
                    }
                    Command::Remap => {
                        conn.map_window(ids[0]).unwrap();
                    }
                    Command::Destroy => {
                        conn.destroy_window(ids[0]).unwrap();
                    }
                    Command::Disconnect => break,
                }
                conn.flush().unwrap();
            }
            match conn.poll_for_event() {
                Ok(Some(event)) => log.lock().unwrap().push(event),
                Ok(None) => thread::sleep(Duration::from_millis(1)),
                Err(_) => break,
            }
        }
    });
    let mut xids = None;
    until(&mut loop_, &source, |_| {
        xids = windows.try_recv().ok().or(xids.take());
        xids.is_some()
    });
    let xids = xids.unwrap();
    until(&mut loop_, &source, |server| {
        xids.iter().all(|xid| {
            server
                .windows()
                .any(|window| window.x11_window_id() == Some(*xid) && window.is_mapped())
        })
    });
    let ids: Vec<_> = xids
        .iter()
        .map(|xid| {
            source
                .as_source_ref()
                .server()
                .windows()
                .find(|window| window.x11_window_id() == Some(*xid))
                .unwrap()
                .id()
                .clone()
        })
        .collect();
    let order = {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        server.place_window(&ids[0], (12, 24).into());
        server.place_window(&ids[1], (12, 24).into());
        let hit =
            |server: &WaylandServer| server.window_under((22.75, 34.25).into()).unwrap().window;
        assert_eq!(hit(server), ids[1]);
        assert_eq!(
            server.execute_window_operation(&ids[0], WindowOperation::SetAlwaysOnTop(Some(true))),
            Ok(OperationOutcome::Applied)
        );
        assert_eq!(hit(server), ids[0]);
        assert_eq!(server.keyboard_focus(), Some(&native_id));
        assert_eq!(
            server.execute_window_operation(&ids[0], WindowOperation::SetAlwaysOnTop(Some(false))),
            Ok(OperationOutcome::Applied)
        );
        assert_eq!(hit(server), ids[1]);
        server.place_window(&ids[1], (70, 24).into());
        let order: Vec<_> = server.stacked_windows().map(|w| w.id().clone()).collect();
        order
    };
    // XWM placement and Wayland input use separate connections. Observe the
    // X server's placement before asserting the first enter's root coordinates.
    until(&mut loop_, &source, |_| {
        let log = events.lock().unwrap();
        [(xids[0], 18, 36), (xids[1], 105, 36)]
            .iter()
            .all(|(window, x, y)| {
                log.iter().any(|event| {
                    matches!(event, XEvent::ConfigureNotify(e)
                if e.window == *window && e.x == *x && e.y == *y)
                })
            })
    });
    {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        server.pointer_motion((22.75, 34.25).into(), time());
        assert_eq!(server.pointer_focus(), Some(ids[0].surface.clone()));
    }
    until(&mut loop_, &source, |_| {
        events.lock().unwrap().iter().any(|event|
        matches!(event, XEvent::EnterNotify(e) if e.event == xids[0] && (e.event_x,e.event_y)==(16,15) && (e.root_x,e.root_y)==(34,51)))
    });
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert!(matches!(
        &take(&native_events)[..],
        [Event::Leave(_), Event::Frame]
    ));
    let mut canvas = scene::Canvas::new((200, 80), (10, 20), 1.5);
    // Cursor origin (21.75, 32.25) becomes (17.625, 18.375) in this framebuffer.
    until(&mut loop_, &source, |server| {
        canvas.draw_frame(server)[20 * 200 + 20] == 0xffff0000
    });
    assert!(
        matches!(source.as_source_ref().server().cursor_image(), CursorImage::Surface { hotspot, .. } if *hotspot == (1.,2.).into())
    );
    let saved = source.as_source_ref().server().cursor_image().clone();
    pointer.set_cursor(native_serial, Some(&forged_cursor), 0, 0);
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert_eq!(source.as_source_ref().server().cursor_image(), &saved);
    commands.send(Command::Color).unwrap();
    until(&mut loop_, &source, |server| {
        canvas.draw_frame(server)[20 * 200 + 20] == 0xff00ff00
    });
    assert!(
        matches!(source.as_source_ref().server().cursor_image(), CursorImage::Surface { hotspot, .. } if *hotspot == (2.,1.).into())
    );
    commands.send(Command::Hide).unwrap();
    until(&mut loop_, &source, |server| {
        canvas.draw_frame(server)[20 * 200 + 20] == 0xff224466
    });
    commands.send(Command::Show).unwrap();
    until(&mut loop_, &source, |server| {
        canvas.draw_frame(server)[20 * 200 + 20] == 0xff00ff00
    });
    {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        server.pointer_motion((23.5, 35.5).into(), time());
        server.pointer_button(0x110, ButtonState::Pressed, time());
        server.pointer_motion((80.5, 35.5).into(), time());
        assert_eq!(server.pointer_focus(), Some(ids[0].surface.clone()));
        let origin = server.state.pointer.current_focus().unwrap();
        let seat = server.state.seat.clone();
        assert!(
            !smithay::wayland::selection::data_device::DataDeviceHandler::allow_dnd(
                &mut server.state,
                &seat,
                &origin,
                smithay::utils::SERIAL_COUNTER.next_serial()
            )
        );
        server.pointer_button(0x110, ButtonState::Released, time());
        assert_eq!(server.pointer_focus(), Some(ids[1].surface.clone()));
        server.pointer_axis(
            AxisFrame::new(time())
                .source(AxisSource::Wheel)
                .value(Axis::Vertical, 15.)
                .v120(Axis::Vertical, 120),
        );
    }
    until(&mut loop_, &source, |_| {
        let log = events.lock().unwrap();
        log.iter().any(|event| matches!(event, XEvent::ButtonRelease(e) if e.event==xids[0] && e.detail==1 && e.event_x==102))
            && log.iter().any(|event| matches!(event, XEvent::ButtonRelease(e) if e.event==xids[1] && e.detail==5))
    });
    let delivered: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            XEvent::ButtonPress(e) => Some((e.event, e.detail, true)),
            XEvent::ButtonRelease(e) => Some((e.event, e.detail, false)),
            _ => None,
        })
        .collect();
    assert_eq!(
        delivered,
        [
            (xids[0], 1, true),
            (xids[0], 1, false),
            (xids[1], 5, true),
            (xids[1], 5, false)
        ]
    );
    assert_eq!(
        source.as_source_ref().server().keyboard_focus(),
        Some(&native_id)
    );
    let after: Vec<_> = source
        .as_source_ref()
        .server()
        .stacked_windows()
        .map(|w| w.id().clone())
        .collect();
    assert_eq!(after, order);
    {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        server.pointer_button(0x110, ButtonState::Pressed, time());
        server.pointer_motion((131., 24.5).into(), time());
        assert_eq!(server.pointer_focus(), Some(ids[1].surface.clone()));
        server.pointer_button(0x110, ButtonState::Released, time());
        assert_eq!(server.pointer_focus(), Some(native_id.surface.clone()));
    }
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    let received = take(&native_events);
    assert!(
        received
            .iter()
            .any(|e| matches!(e, Event::Enter(_, 1., 0.5, _)))
    );
    assert!(buttons(&received).is_empty());
    super::super::data_device::check_x11_drag_boundary(
        source.as_source_mut().server_mut(),
        (22., 34.),
    );
    // A removed target must retire the implicit grab before the same XID remaps.
    {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        server.pointer_motion((22., 34.).into(), time());
        server.pointer_button(0x110, ButtonState::Pressed, time());
    }
    commands.send(Command::Unmap).unwrap();
    until(&mut loop_, &source, |server| {
        server.window(&ids[0]).is_none()
    });
    assert!(
        !source
            .as_source_ref()
            .server()
            .state
            .pointer
            .is_button_pressed(0x110)
    );
    assert!(source.as_source_ref().server().pointer_focus().is_none());
    assert!(matches!(
        source.as_source_ref().server().cursor_image(),
        CursorImage::Named(_)
    ));
    commands.send(Command::Remap).unwrap();
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .any(|w| w.x11_window_id() == Some(xids[0]) && w.is_mapped())
    });
    let replacement = source
        .as_source_ref()
        .server()
        .windows()
        .find(|w| w.x11_window_id() == Some(xids[0]))
        .unwrap()
        .id()
        .clone();
    assert_ne!(ids[0], replacement);
    assert!(
        !source
            .as_source_mut()
            .server_mut()
            .place_window(&ids[0], (12, 24).into())
    );
    source
        .as_source_mut()
        .server_mut()
        .place_window(&replacement, (12, 24).into());
    source
        .as_source_mut()
        .server_mut()
        .pointer_motion((22., 34.).into(), time());
    source
        .as_source_mut()
        .server_mut()
        .pointer_button(0x110, ButtonState::Released, time());
    assert!(!source.as_source_ref().server().state.pointer.is_grabbed());
    source
        .as_source_mut()
        .server_mut()
        .pointer_button(0x110, ButtonState::Pressed, time());
    commands.send(Command::Destroy).unwrap();
    until(&mut loop_, &source, |server| {
        server.window(&replacement).is_none()
    });
    assert!(
        !source
            .as_source_ref()
            .server()
            .state
            .pointer
            .is_button_pressed(0x110)
    );
    // Host cancellation and a real X client disconnect retire the remaining target.
    for suspend in [false, true] {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        server.pointer_motion((80., 34.).into(), time());
        server.pointer_button(0x110, ButtonState::Pressed, time());
        if suspend {
            server.set_input_active(false);
        } else {
            server.handle_pointer_event(
                &smithay::backend::winit::WinitEvent::PointerLeft,
                (10, 20).into(),
                1.5.into(),
            );
        }
        assert!(server.pointer_focus().is_none());
        assert!(!server.state.pointer.is_button_pressed(0x110));
        assert!(matches!(server.cursor_image(), CursorImage::Named(_)));
        server.set_input_active(true);
    }
    source
        .as_source_mut()
        .server_mut()
        .pointer_motion((80., 34.).into(), time());
    source
        .as_source_mut()
        .server_mut()
        .pointer_button(0x110, ButtonState::Pressed, time());
    commands.send(Command::Disconnect).unwrap();
    until(&mut loop_, &source, |server| {
        server.window(&ids[1]).is_none()
    });
    assert!(source.as_source_ref().server().pointer_focus().is_none());
    assert!(
        !source
            .as_source_ref()
            .server()
            .state
            .pointer
            .is_button_pressed(0x110)
    );
    worker.join().unwrap();
    source.as_source_mut().server_mut().stop_xwayland().unwrap();
    assert!(matches!(
        next_event(&mut loop_, &source, &mut Vec::new()),
        XWaylandEvent::Exited { .. }
    ));
    assert!(!authority.exists());
    source
        .as_source_mut()
        .server_mut()
        .pointer_motion((131., 24.5).into(), time());
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert!(
        take(&native_events)
            .iter()
            .any(|e| matches!(e, Event::Enter(..)))
    );
}
