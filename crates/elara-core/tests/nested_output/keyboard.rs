use smithay::{
    backend::input::{InputTime, KeyState},
    input::keyboard::{Keycode, xkb},
};
use wayland_client::{
    Proxy, WEnum,
    protocol::{wl_keyboard, wl_seat},
};

use super::*;

#[derive(Default)]
pub(super) struct KeyboardProbe {
    pub seat: Option<wl_seat::WlSeat>,
    resource: Option<wl_keyboard::WlKeyboard>,
    map: Option<xkb::State>,
    pub focused: bool,
    pub(super) surface: Option<wayland_client::backend::ObjectId>,
    pub(super) press_serial: u32,
    pub(super) enter_keys: Vec<u32>,
    pub(super) keys: Vec<(u32, wl_keyboard::KeyState)>,
    uppercase_a: bool,
    depressed: u32,
}

impl Dispatch<wl_seat::WlSeat, ()> for Probe {
    fn event(
        probe: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_seat::Event::Name { name } => assert_eq!(name, "elara-seat0"),
            wl_seat::Event::Capabilities { capabilities } => {
                assert_eq!(
                    capabilities,
                    WEnum::Value(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer)
                );
                probe.keyboard.resource = Some(seat.get_keyboard(qh, ()));
                probe.pointer.resource = Some(seat.get_pointer(qh, ()));
            }
            _ => panic!("unexpected seat event"),
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let keyboard = &mut probe.keyboard;
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                assert_eq!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1));
                let mut bytes = vec![0; size as usize];
                File::from(fd).read_exact_at(&mut bytes, 0).unwrap();
                assert_eq!(bytes.pop(), Some(0));
                let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                let map = xkb::Keymap::new_from_string(
                    &context,
                    String::from_utf8(bytes).unwrap(),
                    xkb::KEYMAP_FORMAT_TEXT_V1,
                    xkb::KEYMAP_COMPILE_NO_FLAGS,
                )
                .unwrap();
                keyboard.map = Some(xkb::State::new(&map));
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => assert_eq!((rate, delay), (25, 600)),
            wl_keyboard::Event::Enter { keys, surface, .. } => {
                keyboard.focused = true;
                keyboard.surface = Some(surface.id());
                keyboard.enter_keys = keys
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|key| u32::from_ne_bytes(*key))
                    .collect();
            }
            wl_keyboard::Event::Leave { .. } => {
                keyboard.focused = false;
                keyboard.surface = None;
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                keyboard.depressed = mods_depressed;
                keyboard.map.as_mut().unwrap().update_mask(
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    0,
                    0,
                    group,
                );
            }
            wl_keyboard::Event::Key {
                key, state, serial, ..
            } => {
                assert!(keyboard.focused, "key delivered without keyboard focus");
                let state = state.into_result().unwrap();
                if state == wl_keyboard::KeyState::Pressed {
                    keyboard.press_serial = serial;
                }
                keyboard.keys.push((key, state));
                if key == 30 && state == wl_keyboard::KeyState::Pressed {
                    keyboard.uppercase_a = keyboard
                        .map
                        .as_ref()
                        .unwrap()
                        .key_get_one_sym(Keycode::new(key + 8))
                        == xkb::Keysym::new(xkb::keysyms::KEY_A);
                }
            }
            _ => panic!("unexpected keyboard event"),
        }
    }
}

pub(super) fn check(
    event_loop: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    client: &mut Client,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    window: &elara_core::wayland::WindowId,
) {
    let physical = std::env::var_os("ELARA_TEST_KEYBOARD_INPUT").is_some();
    if physical {
        runtime.output.window().focus_window();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !runtime.host_focused {
            assert!(
                Instant::now() < deadline,
                "nested host did not receive focus"
            );
            event_loop
                .dispatch(Duration::from_millis(50), runtime)
                .unwrap();
        }
    } else {
        dispatcher
            .as_source_mut()
            .server_mut()
            .handle_keyboard_event(&WinitEvent::Focus(true));
    }
    assert!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(window))
    );
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert!(client.probe.active && client.probe.keyboard.focused);
    assert!(client.probe.keyboard.enter_keys.is_empty());
    client.probe.keyboard.keys.clear();
    if physical {
        println!("ready: native keyboard input (Shift+A)");
        let deadline = Instant::now() + Duration::from_secs(20);
        while client.probe.keyboard.keys.len() < 4 {
            assert!(Instant::now() < deadline, "nested keyboard input timed out");
            // No client request wakes the server here: owner input must flush
            // through WaylandSource before the event loop sleeps.
            event_loop
                .dispatch(Duration::from_millis(20), runtime)
                .unwrap();
            client.queue.dispatch_pending(&mut client.probe).unwrap();
            if let Some(read) = client.queue.prepare_read() {
                let client_fd = read.connection_fd();
                let mut fd = [PollFd::new(&client_fd, PollFlags::IN)];
                poll(&mut fd, Some(&Timespec::default())).unwrap();
                if fd[0].revents().contains(PollFlags::IN) {
                    read.read().unwrap();
                }
            }
            client.queue.dispatch_pending(&mut client.probe).unwrap();
        }
        assert_eq!(
            client.probe.keyboard.keys,
            [
                (42, wl_keyboard::KeyState::Pressed),
                (30, wl_keyboard::KeyState::Pressed),
                (30, wl_keyboard::KeyState::Released),
                (42, wl_keyboard::KeyState::Released),
            ]
        );
        assert!(
            client.probe.keyboard.uppercase_a,
            "host modifiers did not reach the native client"
        );
        println!("passed: host keyboard to native client (Shift+A)");
    }
    let key = |evdev: u32, state| {
        dispatcher.as_source_mut().server_mut().keyboard_key(
            Keycode::new(evdev + 8),
            state,
            InputTime::now(),
        )
    };
    key(42, KeyState::Pressed);
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert_ne!(client.probe.keyboard.depressed, 0);
    dispatcher
        .as_source_mut()
        .server_mut()
        .handle_keyboard_event(&WinitEvent::Focus(false));
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert!(!client.probe.keyboard.focused && !client.probe.active);
    dispatcher
        .as_source_mut()
        .server_mut()
        .handle_keyboard_event(&WinitEvent::Focus(true));
    assert!(
        dispatcher
            .as_source_ref()
            .server()
            .keyboard_focus()
            .is_none()
    );
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(window));
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    assert!(client.probe.keyboard.enter_keys.is_empty());
    assert_eq!(client.probe.keyboard.depressed, 0);
    key(30, KeyState::Pressed);
    client.sync_with(|| {
        event_loop
            .dispatch(Duration::from_millis(20), runtime)
            .unwrap()
    });
    // The caller destroys the focused role while this key remains held.
}
