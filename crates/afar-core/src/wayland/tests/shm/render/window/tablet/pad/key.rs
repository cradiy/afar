use super::super::super::keyboard as keyboard_client;
use super::*;
use smithay::{backend::input::KeyState, input::keyboard::Keycode};
use wayland_client::protocol::wl_keyboard;

fn key(server: &mut WaylandServer, pad: &TabletDescriptor, code: u32, state: KeyState) {
    server.state.pad_key(
        pad,
        Keycode::new(code + 8),
        state,
        InputTime::from_millis(123),
    );
}
fn keys(log: &keyboard_client::Events) -> Vec<(u32, wl_keyboard::KeyState, u32)> {
    keyboard_client::take(log)
        .into_iter()
        .filter_map(|event| {
            if let keyboard_client::Event::Key(code, state, _, time) = event {
                Some((code, state, time))
            } else {
                None
            }
        })
        .collect()
}
fn other_pad(server: &mut WaylandServer) -> TabletDescriptor {
    let other = TabletDescriptor {
        name: "Second tablet pad".into(),
        usb_id: None,
        bus_type: None,
        syspath: None,
    };
    server
        .state
        .add_pad(
            other.clone(),
            TabletPadDescriptor {
                buttons: 0,
                rings: 0,
                strips: 0,
                dials: 0,
                groups: vec![TabletPadGroupDescriptor {
                    buttons: vec![],
                    rings: vec![],
                    strips: vec![],
                    dials: vec![],
                    modes: 1,
                }],
            },
            None,
        )
        .unwrap();
    other
}

#[test]
fn semantic_pad_keys_follow_keyboard_focus_and_never_become_indexed_pad_buttons() {
    let mut server = setup();
    let (mut a, na, _ia) = window(&mut server, 0);
    let (mut b, nb, _ib) = window(&mut server, 40);
    let (_, pad, _) = bind(&mut a, &mut server);
    let (_ka, la) = keyboard_client::bind(&mut a, &mut server);
    let (_kb, lb) = keyboard_client::bind(&mut b, &mut server);
    focus(&mut server, &a, &na);
    a.sync(&mut server);
    b.sync(&mut server);
    keys(&la);
    keys(&lb);
    events(&pad);
    // KEY_CONTROLPANEL is a Linux semantic key, not a pad button index.
    key(&mut server, &identity(), 0x243, KeyState::Pressed);
    a.sync(&mut server);
    assert_eq!(keys(&la), [(0x243, wl_keyboard::KeyState::Pressed, 123)]);
    focus(&mut server, &b, &nb);
    a.sync(&mut server);
    b.sync(&mut server);
    let entered = keyboard_client::take(&lb);
    assert!(entered.iter().any(
        |event| matches!(event, keyboard_client::Event::Enter(_, held, _) if held == &[0x243])
    ));
    key(&mut server, &identity(), 0x243, KeyState::Released);
    a.sync(&mut server);
    b.sync(&mut server);
    assert!(keys(&la).is_empty());
    assert_eq!(keys(&lb), [(0x243, wl_keyboard::KeyState::Released, 123)]);
    assert!(
        !events(&pad)
            .iter()
            .any(|event| matches!(event, pad::Event::Button { .. }))
    );
}

#[test]
fn removing_one_pad_cannot_release_a_key_held_by_another_pad_or_the_keyboard() {
    let mut server = setup();
    let second = other_pad(&mut server);
    let (mut client, native, _image) = window(&mut server, 0);
    let (_keyboard, log) = keyboard_client::bind(&mut client, &mut server);
    focus(&mut server, &client, &native);
    client.sync(&mut server);
    keys(&log);
    key(&mut server, &identity(), 30, KeyState::Pressed);
    key(&mut server, &second, 30, KeyState::Pressed);
    keyboard_client::key(&mut server, 30, KeyState::Pressed, 123);
    client.sync(&mut server);
    assert_eq!(keys(&log), [(30, wl_keyboard::KeyState::Pressed, 123)]);
    assert!(!server.keyboard_configuration_ready());
    server.state.remove_pad(&identity());
    keyboard_client::key(&mut server, 30, KeyState::Released, 124);
    client.sync(&mut server);
    assert!(keys(&log).is_empty());
    key(&mut server, &second, 30, KeyState::Released);
    client.sync(&mut server);
    assert_eq!(keys(&log), [(30, wl_keyboard::KeyState::Released, 123)]);
    assert!(server.keyboard_configuration_ready());
    // The inverse ordering also keeps the ordinary keyboard's hold intact.
    keyboard_client::key(&mut server, 48, KeyState::Pressed, 125);
    key(&mut server, &second, 48, KeyState::Pressed);
    server.state.remove_pad(&second);
    client.sync(&mut server);
    assert_eq!(keys(&log), [(48, wl_keyboard::KeyState::Pressed, 125)]);
    keyboard_client::key(&mut server, 48, KeyState::Released, 126);
    client.sync(&mut server);
    assert_eq!(keys(&log), [(48, wl_keyboard::KeyState::Released, 126)]);
}

#[test]
fn pad_removal_and_keyboard_cancellation_release_forwarded_keys_without_leaking_consumed_shortcuts()
{
    for cause in ["remove", "pause", "unmap", "lock"] {
        let mut server = setup();
        let (mut client, native, image) = window(&mut server, 0);
        let (_keyboard, log) = keyboard_client::bind(&mut client, &mut server);
        focus(&mut server, &client, &native);
        let matches = Arc::new(AtomicUsize::new(0));
        let captured = matches.clone();
        server.set_keyboard_filter(move |_, symbol, _, _, _, _| {
            if symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_a {
                captured.fetch_add(1, Ordering::Relaxed);
                KeyboardAction::Consume
            } else {
                KeyboardAction::Forward
            }
        });
        client.sync(&mut server);
        keys(&log);
        key(&mut server, &identity(), 30, KeyState::Pressed);
        keyboard_client::key(&mut server, 30, KeyState::Pressed, 123);
        key(&mut server, &identity(), 48, KeyState::Pressed);
        client.sync(&mut server);
        assert_eq!(matches.load(Ordering::Relaxed), 1);
        assert_eq!(keys(&log), [(48, wl_keyboard::KeyState::Pressed, 123)]);
        let mut locker = None;
        match cause {
            "remove" => server.state.remove_pad(&identity()),
            "pause" => server.set_input_active(false),
            "unmap" => {
                native.surface.attach(None, 0, 0);
                native.surface.commit();
                client.sync(&mut server);
            }
            "lock" => {
                server.enable_session_lock();
                locker = Some(session_lock::Locker::new(&mut server));
            }
            _ => unreachable!(),
        }
        keyboard_client::key(&mut server, 30, KeyState::Released, 124);
        client.sync(&mut server);
        let released = keys(&log);
        assert!(
            matches!(
                released.as_slice(),
                [(48, wl_keyboard::KeyState::Released, _)]
            ),
            "{cause}: {released:?}"
        );
        assert!(server.keyboard_configuration_ready());
        if cause == "remove" {
            continue;
        }
        if cause == "pause" {
            server.set_input_active(true);
            focus(&mut server, &client, &native);
        }
        if cause == "unmap" {
            native.map(&mut client, &mut server, &image);
            server.place_window(&native.id(&server, &client), (0, 0).into());
            focus(&mut server, &client, &native);
        }
        key(&mut server, &identity(), 30, KeyState::Released);
        key(&mut server, &identity(), 48, KeyState::Released);
        client.sync(&mut server);
        assert!(keys(&log).is_empty(), "{cause}: orphaned release");
        if cause != "lock" {
            key(&mut server, &identity(), 48, KeyState::Pressed);
            key(&mut server, &identity(), 48, KeyState::Released);
            client.sync(&mut server);
            assert_eq!(
                keys(&log),
                [
                    (48, wl_keyboard::KeyState::Pressed, 123),
                    (48, wl_keyboard::KeyState::Released, 123)
                ]
            );
        }
        drop(locker);
    }
}
