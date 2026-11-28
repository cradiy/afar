use super::super::keyboard::{Event as KeyboardEvent, bind, key, take};
use super::*;
use crate::wayland::tests::xwayland::{attach, cookie, next_event, options, until};
use smithay::reexports::x11rb::{
    connection::Connection as _,
    properties::WmHints,
    protocol::{
        Event as XEvent,
        xproto::{
            AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, InputFocus,
            PropMode, WindowClass,
        },
    },
    rust_connection::{DefaultStream, RustConnection},
    wrapper::ConnectionExt as _,
};
use std::{os::unix::net::UnixStream, sync::mpsc, thread};
use wayland_client::protocol::wl_keyboard;

enum Command {
    Snapshot,
    Activate,
    Steal,
    IgnoreGlobal,
    NoInput(usize),
    Unmap(usize),
    Destroy(usize),
}
#[derive(Debug)]
enum Report {
    Windows(Vec<u32>, Vec<u32>),
    Key(u32, u8, bool, u16),
    TakeFocus(usize, u32),
    Snapshot(u32, u32, Vec<bool>),
    Ignoring,
    Stopped,
}

#[test]
#[ignore = "requires AFAR_XWAYLAND_EXECUTABLE; run with --test-threads=1"]
fn installed_x11_keyboard_models_handoffs_and_cancellation_preserve_native_input() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut native = TestClient::connect(&mut server);
    let (_native, _buffer, native_id, text, text_log) = app(&mut native, &mut server, (0, 0));
    let (_keyboard, events) = bind(&mut native, &mut server);
    assert!(server.set_keyboard_focus(Some(&native_id)));
    native.sync(&mut server);
    take(&events);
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
    let (send, receive) = mpsc::channel();
    let (reports, incoming) = mpsc::channel();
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
        let root = conn.setup().roots[0].root;
        let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let protocols = atom(b"WM_PROTOCOLS");
        let take_focus = atom(b"WM_TAKE_FOCUS");
        let active = atom(b"_NET_ACTIVE_WINDOW");
        let state = atom(b"_NET_WM_STATE");
        let focused = atom(b"_NET_WM_STATE_FOCUSED");
        let mut windows = Vec::new();
        let mut targets = Vec::new();
        for (index, (input, take)) in [
            (false, false),
            (true, false),
            (true, true),
            (false, true),
            (true, false),
        ]
        .into_iter()
        .enumerate()
        {
            let window = conn.generate_id().unwrap();
            conn.create_window(
                0,
                window,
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
                    .event_mask(
                        EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::FOCUS_CHANGE,
                    ),
            )
            .unwrap();
            WmHints {
                input: Some(input),
                ..Default::default()
            }
            .set(&conn, window)
            .unwrap();
            if take {
                conn.change_property32(
                    PropMode::REPLACE,
                    window,
                    protocols,
                    AtomEnum::ATOM,
                    &[take_focus],
                )
                .unwrap();
            }
            // FOCUSED is read-only even before mapping.
            conn.change_property32(PropMode::REPLACE, window, state, AtomEnum::ATOM, &[focused])
                .unwrap();
            let target = if index == 3 {
                let child = conn.generate_id().unwrap();
                conn.create_window(
                    0,
                    child,
                    window,
                    0,
                    0,
                    20,
                    20,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    0,
                    &CreateWindowAux::new().event_mask(
                        EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::FOCUS_CHANGE,
                    ),
                )
                .unwrap();
                conn.map_window(child).unwrap();
                child
            } else {
                window
            };
            conn.map_window(window).unwrap();
            windows.push(window);
            targets.push(target);
        }
        conn.flush().unwrap();
        reports
            .send(Report::Windows(windows.clone(), targets.clone()))
            .unwrap();
        let mut live = [true; 5];
        let mut ignore_global = false;
        loop {
            while let Ok(command) = receive.try_recv() {
                match command {
                    Command::Snapshot => {
                        let input = conn.get_input_focus().unwrap().reply().unwrap().focus;
                        let selected = conn
                            .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)
                            .unwrap()
                            .reply()
                            .unwrap()
                            .value32()
                            .unwrap()
                            .next()
                            .unwrap();
                        let states = windows
                            .iter()
                            .enumerate()
                            .map(|(i, window)| {
                                live[i]
                                    && conn
                                        .get_property(false, *window, state, AtomEnum::ATOM, 0, 32)
                                        .unwrap()
                                        .reply()
                                        .unwrap()
                                        .value32()
                                        .is_some_and(|mut values| {
                                            values.any(|value| value == focused)
                                        })
                            })
                            .collect();
                        reports
                            .send(Report::Snapshot(selected, input, states))
                            .unwrap();
                    }
                    Command::Activate => {
                        conn.send_event(
                            false,
                            root,
                            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                            ClientMessageEvent::new(32, windows[4], active, [1, 0, 0, 0, 0]),
                        )
                        .unwrap();
                        conn.send_event(
                            false,
                            root,
                            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                            ClientMessageEvent::new(32, windows[4], state, [1, focused, 0, 0, 0]),
                        )
                        .unwrap();
                    }
                    Command::Steal => {
                        conn.set_input_focus(InputFocus::NONE, windows[4], 0u32)
                            .unwrap();
                    }
                    Command::IgnoreGlobal => {
                        ignore_global = true;
                        reports.send(Report::Ignoring).unwrap();
                    }
                    Command::NoInput(i) => {
                        WmHints {
                            input: Some(false),
                            ..Default::default()
                        }
                        .set(&conn, windows[i])
                        .unwrap();
                    }
                    Command::Unmap(i) => {
                        conn.unmap_window(windows[i]).unwrap();
                    }
                    Command::Destroy(i) => {
                        conn.destroy_window(windows[i]).unwrap();
                        live[i] = false;
                    }
                }
                conn.flush().unwrap();
            }
            match conn.poll_for_event() {
                Ok(Some(XEvent::ClientMessage(event)))
                    if event.type_ == protocols && event.data.as_data32()[0] == take_focus =>
                {
                    let i = windows
                        .iter()
                        .position(|window| *window == event.window)
                        .unwrap();
                    let time = event.data.as_data32()[1];
                    assert_ne!(time, 0, "WM_TAKE_FOCUS must use a real server timestamp");
                    if !live[i] {
                        continue;
                    }
                    reports.send(Report::TakeFocus(i, time)).unwrap();
                    if (i != 3 || !ignore_global)
                        && let Err(error) = conn
                            .set_input_focus(InputFocus::NONE, targets[i], time)
                            .and_then(|_| conn.flush())
                    {
                        // Teardown may close the transport while this client
                        // acknowledges a previously queued focus message.
                        eprintln!("X11 focus acknowledgement connection closed: {error}");
                        reports.send(Report::Stopped).unwrap();
                        break;
                    }
                }
                Ok(Some(XEvent::KeyPress(event))) => {
                    reports
                        .send(Report::Key(
                            event.event,
                            event.detail,
                            true,
                            u16::from(event.state),
                        ))
                        .unwrap();
                }
                Ok(Some(XEvent::KeyRelease(event))) => {
                    reports
                        .send(Report::Key(
                            event.event,
                            event.detail,
                            false,
                            u16::from(event.state),
                        ))
                        .unwrap();
                }
                Ok(_) => thread::sleep(Duration::from_millis(1)),
                Err(_) => {
                    reports.send(Report::Stopped).unwrap();
                    break;
                }
            }
        }
    });
    let mut observed = Vec::new();
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        observed.iter().any(|r| matches!(r, Report::Windows(..)))
    });
    let (windows, targets) = match observed.remove(0) {
        Report::Windows(w, t) => (w, t),
        r => panic!("{r:?}"),
    };
    until(&mut loop_, &source, |server| {
        server
            .windows()
            .filter(|w| w.x11_window_id().is_some() && w.is_mapped())
            .count()
            == 5
    });
    let ids: Vec<_> = windows
        .iter()
        .map(|xid| {
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            let id = server
                .windows()
                .find(|w| w.x11_window_id() == Some(*xid))
                .unwrap()
                .id()
                .clone();
            assert!(server.place_window(&id, (20, 20).into()));
            id
        })
        .collect();
    assert_eq!(
        source.as_source_ref().server().keyboard_focus(),
        Some(&native_id)
    );
    assert!(
        !source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&ids[0]))
    );
    send.send(Command::Snapshot).unwrap();
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        observed
            .iter()
            .any(|r| matches!(r,Report::Snapshot(0,_,states) if states.iter().all(|v| !v)))
    });
    observed.clear();
    key(
        source.as_source_mut().server_mut(),
        42,
        KeyState::Pressed,
        10,
    );
    let shortcuts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let captured = shortcuts.clone();
    source
        .as_source_mut()
        .server_mut()
        .set_keyboard_filter(move |_, symbol, target, _, _, _| {
            if symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_F6 {
                captured.borrow_mut().push(target.cloned());
                KeyboardAction::Consume
            } else {
                KeyboardAction::Forward
            }
        });
    for (i, code) in [(1, 30), (2, 48), (3, 46)] {
        {
            let mut source = source.as_source_mut();
            let server = source.server_mut();
            assert!(server.set_keyboard_focus(Some(&ids[i])));
            if i == 2 {
                let pad = smithay::input::tablet::TabletDescriptor {
                    name: "Handoff tablet pad".into(),
                    usb_id: None,
                    bus_type: None,
                    syspath: None,
                };
                server
                    .state
                    .add_pad(
                        pad.clone(),
                        smithay::wayland::tablet_manager::TabletPadDescriptor {
                            buttons: 0,
                            rings: 0,
                            strips: 0,
                            dials: 0,
                            groups: vec![
                                smithay::wayland::tablet_manager::TabletPadGroupDescriptor {
                                    buttons: vec![],
                                    rings: vec![],
                                    strips: vec![],
                                    dials: vec![],
                                    modes: 1,
                                },
                            ],
                        },
                        None,
                    )
                    .unwrap();
                assert!(server.keyboard_handoff_pending());
                server.state.pad_key(
                    &pad,
                    (30_u32 + 8).into(),
                    KeyState::Pressed,
                    InputTime::from_millis(11),
                );
                server.state.remove_pad(&pad);
            }
            key(server, 64, KeyState::Pressed, 11);
            key(server, 64, KeyState::Released, 11);
            key(server, code, KeyState::Pressed, 11);
            key(server, code, KeyState::Released, 12);
        }
        until(&mut loop_, &source, |server| {
            observed.extend(incoming.try_iter());
            server.state.x11_keys.is_none() && observed.iter().any(|r| matches!(r,Report::Key(target,k,true,mods) if *target == targets[i] && u32::from(*k) == code+8 && mods & 1 == 1))
        });
        assert_eq!(
            &*shortcuts.borrow(),
            &ids[1..=i].iter().cloned().map(Some).collect::<Vec<_>>()
        );
        assert!(
            !observed
                .iter()
                .any(|event| matches!(event, Report::Key(_, 72, _, _))),
            "a consumed shortcut must not leak through the X11 handoff queue"
        );
        if i == 2 {
            assert!(
                !observed
                    .iter()
                    .any(|event| matches!(event, Report::Key(_, 38, _, _))),
                "a removed pad must not replay a queued press after the X11 handshake"
            );
        }
        if i >= 2 {
            assert!(
                observed
                    .iter()
                    .any(|r| matches!(r,Report::TakeFocus(index,time) if *index==i && *time!=0))
            );
        }
        send.send(Command::Snapshot).unwrap();
        until(&mut loop_, &source, |_| {
            observed.extend(incoming.try_iter());
            observed.iter().any(|r| matches!(r,Report::Snapshot(active,input,states) if *active == windows[i] && *input == targets[i] && states.iter().enumerate().all(|(j,v)| *v == (j==i))))
        });
        observed.clear();
    }
    key(
        source.as_source_mut().server_mut(),
        42,
        KeyState::Released,
        13,
    );
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        observed
            .iter()
            .any(|r| matches!(r,Report::Key(target,50,false,_) if *target==targets[3]))
    });
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&native_id))
    );
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert!(
        take(&events)
            .iter()
            .any(|event| matches!(event,KeyboardEvent::Enter(_,keys,_) if keys.is_empty()))
    );
    // A replaying native IME must release its virtual keys before X11 input
    // opens. Its stale text and virtual-key requests cannot enter that target.
    enable(&text);
    native.sync(source.as_source_mut().server_mut());
    ime.sync(source.as_source_mut().server_mut());
    let grab = ime.grab(source.as_source_mut().server_mut());
    ime.keymap(source.as_source_mut().server_mut());
    ime.keyboard.modifiers(1, 0, 0, 0);
    ime.keyboard.key(1, 42, 1);
    ime.sync(source.as_source_mut().server_mut());
    let stale = ime.serial();
    assert!(source.as_source_ref().server().state.input_method_grabbed());
    assert_ne!(
        source
            .as_source_ref()
            .server()
            .state
            .keyboard
            .modifier_state()
            .serialized
            .depressed,
        0
    );
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&ids[1]))
    );
    until(&mut loop_, &source, |server| {
        server.state.x11_keys.is_none()
    });
    assert!(
        source
            .as_source_ref()
            .server()
            .state
            .input_method
            .focus
            .is_none()
    );
    ime.sync(source.as_source_mut().server_mut());
    assert!(
        super::take(&ime.log)
            .iter()
            .any(|event| matches!(event, super::Event::Deactivate))
    );
    ime.keyboard.key(2, 30, 1);
    ime.method.commit_string("stale".into());
    ime.method.commit(stale);
    ime.sync(source.as_source_mut().server_mut());
    observed.clear();
    key(
        source.as_source_mut().server_mut(),
        30,
        KeyState::Pressed,
        40,
    );
    key(
        source.as_source_mut().server_mut(),
        30,
        KeyState::Released,
        41,
    );
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        observed
            .iter()
            .any(|r| matches!(r, Report::Key(target,38,true,0) if *target == targets[1]))
    });
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&native_id))
    );
    native.sync(source.as_source_mut().server_mut());
    assert!(
        !super::take(&text_log)
            .iter()
            .any(|event| matches!(event, super::Event::Commit(text) if text=="stale"))
    );
    enable(&text);
    native.sync(source.as_source_mut().server_mut());
    ime.sync(source.as_source_mut().server_mut());
    ime.method.commit_string("好".into());
    ime.method.commit(ime.serial());
    ime.sync(source.as_source_mut().server_mut());
    native.sync(source.as_source_mut().server_mut());
    assert!(
        super::take(&text_log)
            .iter()
            .any(|event| matches!(event, super::Event::Commit(text) if text=="好"))
    );
    assert!(source.as_source_ref().server().state.input_method_grabbed());
    super::take(&ime.log);
    key(
        source.as_source_mut().server_mut(),
        48,
        KeyState::Pressed,
        42,
    );
    key(
        source.as_source_mut().server_mut(),
        48,
        KeyState::Released,
        43,
    );
    ime.sync(source.as_source_mut().server_mut());
    assert!(
        super::take(&ime.log)
            .iter()
            .any(|event| matches!(event, super::Event::Key(48, 1, _)))
    );
    grab.release();
    text.disable();
    text.commit();
    native.sync(source.as_source_mut().server_mut());
    ime.sync(source.as_source_mut().server_mut());
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&ids[1]))
    );
    until(&mut loop_, &source, |server| {
        server.state.x11_keys.is_none()
    });
    key(
        source.as_source_mut().server_mut(),
        42,
        KeyState::Pressed,
        44,
    );
    source.as_source_mut().server_mut().set_input_active(false);
    assert!(source.as_source_ref().server().keyboard_focus().is_none());
    source.as_source_mut().server_mut().set_input_active(true);
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&native_id))
    );
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert!(
        take(&events)
            .iter()
            .any(|event| matches!(event,KeyboardEvent::Enter(_,keys,_) if keys.is_empty()))
    );
    send.send(Command::Activate).unwrap();
    send.send(Command::Snapshot).unwrap();
    observed.clear();
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        if observed
            .iter()
            .any(|r| matches!(r,Report::Snapshot(0,0,states) if states.iter().all(|v| !v)))
        {
            return true;
        }
        // The XWM and this client use separate X11 connections. Observe a fresh
        // snapshot after a stale reply instead of waiting on that reply forever.
        if observed.iter().any(|r| matches!(r, Report::Snapshot(..))) {
            observed.retain(|r| !matches!(r, Report::Snapshot(..)));
            send.send(Command::Snapshot).unwrap();
        }
        false
    });
    assert_eq!(
        source.as_source_ref().server().keyboard_focus(),
        Some(&native_id)
    );
    observed.clear();
    send.send(Command::Steal).unwrap();
    send.send(Command::Snapshot).unwrap();
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        observed.iter().any(|r| matches!(r,Report::Snapshot(0,input,states) if *input==windows[4] && states.iter().all(|v| !v)))
    });
    assert_eq!(
        source.as_source_ref().server().keyboard_focus(),
        Some(&native_id)
    );
    take(&events);
    key(
        source.as_source_mut().server_mut(),
        32,
        KeyState::Pressed,
        45,
    );
    key(
        source.as_source_mut().server_mut(),
        32,
        KeyState::Released,
        46,
    );
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert!(take(&events).iter().any(|event| matches!(
        event,
        KeyboardEvent::Key(32, wl_keyboard::KeyState::Pressed, _, _)
    )));
    send.send(Command::IgnoreGlobal).unwrap();
    observed.clear();
    until(&mut loop_, &source, |_| {
        observed.extend(incoming.try_iter());
        observed.iter().any(|r| matches!(r, Report::Ignoring))
    });
    {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        assert!(server.set_keyboard_focus(Some(&ids[3])));
        key(server, 64, KeyState::Pressed, 14);
        key(server, 64, KeyState::Released, 14);
        key(server, 16, KeyState::Pressed, 14);
        assert!(server.set_keyboard_focus(Some(&native_id)));
    }
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert_eq!(
        shortcuts.borrow().len(),
        3,
        "cancelling a pending X11 focus must retire keys without triggering commands"
    );
    assert!(
        take(&events)
            .iter()
            .any(|event| matches!(event,KeyboardEvent::Enter(_,keys,_) if keys==&[16]))
    );
    key(
        source.as_source_mut().server_mut(),
        16,
        KeyState::Released,
        15,
    );
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&ids[4]))
    );
    until(&mut loop_, &source, |server| {
        server.state.x11_keys.is_none()
    });
    send.send(Command::NoInput(4)).unwrap();
    until(&mut loop_, &source, |server| {
        server.keyboard_focus().is_none()
    });
    for (i, command) in [(1, Command::Unmap(1)), (2, Command::Destroy(2))] {
        assert!(
            source
                .as_source_mut()
                .server_mut()
                .set_keyboard_focus(Some(&ids[i]))
        );
        until(&mut loop_, &source, |server| {
            server.state.x11_keys.is_none()
        });
        key(
            source.as_source_mut().server_mut(),
            42,
            KeyState::Pressed,
            16,
        );
        send.send(command).unwrap();
        until(&mut loop_, &source, |server| {
            server.window(&ids[i]).is_none() && server.keyboard_focus().is_none()
        });
        assert!(
            source
                .as_source_mut()
                .server_mut()
                .set_keyboard_focus(Some(&native_id))
        );
        native.sync_with(|| {
            loop_
                .dispatch(Duration::from_millis(5), &mut Vec::new())
                .unwrap()
        });
        assert!(
            take(&events)
                .iter()
                .any(|event| matches!(event,KeyboardEvent::Enter(_,keys,_) if keys.is_empty()))
        );
    }
    // A nonresponding globally-active client cannot make the input backlog grow.
    {
        let mut source = source.as_source_mut();
        let server = source.server_mut();
        assert!(server.set_keyboard_focus(Some(&ids[3])));
        for n in 0..257 {
            key(
                server,
                36,
                if n % 2 == 0 {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                },
                17 + n,
            );
        }
    }
    until(&mut loop_, &source, |server| {
        server.xwayland_status() == XWaylandStatus::Stopped
    });
    assert!(
        matches!(source.as_source_mut().server_mut().take_xwayland_event(),
        Some(XWaylandEvent::Exited { reason: XWaylandExit::WindowManagerFailed(reason), .. }) if reason=="X11 keyboard handoff input queue is full")
    );
    assert!(!authority.exists());
    assert!(
        source
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&native_id))
    );
    native.sync_with(|| {
        loop_
            .dispatch(Duration::from_millis(5), &mut Vec::new())
            .unwrap()
    });
    assert!(
        take(&events)
            .iter()
            .any(|event| matches!(event,KeyboardEvent::Enter(_,keys,_) if keys.is_empty()))
    );
    worker.join().unwrap();
}
