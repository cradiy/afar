use super::*;
use smithay::backend::input::{InputTime, KeyState};
use smithay::utils::Point;
use smithay::wayland::input_method::InputMethodSeat;
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols_misc::{
    zwp_input_method_v2::client::{
        zwp_input_method_keyboard_grab_v2, zwp_input_method_manager_v2, zwp_input_method_v2,
        zwp_input_popup_surface_v2,
    },
    zwp_virtual_keyboard_v1::client::{zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1},
};

mod recovery;
mod runtime;
mod x11;

#[derive(Default)]
struct Globals {
    text: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    method: Option<zwp_input_method_manager_v2::ZwpInputMethodManagerV2>,
    keyboard: Option<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1>,
}
type SharedGlobals = Arc<Mutex<Globals>>;
impl Dispatch<wl_registry::WlRegistry, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &SharedGlobals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut globals = globals.lock().unwrap();
            match interface.as_str() {
                "zwp_text_input_manager_v3" => {
                    assert_eq!(version, 1);
                    globals.text = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_input_method_manager_v2" => {
                    assert_eq!(version, 1);
                    globals.method = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    assert_eq!(version, 1);
                    globals.keyboard = Some(registry.bind(name, 1, qh, ()));
                }
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: zwp_text_input_manager_v3::ZwpTextInputManagerV3);
delegate_noop!(Probe: zwp_input_method_manager_v2::ZwpInputMethodManagerV2);
delegate_noop!(Probe: zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1);
delegate_noop!(Probe: zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1);

#[derive(Debug, PartialEq)]
enum Event {
    Enter(u32),
    Leave(u32),
    Preedit(String, i32, i32),
    Commit(String),
    Delete(u32, u32),
    TextDone(u32),
    Activate,
    Deactivate,
    ImDone,
    Unavailable,
    Rectangle(i32, i32, i32, i32),
    Key(u32, u32, u32),
    Mods(u32, u32, u32, u32),
    Surrounding(String, u32, u32),
    PopupConfigured,
    PopupDone,
}
#[derive(Default)]
struct Events {
    wire: Mutex<Vec<Event>>,
    serial: AtomicUsize,
    keymap: Mutex<Vec<u8>>,
    repeats: Mutex<Vec<(i32, i32)>>,
}
type Log = Arc<Events>;
fn take(log: &Log) -> Vec<Event> {
    std::mem::take(&mut *log.wire.lock().unwrap())
}

impl Dispatch<xdg_popup::XdgPopup, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.wire.lock().unwrap().push(match event {
            xdg_popup::Event::Configure { .. } => Event::PopupConfigured,
            xdg_popup::Event::PopupDone => Event::PopupDone,
            _ => panic!("unexpected popup event"),
        });
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        log.wire.lock().unwrap().push(match event {
            zwp_text_input_v3::Event::Enter { surface } => Event::Enter(surface.id().protocol_id()),
            zwp_text_input_v3::Event::Leave { surface } => Event::Leave(surface.id().protocol_id()),
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => Event::Preedit(text.unwrap_or_default(), cursor_begin, cursor_end),
            zwp_text_input_v3::Event::CommitString { text } => {
                Event::Commit(text.unwrap_or_default())
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => Event::Delete(before_length, after_length),
            zwp_text_input_v3::Event::Done { serial } => Event::TextDone(serial),
            _ => panic!("unexpected text-input event"),
        });
    }
}
impl Dispatch<zwp_input_method_v2::ZwpInputMethodV2, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_input_method_v2::ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            zwp_input_method_v2::Event::Activate => Event::Activate,
            zwp_input_method_v2::Event::Deactivate => Event::Deactivate,
            zwp_input_method_v2::Event::Done => {
                log.serial.fetch_add(1, Ordering::Relaxed);
                Event::ImDone
            }
            zwp_input_method_v2::Event::Unavailable => Event::Unavailable,
            zwp_input_method_v2::Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => Event::Surrounding(text, cursor, anchor),
            zwp_input_method_v2::Event::ContentType { .. }
            | zwp_input_method_v2::Event::TextChangeCause { .. } => return,
            _ => panic!("unexpected input-method event"),
        };
        log.wire.lock().unwrap().push(event);
    }
}
impl Dispatch<zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
        event: zwp_input_popup_surface_v2::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            log.wire
                .lock()
                .unwrap()
                .push(Event::Rectangle(x, y, width, height));
        }
    }
}
impl Dispatch<zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_keyboard_grab_v2::Event::Keymap { fd, size, .. } => {
                let mut bytes = vec![0; size as usize];
                File::from(fd).read_exact_at(&mut bytes, 0).unwrap();
                *log.keymap.lock().unwrap() = bytes;
            }
            zwp_input_method_keyboard_grab_v2::Event::RepeatInfo { rate, delay } => {
                log.repeats.lock().unwrap().push((rate, delay));
            }
            zwp_input_method_keyboard_grab_v2::Event::Key {
                serial, key, state, ..
            } => log
                .wire
                .lock()
                .unwrap()
                .push(Event::Key(key, state.into(), serial)),
            zwp_input_method_keyboard_grab_v2::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => log.wire.lock().unwrap().push(Event::Mods(
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            )),
            _ => panic!("unexpected input-method keyboard event"),
        }
    }
}

fn globals(client: &mut TestClient, server: &mut WaylandServer) -> SharedGlobals {
    let globals = SharedGlobals::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(server);
    globals
}
fn server() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (80, 40).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    server
}
fn app(
    client: &mut TestClient,
    server: &mut WaylandServer,
    location: (i32, i32),
) -> (
    Native,
    TestBuffer,
    WindowId,
    zwp_text_input_v3::ZwpTextInputV3,
    Log,
) {
    let native = Native::new(client);
    let image = client.buffer(12, 8, wl_shm::Format::Xrgb8888);
    native.map(client, server, &image);
    let id = native.id(server, client);
    server.place_window(&id, location.into());
    let log = Log::default();
    let globals = globals(client, server);
    let text = globals
        .lock()
        .unwrap()
        .text
        .as_ref()
        .unwrap()
        .get_text_input(
            client.probe.seat.as_ref().unwrap(),
            &client.queue.handle(),
            log.clone(),
        );
    client.sync(server);
    (native, image, id, text, log)
}
fn enable(text: &zwp_text_input_v3::ZwpTextInputV3) {
    text.enable();
    text.set_cursor_rectangle(3, 4, 2, 2);
    text.commit();
}
struct Ime {
    client: TestClient,
    method: zwp_input_method_v2::ZwpInputMethodV2,
    keyboard: zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    log: Log,
}
impl Ime {
    fn new(server: &mut WaylandServer) -> Self {
        let mut client = TestClient::connect(server);
        let globals = globals(&mut client, server);
        let log = Log::default();
        let method = globals
            .lock()
            .unwrap()
            .method
            .as_ref()
            .unwrap()
            .get_input_method(
                client.probe.seat.as_ref().unwrap(),
                &client.queue.handle(),
                log.clone(),
            );
        let keyboard = globals
            .lock()
            .unwrap()
            .keyboard
            .as_ref()
            .unwrap()
            .create_virtual_keyboard(
                client.probe.seat.as_ref().unwrap(),
                &client.queue.handle(),
                (),
            );
        client.sync(server);
        Self {
            client,
            method,
            keyboard,
            log,
        }
    }
    fn serial(&self) -> u32 {
        self.log.serial.load(Ordering::Relaxed) as u32
    }
    fn sync(&mut self, server: &mut WaylandServer) {
        self.client.sync(server);
    }
    fn grab(
        &mut self,
        server: &mut WaylandServer,
    ) -> zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2 {
        let grab = self
            .method
            .grab_keyboard(&self.client.queue.handle(), self.log.clone());
        self.sync(server);
        grab
    }

    fn keymap(&mut self, server: &mut WaylandServer) {
        let bytes = self.log.keymap.lock().unwrap().clone();
        assert_eq!(
            bytes.last(),
            Some(&0),
            "wire keymap must include its terminating NUL"
        );
        let file = File::from(
            rustix::fs::memfd_create(c"afar-ime-keymap", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(bytes.len() as u64).unwrap();
        file.write_all_at(&bytes, 0).unwrap();
        self.keyboard.keymap(1, file.as_fd(), bytes.len() as u32);
        self.sync(server);
    }
}

#[test]
fn candidates_follow_the_visual_parent_during_compositor_motion() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    image.attach(&candidate);
    candidate.commit();
    ime.sync(&mut server);
    let cid = ime.client.server_surface(&server, &candidate).id();
    let before = server.state.input_popup_origin(&cid).unwrap();
    server.enable_motion();
    let target = server.window(&id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: (31, 2).into(),
                size: Some((24, 8).into()),
            }]
        })
        .unwrap();
    assert_eq!(server.state.input_popup_origin(&cid).unwrap(), before);
    server.advance_motion(Instant::now() + Duration::from_millis(60));
    let origin = server.state.input_popup_origin(&cid).unwrap();
    let parent = server.window(&id).unwrap().surface_origin();
    let scale = server.window(&id).unwrap().content_scale().x;
    assert_eq!(scale, 1.0);
    assert!(parent.x > before.x - 3. && parent.x < 31.);
    assert!((origin.x - parent.x - 3. * scale).abs() < 0.001);
    let hit = server.window_under(origin + Point::from((5., 1.))).unwrap();
    assert_eq!(hit.surface, cid);
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.);
    assert_eq!(
        canvas.draw(&server).0[origin.y.round() as usize * 80 + origin.x.round() as usize + 5],
        0xff00ff00
    );
}

#[test]
fn layer_text_input_routes_commits_and_candidate_geometry_then_retires_them_on_unmap() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1, zwlr_layer_surface_v1,
    };
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut shell = super::layer::Shell::new(&mut server);
    let panel = shell.layer(
        zwlr_layer_shell_v1::Layer::Top,
        (12, 8),
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left,
        -1,
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
    );
    let _panel = panel.map(&mut shell, &mut server, (12, 8), 0xff0000ff);
    let managers = globals(&mut shell.client, &mut server);
    let log = Log::default();
    let text = managers
        .lock()
        .unwrap()
        .text
        .as_ref()
        .unwrap()
        .get_text_input(
            shell.client.probe.seat.as_ref().unwrap(),
            &shell.client.queue.handle(),
            log.clone(),
        );
    shell.client.sync(&mut server);
    enable(&text);
    shell.client.sync(&mut server);
    ime.sync(&mut server);
    assert!(take(&ime.log).contains(&Event::Activate));
    ime.method.commit_string("shell input".into());
    ime.method.commit(ime.serial());
    ime.sync(&mut server);
    shell.client.sync(&mut server);
    assert!(take(&log).contains(&Event::Commit("shell input".into())));
    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    image.attach(&candidate);
    candidate.commit();
    ime.sync(&mut server);
    let candidate_id = ime.client.server_surface(&server, &candidate).id();
    assert_eq!(
        server.state.input_popup_origin(&candidate_id),
        Some((3., 6.).into())
    );
    let mut canvas = super::scene::Canvas::new((80, 40), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[6 * 80 + 3], 0xff00ff00);
    server.pointer_motion((3.5, 6.5).into(), InputTime::now());
    assert_eq!(server.pointer_focus(), Some(candidate_id.clone()));
    panel.surface.attach(None, 0, 0);
    panel.surface.commit();
    shell.client.sync(&mut server);
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&candidate_id).is_none());
    assert!(!server.has_keyboard_focus());
    assert!(take(&ime.log).contains(&Event::Deactivate));
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff000000)
    );
}

#[test]
fn physical_indicators_survive_virtual_keymap_replay_and_seat_pause() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    let _grab = ime.grab(&mut server);

    keyboard::key(&mut server, 58, KeyState::Pressed, 1);
    keyboard::key(&mut server, 58, KeyState::Released, 2);
    assert_eq!(server.keyboard_leds().caps, Some(true));
    let caps_mask = server.state.keyboard.modifier_state().serialized.locked;
    keyboard::key(&mut server, 56, KeyState::Pressed, 1);
    let alt_mask = server.physical_keyboard_modifiers().serialized.depressed;
    keyboard::key(&mut server, 56, KeyState::Released, 2);
    ime.keymap(&mut server);
    ime.keyboard.modifiers(alt_mask, 0, 0, 0);
    ime.sync(&mut server);
    let replay = server.state.keyboard.keymap_file().id();
    assert!(server.state.keyboard.modifier_state().alt);
    assert!(!server.physical_keyboard_modifiers().alt);
    assert!(server.physical_keyboard_modifiers().caps_lock);
    assert_eq!(server.state.keyboard.keymap_file().id(), replay);
    assert!(server.state.keyboard.modifier_state().alt);
    assert_eq!(server.state.keyboard.led_state().caps, Some(false));
    assert_eq!(server.keyboard_leds().caps, Some(true));
    ime.keyboard.key(3, 56, 1);
    ime.sync(&mut server);
    keyboard::key(&mut server, 56, KeyState::Pressed, 3);
    assert!(server.physical_keyboard_modifiers().alt);
    keyboard::key(&mut server, 56, KeyState::Released, 4);
    assert!(!server.physical_keyboard_modifiers().alt);

    server.set_input_active(false);
    assert!(!server.physical_keyboard_modifiers().alt);
    assert_eq!(server.state.keyboard.led_state().caps, Some(true));
    assert_eq!(server.keyboard_leds().caps, Some(true));
    server.set_input_active(true);
    server.set_keyboard_focus(Some(&id));
    keyboard::key(&mut server, 58, KeyState::Pressed, 3);
    keyboard::key(&mut server, 58, KeyState::Released, 4);
    assert_eq!(server.keyboard_leds().caps, Some(false));

    ime.keyboard.modifiers(0, 0, caps_mask, 0);
    ime.sync(&mut server);
    assert_eq!(server.state.keyboard.led_state().caps, Some(true));
    assert_eq!(server.keyboard_leds().caps, Some(false));
    ime.keyboard.destroy();
    ime.sync(&mut server);
    assert_eq!(server.state.keyboard.led_state().caps, Some(false));
    assert_eq!(server.keyboard_leds().caps, Some(false));

    keyboard::key(&mut server, 69, KeyState::Pressed, 5);
    keyboard::key(&mut server, 69, KeyState::Released, 6);
    assert_eq!(server.keyboard_leds().num, Some(true));
    server.set_input_active(false);
    server.set_input_active(true);
    assert_eq!(server.keyboard_leds().num, Some(true));
}

#[test]
fn shortcut_pairs_and_focus_cancellation_do_not_leak_keys_to_the_input_method() {
    use std::{cell::Cell, rc::Rc};
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _text_log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    let count = Rc::new(Cell::new(0));
    let captured = count.clone();
    server.set_keyboard_filter(move |_, symbol, _, _, _, _| {
        if symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_F6 {
            captured.set(captured.get() + 1);
            KeyboardAction::Consume
        } else {
            KeyboardAction::Forward
        }
    });
    keyboard::take(&keys);
    take(&ime.log);
    keyboard::key(&mut server, 64, KeyState::Pressed, 1);
    keyboard::key(&mut server, 64, KeyState::Released, 2);
    keyboard::key(&mut server, 30, KeyState::Pressed, 3);
    keyboard::key(&mut server, 30, KeyState::Released, 4);
    ime.sync(&mut server);
    let events = take(&ime.log);
    assert_eq!(count.get(), 1);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Key(64, _, _)))
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Key(30, _, _)))
            .count(),
        2
    );
    // Replayed keys are application input, even when their symbol is bound.
    ime.keyboard.key(5, 64, 1);
    ime.keyboard.key(6, 64, 0);
    ime.sync(&mut server);
    client.sync(&mut server);
    assert_eq!(count.get(), 1);
    assert_eq!(
        keyboard::take(&keys)
            .iter()
            .filter(|event| matches!(event, keyboard::Event::Key(64, _, _, _)))
            .count(),
        2
    );
    keyboard::key(&mut server, 64, KeyState::Pressed, 7);
    server.set_input_active(false);
    ime.sync(&mut server);
    assert!(
        !take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Key(64, _, _)))
    );
    server.set_input_active(true);
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    server.set_keyboard_filter(|_, _, _, _, _, _| KeyboardAction::Forward);
    keyboard::key(&mut server, 64, KeyState::Pressed, 8);
    keyboard::key(&mut server, 64, KeyState::Released, 9);
    ime.sync(&mut server);
    assert_eq!(
        take(&ime.log)
            .iter()
            .filter(|event| matches!(event, Event::Key(64, _, _)))
            .count(),
        2
    );
}

#[test]
fn consumed_modifier_changes_reach_the_input_method_without_unmatched_key_events() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    server.set_keyboard_filter(|_, symbol, _, _, _, _| {
        if symbol.modified_sym().raw() == smithay::input::keyboard::xkb::keysyms::KEY_Caps_Lock {
            KeyboardAction::Consume
        } else {
            KeyboardAction::Forward
        }
    });
    for locked in [true, false] {
        take(&ime.log);
        keyboard::take(&keys);
        keyboard::key(&mut server, 58, KeyState::Pressed, 1);
        keyboard::key(&mut server, 58, KeyState::Released, 2);
        ime.sync(&mut server);
        client.sync(&mut server);
        let mask = server.physical_keyboard_modifiers().serialized.locked;
        assert_eq!(mask != 0, locked);
        let events = take(&ime.log);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Mods(0, 0, value, 0) if *value == mask)),
            "the input method did not receive the consumed lock transition: {events:?}"
        );
        assert!(!events.iter().any(|event| matches!(event, Event::Key(..))));
        let events = keyboard::take(&keys);
        assert!(events.iter().any(
            |event| matches!(event, keyboard::Event::Modifiers(0, 0, value, 0) if *value == mask)
        ));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, keyboard::Event::Key(..)))
        );
    }
}

#[test]
fn keyboard_window_operations_retire_text_sessions_and_block_virtual_replay_until_focus_returns() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (native, _image, id, text, log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    server.set_keyboard_filter(|_, _, _, _, _, operation| {
        if operation.is_some() {
            KeyboardAction::Consume
        } else {
            KeyboardAction::Forward
        }
    });
    ime.keyboard.key(1, 30, 1);
    ime.keyboard.key(2, 30, 0);
    ime.sync(&mut server);
    client.sync(&mut server);
    let serial = keyboard::take(&keys)
        .into_iter()
        .find_map(|event| match event {
            keyboard::Event::Key(
                30,
                wayland_client::protocol::wl_keyboard::KeyState::Pressed,
                serial,
                _,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();
    let old = ime.serial();
    take(&log);
    take(&ime.log);
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert!(server.keyboard_window_interaction().is_some());
    assert!(take(&log).contains(&Event::Leave(native.surface.id().protocol_id())));
    assert!(take(&ime.log).contains(&Event::Deactivate));
    keyboard::take(&keys);
    for state in [KeyState::Pressed, KeyState::Released] {
        keyboard::key(&mut server, 106, state, 3);
    }
    ime.keyboard.key(4, 48, 1);
    ime.keyboard.key(5, 48, 0);
    ime.method.commit_string("old session".into());
    ime.method.commit(old);
    ime.sync(&mut server);
    client.sync(&mut server);
    assert!(
        !take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Key(..)))
    );
    assert!(
        !take(&log)
            .iter()
            .any(|event| matches!(event, Event::Commit(_)))
    );
    assert!(
        !keyboard::take(&keys)
            .iter()
            .any(|event| matches!(event, keyboard::Event::Key(..)))
    );
    assert!(server.finish_keyboard_window_interaction(&id));
    client.sync(&mut server);
    assert!(take(&log).contains(&Event::Enter(native.surface.id().protocol_id())));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert!(take(&ime.log).contains(&Event::Activate));
    ime.method.commit_string("after move".into());
    ime.method.commit(ime.serial());
    ime.sync(&mut server);
    client.sync(&mut server);
    assert!(take(&log).contains(&Event::Commit("after move".into())));
}

#[test]
fn unconsumed_keys_replay_once_and_replay_teardown_releases_held_keys_and_modifiers() {
    for teardown in 0..3 {
        let mut server = server();
        let mut ime = Ime::new(&mut server);
        let mut a = TestClient::connect(&mut server);
        let (native, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
        let (_ka, keys) = keyboard::bind(&mut a, &mut server);
        server.set_keyboard_focus(Some(&id));
        enable(&text);
        a.sync(&mut server);
        ime.sync(&mut server);
        let grab = ime.grab(&mut server);
        ime.keymap(&mut server);
        keyboard::take(&keys);
        take(&ime.log);
        keyboard::key(&mut server, 30, KeyState::Pressed, 1);
        keyboard::key(&mut server, 30, KeyState::Released, 2);
        ime.sync(&mut server);
        a.sync(&mut server);
        let serial = take(&ime.log)
            .iter()
            .find_map(|event| match event {
                Event::Key(30, 1, serial) => Some(*serial),
                _ => None,
            })
            .unwrap();
        assert!(
            !keyboard::take(&keys)
                .iter()
                .any(|event| matches!(event, keyboard::Event::Key(_, _, _, _)))
        );
        let events = SharedEvents::default();
        let surface = a.create_surface();
        let xdg = a.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &a.queue.handle(),
            events.clone(),
        );
        let pos = a
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .create_positioner(&a.queue.handle(), ());
        pos.set_size(1, 1);
        pos.set_anchor_rect(0, 0, 1, 1);
        let popup = xdg.get_popup(Some(&native.xdg), &pos, &a.queue.handle(), events.clone());
        popup.grab(a.probe.seat.as_ref().unwrap(), serial);
        surface.commit();
        a.sync(&mut server);
        assert_eq!(events.lock().unwrap().dismissed, 1);
        ime.keyboard.key(1, 30, 1);
        ime.keyboard.key(1, 30, 1);
        ime.keyboard.key(2, 30, 0);
        ime.sync(&mut server);
        a.sync(&mut server);
        let events = keyboard::take(&keys);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, keyboard::Event::Key(30, _, _, _)))
                .count(),
            2
        );
        assert!(
            !take(&ime.log)
                .iter()
                .any(|event| matches!(event, Event::Key(_, _, _)))
        );
        ime.keyboard.modifiers(1, 0, 0, 0);
        ime.keyboard.key(3, 48, 1);
        ime.sync(&mut server);
        a.sync(&mut server);
        keyboard::take(&keys);
        match teardown {
            0 => ime.keyboard.destroy(),
            1 => grab.release(),
            _ => ime.method.destroy(),
        }
        ime.sync(&mut server);
        a.sync(&mut server);
        let events = keyboard::take(&keys);
        assert!(events.iter().any(|event| matches!(
            event,
            keyboard::Event::Key(
                48,
                wayland_client::protocol::wl_keyboard::KeyState::Released,
                _,
                _
            )
        )));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, keyboard::Event::Modifiers(0, 0, 0, 0)))
        );
        if teardown == 0 {
            assert!(server.state.input_method.devices.is_empty());
        }
    }
}

#[test]
fn persistent_keyboard_grab_replays_without_text_input_and_host_focus_loss_clears_modifiers() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut a = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut a, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    text.disable();
    text.commit();
    a.sync(&mut server);
    ime.sync(&mut server);
    assert!(server.state.input_method_grabbed());
    keyboard::take(&keys);
    take(&ime.log);
    keyboard::key(&mut server, 30, KeyState::Pressed, 1);
    keyboard::key(&mut server, 30, KeyState::Released, 2);
    ime.sync(&mut server);
    assert!(
        take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Key(30, 1, _)))
    );
    ime.keyboard.key(1, 30, 1);
    ime.keyboard.key(2, 30, 0);
    ime.sync(&mut server);
    a.sync(&mut server);
    assert_eq!(
        keyboard::take(&keys)
            .iter()
            .filter(|event| matches!(event, keyboard::Event::Key(30, _, _, _)))
            .count(),
        2
    );

    keyboard::key(&mut server, 42, KeyState::Pressed, 3);
    ime.sync(&mut server);
    ime.keyboard.modifiers(1, 0, 0, 0);
    ime.keyboard.key(3, 42, 1);
    ime.sync(&mut server);
    assert_ne!(
        server.state.keyboard.modifier_state().serialized.depressed,
        0
    );
    server.set_input_active(false);
    a.sync(&mut server);
    assert_eq!(
        server.state.keyboard.modifier_state().serialized.depressed,
        0
    );
    server.set_input_active(true);
    server.set_keyboard_focus(Some(&id));
    a.sync(&mut server);
    assert!(
        keyboard::take(&keys)
            .iter()
            .all(|event| !matches!(event, keyboard::Event::Enter(_, held, _) if !held.is_empty()))
    );
    assert_eq!(
        server.state.keyboard.modifier_state().serialized.depressed,
        0
    );
}

#[test]
fn leaving_a_surface_discards_pending_text_state_and_active_text_object_destruction_allows_another()
{
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (_n, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
    let (_bn, _bi, bid, _bt, _bl) = app(&mut b, &mut server, (20, 4));
    server.set_keyboard_focus(Some(&id));
    a.sync(&mut server);
    text.enable();
    text.set_cursor_rectangle(3, 4, 2, 2);
    a.sync(&mut server);
    server.set_keyboard_focus(Some(&bid));
    server.set_keyboard_focus(Some(&id));
    a.sync(&mut server);
    ime.sync(&mut server);
    take(&ime.log);
    text.commit();
    a.sync(&mut server);
    ime.sync(&mut server);
    assert!(!take(&ime.log).contains(&Event::Activate));
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    let globals = globals(&mut a, &mut server);
    let replacement = globals
        .lock()
        .unwrap()
        .text
        .as_ref()
        .unwrap()
        .get_text_input(
            a.probe.seat.as_ref().unwrap(),
            &a.queue.handle(),
            Log::default(),
        );
    a.sync(&mut server);
    text.destroy();
    a.sync(&mut server);
    ime.sync(&mut server);
    take(&ime.log);
    enable(&replacement);
    a.sync(&mut server);
    ime.sync(&mut server);
    assert!(take(&ime.log).contains(&Event::Activate));
}

#[test]
fn minimizing_a_native_text_input_retires_candidates_and_reactivation_owns_a_fresh_session() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (native, _image, id, text, log) = app(&mut client, &mut server, (1, 2));
    server.activate_window(&id);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    image.attach(&candidate);
    let done = Arc::new(AtomicBool::new(false));
    candidate.frame(&ime.client.queue.handle(), done.clone());
    candidate.commit();
    ime.sync(&mut server);
    let cid = ime.client.server_surface(&server, &candidate).id();
    let previous = server.state.input_popup_id(&cid).unwrap();
    let serial = ime.serial();
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.);
    let (_, _, states) = canvas.render(&server);
    let stale = server.capture_scene_frame_callbacks(None, &states);
    take(&ime.log);
    take(&log);
    native.top.set_minimized();
    client.sync(&mut server);
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&cid).is_none());
    assert!(take(&ime.log).contains(&Event::Deactivate));
    ime.method.commit_string("hidden session".into());
    ime.method.commit(serial);
    ime.sync(&mut server);
    client.sync(&mut server);
    assert!(
        !take(&log)
            .iter()
            .any(|event| matches!(event, Event::Commit(_)))
    );
    server.set_window_minimized(&id, false);
    assert!(server.state.input_popup_origin(&cid).is_none());
    server.activate_window(&id);
    client.sync(&mut server);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert_ne!(server.state.input_popup_id(&cid).unwrap(), previous);
    for callbacks in stale {
        assert_eq!(
            server.send_frame_callbacks(callbacks, Duration::from_secs(1)),
            0
        );
    }
    ime.sync(&mut server);
    assert!(!done.load(Ordering::Relaxed));
    assert_eq!(canvas.draw(&server).0[8 * 80 + 4], 0xff00ff00);
}

#[test]
fn candidate_surface_cannot_capture_the_active_applications_pointer() {
    use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1 as constraints;
    let mut server = server();
    server.enable_relative_pointer();
    server.enable_pointer_constraints();
    let mut ime = Ime::new(&mut server);
    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    image.attach(&candidate);
    candidate.commit();
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let target = ime.client.server_surface(&server, &candidate);
    let origin = server.state.input_popup_origin(&target.id()).unwrap();
    let (pointer, events) = pointer::bind(&mut ime.client, &mut server);
    server.pointer_motion(origin + Point::from((0.5, 0.5)), InputTime::now());
    let managers = Arc::new(Mutex::new(None::<constraints::ZwpPointerConstraintsV1>));
    ime.client
        .connection
        .display()
        .get_registry(&ime.client.queue.handle(), managers.clone());
    ime.sync(&mut server);
    let manager = managers.lock().unwrap().clone().unwrap();
    let _locked = manager.lock_pointer(
        &candidate,
        &pointer,
        None,
        constraints::Lifetime::Persistent,
        &ime.client.queue.handle(),
        (),
    );
    ime.sync(&mut server);
    server.pointer_motion((20., 20.).into(), InputTime::now());
    ime.sync(&mut server);
    assert!(pointer::take(&events).contains(&pointer::Event::Leave(candidate.id().protocol_id())));
    assert_eq!(server.cursor_position(), Some((20., 20.).into()));
    assert_eq!(server.keyboard_focus(), Some(&id));
}

#[test]
fn persistent_candidate_surface_tracks_new_parents_and_never_reuses_old_frame_ownership() {
    use crate::composition::{OutputCompositor, OutputGeometry};
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    image.attach(&candidate);
    candidate.commit();
    ime.sync(&mut server);
    let cid = ime.client.server_surface(&server, &candidate).id();
    assert!(server.state.input_popup_origin(&cid).is_none());
    let mut a = TestClient::connect(&mut server);
    let (_n, _ai, id, text, _log) = app(&mut a, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(
        server.state.input_popup_origin(&cid),
        Some((4.0, 8.0).into())
    );
    let old_id = server.state.input_popup_id(&cid).unwrap();
    let old_done = Arc::new(AtomicBool::new(false));
    candidate.frame(&ime.client.queue.handle(), old_done.clone());
    candidate.commit();
    ime.sync(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let elements = server
        .scene_render_elements(&mut renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut target_image = renderer
        .create_buffer(Fourcc::Argb8888, (80, 40).into())
        .unwrap();
    let mut target = renderer.bind(&mut target_image).unwrap();
    let mut output = OutputCompositor::new(OutputGeometry {
        size: (80, 40).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let frame = output
        .render(
            &mut renderer,
            &mut target,
            0,
            &elements,
            Color32F::new(0.0, 0.0, 0.0, 1.0),
        )
        .unwrap();
    frame.sync.wait().unwrap();
    let stale = server.capture_scene_frame_callbacks(None, &frame.states);
    drop(target);
    let pixels = read_pixels(&mut renderer, &mut target_image);
    assert_eq!(pixels[8 * 80 + 4], 0xff00ff00);
    a.disconnect(&mut server);
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&cid).is_none());
    let mut b = TestClient::connect(&mut server);
    let (bn, _bi, bid, btext, _bl) = app(&mut b, &mut server, (20, 4));
    server.set_keyboard_focus(Some(&bid));
    enable(&btext);
    b.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(
        server.state.input_popup_origin(&cid),
        Some((23.0, 10.0).into())
    );
    assert_ne!(server.state.input_popup_id(&cid).unwrap(), old_id);
    assert_eq!(
        take(&ime.log)
            .into_iter()
            .rfind(|event| matches!(event, Event::Rectangle(_, _, _, _))),
        Some(Event::Rectangle(0, -2, 2, 2))
    );
    btext.set_cursor_rectangle(3, 4, 2, 2);
    btext.commit();
    b.sync(&mut server);
    ime.sync(&mut server);
    assert!(
        take(&ime.log)
            .into_iter()
            .all(|event| !matches!(event, Event::Rectangle(_, _, _, _)))
    );
    assert_eq!(
        stale
            .into_iter()
            .map(|callbacks| server.send_frame_callbacks(callbacks, Duration::from_millis(1)))
            .sum::<usize>(),
        0
    );
    assert!(!old_done.load(Ordering::Relaxed));
    let hit = server.window_under((23.5, 10.5).into()).unwrap();
    assert_eq!(hit.window, bid);
    assert_eq!(hit.surface, cid);
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0[10 * 80 + 23], 0xff00ff00);
    server.place_window(&bid, (70, 34).into());
    ime.sync(&mut server);
    assert_eq!(
        server.state.input_popup_origin(&cid),
        Some((70.0, 35.0).into())
    );
    btext.enable();
    btext.commit();
    b.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(
        server.state.input_popup_origin(&cid),
        Some((70.0, 34.0).into())
    );
    let configuration = server.output_configuration().unwrap();
    server.remove_output(&server.output_identity().unwrap());
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&cid).is_none());
    server.publish_output(OutputDescription::nested(), configuration);
    ime.sync(&mut server);
    assert_eq!(
        server.state.input_popup_origin(&cid),
        Some((70.0, 34.0).into())
    );
    let (_keyboard, keys) = keyboard::bind(&mut b, &mut server);
    keyboard::key(&mut server, 30, KeyState::Pressed, 3);
    keyboard::key(&mut server, 30, KeyState::Released, 4);
    b.sync(&mut server);
    let serial = keyboard::take(&keys)
        .into_iter()
        .find_map(|event| match event {
            keyboard::Event::Key(
                30,
                wayland_client::protocol::wl_keyboard::KeyState::Pressed,
                serial,
                _,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();
    let popup_surface = b.create_surface();
    let events = SharedEvents::default();
    let base = b.probe.xdg.as_ref().unwrap();
    let xdg = base.get_xdg_surface(&popup_surface, &b.queue.handle(), events.clone());
    let positioner = base.create_positioner(&b.queue.handle(), ());
    positioner.set_size(4, 3);
    positioner.set_anchor_rect(0, 0, 1, 1);
    let popup = xdg.get_popup(
        Some(&bn.xdg),
        &positioner,
        &b.queue.handle(),
        Log::default(),
    );
    popup.grab(b.probe.seat.as_ref().unwrap(), serial);
    popup_surface.commit();
    b.sync(&mut server);
    xdg.ack_configure(*events.lock().unwrap().serials.last().unwrap());
    let popup_image = b.buffer(4, 3, wl_shm::Format::Xrgb8888);
    popup_image.attach(&popup_surface);
    popup_surface.commit();
    b.sync(&mut server);
    let popup_id = b.server_surface(&server, &popup_surface).id();
    enable(&btext);
    b.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(server.state.input_method.focus, Some(popup_id.clone()));
    let origin = server.state.input_popup_origin(&cid).unwrap();
    let (_pointer, pointer_events) = pointer::bind(&mut ime.client, &mut server);
    server.pointer_motion(origin + Point::from((0.5, 0.5)), InputTime::now());
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Pressed,
        InputTime::now(),
    );
    server.pointer_button(
        0x110,
        smithay::backend::input::ButtonState::Released,
        InputTime::now(),
    );
    ime.sync(&mut server);
    assert_eq!(server.pointer_focus(), Some(cid.clone()));
    assert_eq!(
        server.state.keyboard.current_focus().unwrap().id(),
        popup_id
    );
    assert!(server.state.popup_grab.is_some());
    assert_eq!(
        pointer::take(&pointer_events)
            .iter()
            .filter(|event| matches!(event, pointer::Event::Button(_, _, _)))
            .count(),
        2
    );
    popup.destroy();
    b.sync(&mut server);
    enable(&btext);
    b.sync(&mut server);
    ime.sync(&mut server);
    let globals = globals(&mut ime.client, &mut server);
    ime.method.destroy();
    ime.method = globals
        .lock()
        .unwrap()
        .method
        .as_ref()
        .unwrap()
        .get_input_method(
            ime.client.probe.seat.as_ref().unwrap(),
            &ime.client.queue.handle(),
            ime.log.clone(),
        );
    let replacement = ime.client.create_surface();
    let _replacement_role = ime.method.get_input_popup_surface(
        &replacement,
        &ime.client.queue.handle(),
        ime.log.clone(),
    );
    image.attach(&replacement);
    replacement.commit();
    ime.sync(&mut server);
    b.sync(&mut server);
    let replacement_id = ime.client.server_surface(&server, &replacement).id();
    assert!(server.state.input_popup_origin(&cid).is_none());
    assert!(server.state.input_popup_origin(&replacement_id).is_none());
    enable(&btext);
    b.sync(&mut server);
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&replacement_id).is_some());
    server.set_keyboard_focus(None);
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&cid).is_none());
    assert!(server.state.input_method.focus.is_none());
    drop(elements);
}

#[test]
fn public_clients_can_bind_input_method_and_virtual_keyboard_but_only_one_method_is_active() {
    let mut server = server();
    let mut app = TestClient::connect(&mut server);
    let ordinary = globals(&mut app, &mut server);
    assert!(ordinary.lock().unwrap().text.is_some());
    assert!(ordinary.lock().unwrap().method.is_some());
    assert!(ordinary.lock().unwrap().keyboard.is_some());
    let mut ime = Ime::new(&mut server);
    let second_log = Log::default();
    let globals = globals(&mut ime.client, &mut server);
    let second = globals
        .lock()
        .unwrap()
        .method
        .as_ref()
        .unwrap()
        .get_input_method(
            ime.client.probe.seat.as_ref().unwrap(),
            &ime.client.queue.handle(),
            second_log.clone(),
        );
    ime.sync(&mut server);
    assert_eq!(take(&second_log), [Event::Unavailable]);
    second.destroy();
    ime.sync(&mut server);
    assert!(server.state.seat.input_method().has_instance());
}

#[test]
fn input_method_edits_are_atomic_and_stale_commits_cannot_enter_a_new_text_session() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut a = TestClient::connect(&mut server);
    let (_native, _image, id, text, log) = app(&mut a, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    a.sync(&mut server);
    assert!(
        take(&log)
            .iter()
            .any(|event| matches!(event, Event::Enter(_)))
    );
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    take(&log);
    let serial = ime.serial();
    ime.method.set_preedit_string("ni".into(), 2, 2);
    ime.method.commit_string("你".into());
    ime.method.delete_surrounding_text(1, 0);
    ime.sync(&mut server);
    a.sync(&mut server);
    assert!(
        take(&log).is_empty(),
        "edits must wait for input-method commit"
    );
    ime.method.commit(serial);
    ime.sync(&mut server);
    a.sync(&mut server);
    assert_eq!(
        take(&log),
        [
            Event::Delete(1, 0),
            Event::Commit("你".into()),
            Event::Preedit("ni".into(), 2, 2),
            Event::TextDone(1)
        ]
    );
    let mut b = TestClient::connect(&mut server);
    let (_n, _im, bid, btext, blog) = app(&mut b, &mut server, (20, 4));
    server.set_keyboard_focus(Some(&bid));
    b.sync(&mut server);
    enable(&btext);
    b.sync(&mut server);
    ime.sync(&mut server);
    take(&blog);
    ime.method.commit_string("stale".into());
    ime.method.commit(serial);
    ime.sync(&mut server);
    b.sync(&mut server);
    assert!(take(&blog).is_empty());
    ime.method.commit_string("好".into());
    ime.method.commit(ime.serial());
    ime.sync(&mut server);
    b.sync(&mut server);
    assert_eq!(
        take(&blog),
        [Event::Commit("好".into()), Event::TextDone(1)]
    );
}

#[test]
fn releasing_or_disconnecting_an_input_method_grab_restores_normal_keyboard_delivery() {
    for mode in 0..3 {
        let mut server = server();
        let mut ime = Ime::new(&mut server);
        let mut a = TestClient::connect(&mut server);
        let (_n, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
        let (_k, keys) = keyboard::bind(&mut a, &mut server);
        server.set_keyboard_focus(Some(&id));
        enable(&text);
        a.sync(&mut server);
        ime.sync(&mut server);
        let grab = ime.grab(&mut server);
        keyboard::key(&mut server, 30, KeyState::Pressed, 1);
        keyboard::key(&mut server, 30, KeyState::Released, 2);
        a.sync(&mut server);
        ime.sync(&mut server);
        assert!(
            !keyboard::take(&keys)
                .iter()
                .any(|event| matches!(event, keyboard::Event::Key(_, _, _, _)))
        );
        assert!(
            take(&ime.log)
                .iter()
                .any(|event| matches!(event, Event::Key(30, 1, _)))
        );
        match mode {
            0 => {
                grab.release();
                ime.sync(&mut server);
            }
            1 => ime.client.disconnect(&mut server),
            _ => {
                ime.method.destroy();
                ime.sync(&mut server);
            }
        }
        keyboard::key(&mut server, 48, KeyState::Pressed, 3);
        keyboard::key(&mut server, 48, KeyState::Released, 4);
        a.sync(&mut server);
        assert_eq!(
            keyboard::take(&keys)
                .iter()
                .filter(|event| matches!(event, keyboard::Event::Key(48, _, _, _)))
                .count(),
            2
        );
    }
}

#[test]
fn keys_consumed_by_the_input_method_are_not_announced_as_held_to_other_clients() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let (_n, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
    let (_bn, _bi, bid, _bt, _bl) = app(&mut b, &mut server, (20, 4));
    let (_kb, keys) = keyboard::bind(&mut b, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    keyboard::key(&mut server, 30, KeyState::Pressed, 1);
    ime.sync(&mut server);
    server.set_keyboard_focus(Some(&bid));
    b.sync(&mut server);
    assert!(
        keyboard::take(&keys)
            .iter()
            .all(|event| !matches!(event,keyboard::Event::Enter(_,held,_) if held.contains(&30)))
    );
    keyboard::key(&mut server, 30, KeyState::Released, 2);
    b.sync(&mut server);
    assert!(
        !keyboard::take(&keys)
            .iter()
            .any(|event| matches!(event, keyboard::Event::Key(30, _, _, _)))
    );
}

#[test]
fn replacing_grabs_and_destroying_inert_grabs_cannot_unset_the_active_input_method() {
    for inert in [false, true] {
        let mut server = server();
        let mut ime = Ime::new(&mut server);
        let mut a = TestClient::connect(&mut server);
        let (_n, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
        server.set_keyboard_focus(Some(&id));
        enable(&text);
        a.sync(&mut server);
        ime.sync(&mut server);
        let old = ime.grab(&mut server);
        if inert {
            let globals = globals(&mut ime.client, &mut server);
            let second = globals
                .lock()
                .unwrap()
                .method
                .as_ref()
                .unwrap()
                .get_input_method(
                    ime.client.probe.seat.as_ref().unwrap(),
                    &ime.client.queue.handle(),
                    Log::default(),
                );
            let child = second.grab_keyboard(&ime.client.queue.handle(), Log::default());
            child.release();
            second.destroy();
            ime.sync(&mut server);
        } else {
            let _new = ime.grab(&mut server);
            old.release();
            ime.sync(&mut server);
        }
        take(&ime.log);
        keyboard::key(&mut server, 30, KeyState::Pressed, 1);
        keyboard::key(&mut server, 30, KeyState::Released, 2);
        ime.sync(&mut server);
        assert!(
            take(&ime.log)
                .iter()
                .any(|event| matches!(event, Event::Key(30, 1, _))),
            "inert={inert}"
        );
    }
}

#[test]
fn surrounding_text_rejects_invalid_utf8_offsets_and_oversized_contexts() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut a = TestClient::connect(&mut server);
    let (_n, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    take(&ime.log);
    for (value, cursor, anchor) in [
        ("你".to_owned(), 1, 0),
        ("你".to_owned(), -1, 0),
        ("你".to_owned(), 0, 4),
        ("x".repeat(4001), 0, 0),
    ] {
        text.set_surrounding_text(value, cursor, anchor);
        text.commit();
        a.sync(&mut server);
        ime.sync(&mut server);
        assert!(
            !take(&ime.log)
                .iter()
                .any(|event| matches!(event, Event::Surrounding(_, _, _)))
        );
    }
    text.set_surrounding_text("你".into(), 3, 0);
    text.commit();
    a.sync(&mut server);
    ime.sync(&mut server);
    assert!(take(&ime.log).contains(&Event::Surrounding("你".into(), 3, 0)));
}

#[test]
fn session_lock_excludes_text_input_existing_and_new_ime_grabs_and_virtual_replay() {
    let mut server = server();
    server.enable_session_lock();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _events) = app(&mut client, &mut server, (0, 0));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    let grab = ime.grab(&mut server);
    assert!(server.state.input_method_grabbed());
    let mut locker = super::session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    locker.confirm(&mut server);
    grab.release();
    ime.sync(&mut server);
    take(&ime.log);
    super::keyboard::key(&mut server, 42, KeyState::Pressed, 0);
    let _new_grab = ime.grab(&mut server);
    assert!(
        !take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Mods(..)))
    );
    super::keyboard::key(&mut server, 42, KeyState::Released, 0);
    ime.keymap(&mut server);
    assert!(!server.state.input_method_grabbed());
    let (_keyboard, keys) = super::keyboard::bind(&mut locker.client, &mut server);
    let log = Log::default();
    let globals = globals(&mut locker.client, &mut server);
    let lock_text = globals
        .lock()
        .unwrap()
        .text
        .as_ref()
        .unwrap()
        .get_text_input(
            locker.client.probe.seat.as_ref().unwrap(),
            &locker.client.queue.handle(),
            log.clone(),
        );
    enable(&lock_text);
    locker.client.sync(&mut server);
    assert!(
        !take(&log)
            .iter()
            .any(|event| matches!(event, Event::Enter(_)))
    );
    take(&ime.log);
    super::keyboard::take(&keys);
    super::keyboard::key(&mut server, 30, KeyState::Pressed, 1);
    super::keyboard::key(&mut server, 30, KeyState::Released, 2);
    ime.keyboard.key(3, 48, 1);
    ime.keyboard.key(4, 48, 0);
    ime.sync(&mut server);
    locker.client.sync(&mut server);
    assert!(
        !take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Key(..) | Event::Activate))
    );
    let received = super::keyboard::take(&keys);
    assert!(
        received
            .iter()
            .any(|event| matches!(event, super::keyboard::Event::Key(30, ..)))
    );
    assert!(
        !received
            .iter()
            .any(|event| matches!(event, super::keyboard::Event::Key(48, ..)))
    );
    locker.unlock(&mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert!(server.state.input_method_grabbed());
    take(&ime.log);
    super::keyboard::key(&mut server, 30, KeyState::Pressed, 5);
    super::keyboard::key(&mut server, 30, KeyState::Released, 6);
    ime.sync(&mut server);
    assert!(
        take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Key(30, 1, _)))
    );
}

#[test]
fn virtual_replay_and_focus_changes_do_not_resume_physical_idle_notifications() {
    use crate::wayland::tests::idle::{Event as IdleEvent, Observer};
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (0, 0));
    let (_keyboard, keys) = super::keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    let mut observer = Observer::new(&mut server);
    let _notification = observer.watch(0, true, 1, 0);
    observer.sync(&mut server);
    assert_eq!(observer.take(), [(1, IdleEvent::Idle)]);
    server.set_keyboard_focus(None);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    super::keyboard::take(&keys);
    ime.keyboard.key(1, 30, 1);
    ime.keyboard.key(2, 30, 0);
    ime.sync(&mut server);
    client.sync(&mut server);
    assert!(
        super::keyboard::take(&keys)
            .iter()
            .any(|event| matches!(event, super::keyboard::Event::Key(30, ..)))
    );
    observer.sync(&mut server);
    assert!(observer.take().is_empty());
    super::keyboard::key(&mut server, 31, KeyState::Pressed, 3);
    super::keyboard::key(&mut server, 31, KeyState::Released, 4);
    observer.sync(&mut server);
    assert_eq!(
        observer.take(),
        [(1, IdleEvent::Resumed), (1, IdleEvent::Idle)]
    );
}

#[test]
fn virtual_keymap_replay_cannot_reset_the_selected_physical_layout_group() {
    use smithay::input::keyboard::XkbConfig;
    use std::{cell::RefCell, rc::Rc};
    let mut server = WaylandServer::with_keyboard(XkbConfig {
        rules: "evdev",
        model: "pc105",
        layout: "us,ru",
        variant: "",
        options: Some("grp:alt_shift_toggle".into()),
    })
    .unwrap();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    for (code, state) in [
        (56, KeyState::Pressed),
        (42, KeyState::Pressed),
        (42, KeyState::Released),
        (56, KeyState::Released),
    ] {
        keyboard::key(&mut server, code, state, 1);
    }
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    ime.keyboard.modifiers(0, 0, 0, 0);
    ime.sync(&mut server);
    assert_eq!(
        server
            .state
            .keyboard
            .modifier_state()
            .serialized
            .layout_effective,
        0
    );
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
    let observed = Rc::new(RefCell::new(Vec::new()));
    let captured = observed.clone();
    server.set_keyboard_filter(move |mods, symbol, _, _, _, _| {
        captured.borrow_mut().push((
            mods.serialized.layout_effective,
            symbol.modified_sym().key_char(),
        ));
        KeyboardAction::Forward
    });
    for state in [KeyState::Pressed, KeyState::Released] {
        keyboard::key(&mut server, 35, state, 2);
    }
    ime.sync(&mut server);
    assert_eq!(*observed.borrow(), [(1, Some('р'))]);
    assert!(
        take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Mods(_, _, _, 1)))
    );
    ime.keyboard.modifiers(0, 0, 0, 0);
    ime.sync(&mut server);
    server.set_keyboard_focus(None);
    assert_eq!(
        server
            .state
            .keyboard
            .modifier_state()
            .serialized
            .layout_effective,
        1
    );
}

#[test]
fn an_input_method_replayed_release_can_authorize_a_popup_and_is_consumed_with_its_press() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut a = TestClient::connect(&mut server);
    let (native, _image, id, text, _log) = app(&mut a, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut a, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    a.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    keyboard::take(&keys);
    ime.keyboard.key(1, 68, 1);
    ime.keyboard.key(2, 68, 0);
    ime.sync(&mut server);
    a.sync(&mut server);
    let release = keyboard::take(&keys)
        .into_iter()
        .find_map(|event| match event {
            keyboard::Event::Key(
                68,
                wayland_client::protocol::wl_keyboard::KeyState::Released,
                serial,
                _,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();
    let pos = a
        .probe
        .xdg
        .as_ref()
        .unwrap()
        .create_positioner(&a.queue.handle(), ());
    pos.set_size(1, 1);
    pos.set_anchor_rect(0, 0, 1, 1);
    for replay in [false, true] {
        let surface = a.create_surface();
        let events = super::popup::Log::default();
        let xdg = a.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &a.queue.handle(),
            events.clone(),
        );
        let popup = xdg.get_popup(Some(&native.xdg), &pos, &a.queue.handle(), events.clone());
        popup.grab(a.probe.seat.as_ref().unwrap(), release);
        surface.commit();
        a.sync(&mut server);
        assert_eq!(server.state.popup_grab.is_none(), replay);
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, super::popup::Event::Done(_)))
                .count(),
            usize::from(replay)
        );
        popup.destroy();
        xdg.destroy();
        surface.destroy();
        a.sync(&mut server);
        assert!(server.state.popup_grab.is_none());
    }
}

#[test]
fn keyboard_configuration_updates_clients_and_existing_input_method_grabs_without_key_events() {
    use smithay::input::keyboard::{KeymapFile, xkb};
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let grab = ime.grab(&mut server);
    assert_eq!(*ime.log.repeats.lock().unwrap(), [(25, 600)]);
    ime.keymap(&mut server);
    ime.keyboard.key(1, 30, 1);
    ime.sync(&mut server);
    assert!(
        !server.keyboard_configuration_ready(),
        "virtual replay holds its original map"
    );
    ime.keyboard.key(2, 30, 0);
    ime.sync(&mut server);
    keyboard::key(&mut server, 42, KeyState::Pressed, 3);
    assert!(
        !server.keyboard_configuration_ready(),
        "physical modifiers hold their original map"
    );
    keyboard::key(&mut server, 42, KeyState::Released, 4);
    assert!(server.keyboard_configuration_ready());
    ime.sync(&mut server);
    client.sync(&mut server);
    take(&ime.log);
    keyboard::take(&keys);
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let compiled = xkb::Keymap::new_from_names(
        &context,
        "evdev",
        "pc105",
        "us",
        "dvorak",
        Some(String::new()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let keymap = KeymapFile::new(&compiled);
    assert!(server.configure_keyboard(keymap.clone(), 35, 250));
    client.sync(&mut server);
    ime.sync(&mut server);
    let events = keyboard::take(&keys);
    assert!(events.iter().any(|event| matches!(event, keyboard::Event::Keymap(map) if *map == compiled.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))));
    assert!(events.contains(&keyboard::Event::Repeat(35, 250)));
    let wire = ime.log.keymap.lock().unwrap();
    assert_eq!(
        std::ffi::CStr::from_bytes_with_nul(&wire)
            .unwrap()
            .to_str()
            .unwrap(),
        compiled.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
    );
    drop(wire);
    assert_eq!(*ime.log.repeats.lock().unwrap(), [(25, 600), (35, 250)]);
    assert!(
        !take(&ime.log)
            .iter()
            .any(|event| matches!(event, Event::Key(..)))
    );
    assert!(!server.configure_keyboard(keymap.clone(), 35, 250));
    assert!(server.configure_keyboard(keymap, 0, 0));
    ime.sync(&mut server);
    grab.release();
    ime.sync(&mut server);
    let _next_grab = ime.grab(&mut server);
    assert_eq!(
        *ime.log.repeats.lock().unwrap(),
        [(25, 600), (35, 250), (0, 0), (0, 0)]
    );
}

#[test]
fn regrabbing_after_virtual_modifier_reset_preserves_held_physical_modifiers() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let grab1 = ime.grab(&mut server);
    ime.keymap(&mut server);

    // Hold physical Shift (42) and Ctrl (29).
    keyboard::key(&mut server, 42, KeyState::Pressed, 1);
    keyboard::key(&mut server, 29, KeyState::Pressed, 2);
    ime.sync(&mut server);
    let ctrl_shift = server.physical_keyboard_modifiers().serialized.depressed;
    assert_ne!(ctrl_shift, 0);

    // Replay the first shortcut while physical modifiers stay down, then toggle
    // text-input disable/enable (as a terminal does when switching tabs).
    ime.keyboard.modifiers(ctrl_shift, 0, 0, 0);
    ime.keyboard.key(3, 20, 1);
    ime.keyboard.key(4, 20, 0);
    ime.sync(&mut server);
    client.sync(&mut server);
    text.disable();
    text.commit();
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);

    // Flush vk.modifiers(0) + grab.release() + grab_keyboard() in a single batch.
    take(&ime.log);
    keyboard::take(&keys);
    ime.keyboard.modifiers(0, 0, 0, 0);
    grab1.release();
    let _grab2 = ime
        .method
        .grab_keyboard(&ime.client.queue.handle(), ime.log.clone());
    ime.sync(&mut server);
    client.sync(&mut server);

    let grab_events = take(&ime.log);
    assert!(
        grab_events.contains(&Event::Mods(ctrl_shift, 0, 0, 0)),
        "re-acquired IME grab must receive held physical modifiers, got {grab_events:?}"
    );
    assert!(
        !grab_events.contains(&Event::Mods(0, 0, 0, 0)),
        "stale virtual modifier reset must not reach the new IME grab: {grab_events:?}"
    );
    assert_eq!(
        server.state.keyboard.modifier_state().serialized.depressed,
        ctrl_shift
    );

    // Subsequent presses of a third key (Right arrow, evdev 106) while Ctrl+Shift
    // remain held must keep Ctrl+Shift active on both first and second replay.
    for time in [5u32, 7] {
        keyboard::key(&mut server, 106, KeyState::Pressed, time);
        keyboard::key(&mut server, 106, KeyState::Released, time + 1);
        ime.sync(&mut server);
        let events = take(&ime.log);
        assert!(events.iter().any(|event| matches!(event, Event::Key(106, 1, _))));
        assert!(events.iter().any(|event| matches!(event, Event::Key(106, 0, _))));

        keyboard::take(&keys);
        if time > 5 {
            // Matching physical modifiers must still be advertised before the key.
            ime.keyboard.modifiers(ctrl_shift, 0, 0, 0);
        }
        ime.keyboard.key(time, 106, 1);
        ime.keyboard.key(time + 1, 106, 0);
        ime.sync(&mut server);
        client.sync(&mut server);
        let delivered = keyboard::take(&keys);
        assert!(
            !delivered
                .iter()
                .any(|event| matches!(event, keyboard::Event::Modifiers(0, ..))),
            "stale virtual zero modifiers leaked to client: {delivered:?}"
        );
        if time > 5 {
            let mod_idx = delivered
                .iter()
                .position(|event| matches!(event, keyboard::Event::Modifiers(m, 0, 0, 0) if *m == ctrl_shift))
                .expect("matching virtual modifiers must reach client");
            let key_idx = delivered
                .iter()
                .position(|event| {
                    matches!(
                        event,
                        keyboard::Event::Key(106, wayland_client::protocol::wl_keyboard::KeyState::Pressed, _, _)
                    )
                })
                .unwrap();
            assert!(mod_idx < key_idx, "modifiers must precede key: {delivered:?}");
        } else {
            assert!(delivered.iter().any(|event| matches!(
                event,
                keyboard::Event::Key(106, wayland_client::protocol::wl_keyboard::KeyState::Pressed, _, _)
            )));
        }
    }

    // Direct grab replacement without an explicit release also restores physical modifiers.
    ime.keyboard.modifiers(0, 0, 0, 0);
    ime.sync(&mut server);
    take(&ime.log);
    let _grab3 = ime.grab(&mut server);
    assert!(take(&ime.log).contains(&Event::Mods(ctrl_shift, 0, 0, 0)));

    keyboard::key(&mut server, 29, KeyState::Released, 9);
    keyboard::key(&mut server, 42, KeyState::Released, 10);
}

#[test]
fn acquiring_ime_grab_while_keys_are_held_releases_them_on_client_without_losing_physical_modifiers()
{
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    let mut other = TestClient::connect(&mut server);
    let (_other_native, _other_image, other_id, _other_text, _other_log) =
        app(&mut other, &mut server, (1, 2));
    let (_other_keyboard, other_keys) = keyboard::bind(&mut other, &mut server);

    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    ime.sync(&mut server);
    keyboard::take(&keys);

    // Press physical Ctrl (29) and T (20) before text-input is enabled (no IME grab).
    keyboard::key(&mut server, 29, KeyState::Pressed, 1);
    keyboard::key(&mut server, 20, KeyState::Pressed, 2);
    client.sync(&mut server);
    let initial = keyboard::take(&keys);
    assert!(
        initial.iter().any(|event| matches!(
            event,
            keyboard::Event::Key(29, wayland_client::protocol::wl_keyboard::KeyState::Pressed, _, _)
        )),
        "expected physical Ctrl press on client: {initial:?}"
    );
    assert!(
        initial.iter().any(|event| matches!(
            event,
            keyboard::Event::Key(20, wayland_client::protocol::wl_keyboard::KeyState::Pressed, _, _)
        )),
        "expected physical T press on client: {initial:?}"
    );
    let ctrl = server.physical_keyboard_modifiers().serialized.depressed;
    assert_ne!(ctrl, 0);

    // Client enables text-input (e.g. Chrome focuses the new-tab omnibox) and IME grabs keyboard
    // while Ctrl+T are still physically held.
    take(&ime.log);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    client.sync(&mut server);

    let on_grab = keyboard::take(&keys);
    assert!(
        on_grab.iter().any(|event| matches!(
            event,
            keyboard::Event::Key(20, wayland_client::protocol::wl_keyboard::KeyState::Released, _, _)
        )),
        "acquiring IME grab must pair-release held T on client to prevent stuck key repeat: {on_grab:?}"
    );
    assert!(
        on_grab.iter().any(|event| matches!(
            event,
            keyboard::Event::Key(29, wayland_client::protocol::wl_keyboard::KeyState::Released, _, _)
        )),
        "acquiring IME grab must pair-release held Ctrl on client: {on_grab:?}"
    );
    let grab_events = take(&ime.log);
    assert!(
        grab_events.contains(&Event::Mods(ctrl, 0, 0, 0)),
        "new IME grab must receive held physical Ctrl modifier: {grab_events:?}"
    );
    assert_eq!(
        server.physical_keyboard_modifiers().serialized.depressed,
        ctrl
    );

    // Releasing physical T while keeping Ctrl held goes to IME and must not emit a duplicate
    // release on the client (even if the IME replays T release via virtual keyboard).
    keyboard::key(&mut server, 20, KeyState::Released, 3);
    keyboard::key(&mut server, 38, KeyState::Pressed, 4);
    keyboard::key(&mut server, 38, KeyState::Released, 5);
    ime.sync(&mut server);
    let ime_events = take(&ime.log);
    assert!(ime_events.iter().any(|event| matches!(event, Event::Key(20, 0, _))));
    assert!(ime_events.iter().any(|event| matches!(event, Event::Key(38, 1, _))));
    assert!(ime_events.iter().any(|event| matches!(event, Event::Key(38, 0, _))));
    assert_eq!(
        server.physical_keyboard_modifiers().serialized.depressed,
        ctrl
    );

    ime.keyboard.key(6, 20, 0);
    ime.sync(&mut server);
    client.sync(&mut server);
    let after_release = keyboard::take(&keys);
    assert!(
        !after_release.iter().any(|event| matches!(
            event,
            keyboard::Event::Key(20, wayland_client::protocol::wl_keyboard::KeyState::Released, _, _)
        )),
        "virtual replay of untracked T release must not duplicate client release: {after_release:?}"
    );

    // Releasing physical Ctrl and then releasing the IME grab without a virtual modifier reset
    // must resynchronize the client's modifiers back to zero.
    keyboard::key(&mut server, 29, KeyState::Released, 7);
    ime.sync(&mut server);
    take(&ime.log);
    keyboard::take(&keys);
    grab.release();
    ime.sync(&mut server);
    client.sync(&mut server);
    let on_ungrab = keyboard::take(&keys);
    assert!(
        on_ungrab.contains(&keyboard::Event::Modifiers(0, 0, 0, 0)),
        "releasing IME grab must resync client modifiers to zero: {on_ungrab:?}"
    );

    // Switching focus to another client while a pre-grab key is still physically held must not
    // announce that already-released key in wl_keyboard.enter.
    text.disable();
    text.commit();
    client.sync(&mut server);
    ime.sync(&mut server);
    keyboard::key(&mut server, 20, KeyState::Pressed, 8);
    client.sync(&mut server);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    let _grab2 = ime.grab(&mut server);
    ime.sync(&mut server);
    client.sync(&mut server);

    keyboard::take(&other_keys);
    server.set_keyboard_focus(Some(&other_id));
    other.sync(&mut server);
    let other_events = keyboard::take(&other_keys);
    assert!(
        other_events
            .iter()
            .any(|event| matches!(event, keyboard::Event::Enter(_, held, _) if held.is_empty())),
        "focus switch must not advertise previously released key as held: {other_events:?}"
    );

    keyboard::key(&mut server, 20, KeyState::Released, 9);
}

#[test]
fn persistent_candidate_popup_frame_callbacks_do_not_deadlock_on_fast_unmap_or_inplace_reenable() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, _log) = app(&mut client, &mut server, (1, 2));
    server.activate_window(&id);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);

    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.0);
    let output = server.output_identity().unwrap();

    // 1. Hide after render, before KMS vblank (`send_frame_callbacks`):
    //    the already-rendered frame callback must still complete for the same session.
    image.attach(&candidate);
    let done_after_render = Arc::new(AtomicBool::new(false));
    candidate.frame(&ime.client.queue.handle(), done_after_render.clone());
    candidate.commit();
    ime.sync(&mut server);
    let cid = ime.client.server_surface(&server, &candidate).id();
    let session_id = server.state.input_popup_id(&cid).unwrap();
    let (_, _, states) = canvas.render(&server);
    let captured = server.capture_scene_frame_callbacks(Some(&output), &states);

    candidate.attach(None, 0, 0);
    candidate.commit();
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&cid).is_none());
    let sent: usize = captured
        .into_iter()
        .map(|cb| server.send_frame_callbacks(cb, Duration::from_millis(16)))
        .sum();
    assert_eq!(sent, 1);
    ime.sync(&mut server);
    assert!(
        done_after_render.load(Ordering::Relaxed),
        "fast attach(nil) before vblank must not strand the candidate popup's frame callback"
    );

    // 2. Hide before render (e.g. while a previous page flip is still pending):
    //    the next scene capture must still pick up and pace the stranded callback.
    image.attach(&candidate);
    let done_before_render = Arc::new(AtomicBool::new(false));
    candidate.frame(&ime.client.queue.handle(), done_before_render.clone());
    candidate.commit();
    candidate.attach(None, 0, 0);
    candidate.commit();
    ime.sync(&mut server);
    assert!(server.state.input_popup_origin(&cid).is_none());
    let (_, _, states2) = canvas.render(&server);
    let captured2 = server.capture_scene_frame_callbacks(Some(&output), &states2);
    let sent2: usize = captured2
        .into_iter()
        .map(|cb| server.send_frame_callbacks(cb, Duration::from_millis(32)))
        .sum();
    assert_eq!(sent2, 1);
    ime.sync(&mut server);
    assert!(
        done_before_render.load(Ordering::Relaxed),
        "attach(nil) before composition must not leave a frame callback permanently stranded"
    );

    // 3. In-place same-parent `enable + commit` while a candidate frame callback is
    //    in flight must preserve session ownership and still deliver the callback.
    image.attach(&candidate);
    let done_inplace = Arc::new(AtomicBool::new(false));
    candidate.frame(&ime.client.queue.handle(), done_inplace.clone());
    candidate.commit();
    ime.sync(&mut server);
    let (_, _, states3) = canvas.render(&server);
    let captured3 = server.capture_scene_frame_callbacks(Some(&output), &states3);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(
        server.state.input_popup_id(&cid).unwrap(),
        session_id,
        "in-place same-parent re-enable must preserve popup session generation"
    );
    let sent3: usize = captured3
        .into_iter()
        .map(|cb| server.send_frame_callbacks(cb, Duration::from_millis(48)))
        .sum();
    assert_eq!(sent3, 1);
    ime.sync(&mut server);
    assert!(done_inplace.load(Ordering::Relaxed));

    // 4. Guardrail: real deactivation (`disable + commit`) still blocks stale callbacks.
    let done_stale = Arc::new(AtomicBool::new(false));
    candidate.frame(&ime.client.queue.handle(), done_stale.clone());
    candidate.commit();
    ime.sync(&mut server);
    let (_, _, states4) = canvas.render(&server);
    let stale = server.capture_scene_frame_callbacks(Some(&output), &states4);
    text.disable();
    text.commit();
    client.sync(&mut server);
    ime.sync(&mut server);
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert_ne!(
        server.state.input_popup_id(&cid).unwrap(),
        session_id,
        "re-enabling after a real disable must start a fresh session generation"
    );
    let sent_stale: usize = stale
        .into_iter()
        .map(|cb| server.send_frame_callbacks(cb, Duration::from_millis(64)))
        .sum();
    assert_eq!(sent_stale, 0);
    ime.sync(&mut server);
    assert!(!done_stale.load(Ordering::Relaxed));
}

#[test]
fn deferred_candidate_popup_self_heals_after_transient_missing_parent_role() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    image.attach(&candidate);
    candidate.commit();
    ime.sync(&mut server);
    let cid = ime.client.server_surface(&server, &candidate).id();

    let mut client = TestClient::connect(&mut server);
    let (native, _image, id, text, _log) = app(&mut client, &mut server, (10, 6));
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    keyboard::key(&mut server, 30, KeyState::Pressed, 1);
    keyboard::key(&mut server, 30, KeyState::Released, 2);
    client.sync(&mut server);
    let serial = keyboard::take(&keys)
        .into_iter()
        .find_map(|event| match event {
            keyboard::Event::Key(
                30,
                wayland_client::protocol::wl_keyboard::KeyState::Pressed,
                serial,
                _,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();

    // Map a grabbing xdg_popup so keyboard focus moves to the popup surface.
    let popup_surface = client.create_surface();
    let events = SharedEvents::default();
    let base = client.probe.xdg.as_ref().unwrap();
    let xdg = base.get_xdg_surface(&popup_surface, &client.queue.handle(), events.clone());
    let positioner = base.create_positioner(&client.queue.handle(), ());
    positioner.set_size(8, 6);
    positioner.set_anchor_rect(0, 0, 1, 1);
    let popup = xdg.get_popup(
        Some(&native.xdg),
        &positioner,
        &client.queue.handle(),
        Log::default(),
    );
    popup.grab(client.probe.seat.as_ref().unwrap(), serial);
    popup_surface.commit();
    client.sync(&mut server);
    xdg.ack_configure(*events.lock().unwrap().serials.last().unwrap());
    let popup_image = client.buffer(8, 6, wl_shm::Format::Xrgb8888);
    popup_image.attach(&popup_surface);
    popup_surface.commit();
    client.sync(&mut server);
    let popup_id = client.server_surface(&server, &popup_surface).id();
    assert_eq!(server.state.input_method.focus, Some(popup_id));

    // Remove the output transiently so `popup_location` (and therefore
    // `input_popup_role`) returns None while text_input activates.
    let configuration = server.output_configuration().unwrap();
    server.remove_output(&server.output_identity().unwrap());
    enable(&text);
    client.sync(&mut server);
    ime.sync(&mut server);
    assert!(
        server.state.input_popup_origin(&cid).is_none(),
        "candidate popup cannot anchor while its parent xdg_popup has no output location"
    );

    // Restoring the output must promote the deferred candidate popup
    // automatically without requiring a window switch or re-enable.
    server.publish_output(OutputDescription::nested(), configuration);
    ime.sync(&mut server);
    let origin = server
        .state
        .input_popup_origin(&cid)
        .expect("deferred candidate popup must attach once its parent role recovers");
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.0);
    assert_eq!(
        canvas.draw(&server).0[origin.y as usize * 80 + origin.x as usize],
        0xff00ff00
    );
}

#[test]
fn window_candidate_popup_renders_above_overlapping_floating_windows_and_passive_top_layers() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1, zwlr_layer_surface_v1,
    };
    let mut server = server();
    server.set_floating_above_tiled(true);
    let mut ime = Ime::new(&mut server);
    let mut focused_client = TestClient::connect(&mut server);
    let (_focused_native, _focused_image, focused_id, text, _log) =
        app(&mut focused_client, &mut server, (2, 2));

    // Place a pinned overlapping window right over the candidate popup region.
    let mut blocker_client = TestClient::connect(&mut server);
    let blocker_native = Native::new(&mut blocker_client);
    let blocker_image = blocker_client.buffer(30, 20, wl_shm::Format::Xrgb8888);
    write_pixels(&blocker_image.file, 0, &[0xffff0000; 600]);
    blocker_native.map(&mut blocker_client, &mut server, &blocker_image);
    let blocker_id = blocker_native.id(&server, &blocker_client);
    server.place_window(&blocker_id, (0, 0).into());
    server
        .execute_window_operation(
            &blocker_id,
            crate::wayland::WindowOperation::SetAlwaysOnTop(Some(true)),
        )
        .unwrap();

    // Also add a passive Top layer bar overlapping the candidate popup region.
    let mut shell = super::layer::Shell::new(&mut server);
    let bar = shell.layer(
        zwlr_layer_shell_v1::Layer::Top,
        (30, 12),
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left,
        -1,
        zwlr_layer_surface_v1::KeyboardInteractivity::None,
    );
    let _bar = bar.map(&mut shell, &mut server, (30, 12), 0xff0000ff);

    server.activate_window(&focused_id);
    enable(&text);
    focused_client.sync(&mut server);
    ime.sync(&mut server);

    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let candidate_image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&candidate_image.file, 0, &[0xff00ff00; 30]);
    candidate_image.attach(&candidate);
    candidate.commit();
    ime.sync(&mut server);

    let cid = ime.client.server_surface(&server, &candidate).id();
    let origin = server.state.input_popup_origin(&cid).unwrap();
    assert_eq!(origin, (5.0, 8.0).into());

    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.0);
    let pixels = canvas.draw(&server).0;
    assert_eq!(
        pixels[origin.y as usize * 80 + origin.x as usize],
        0xff00ff00,
        "focused window's IME candidate popup must render above pinned windows and passive Top layers"
    );
    let hit = server
        .window_under(origin + Point::from((0.5, 0.5)))
        .unwrap();
    assert_eq!(hit.window, focused_id);
    assert_eq!(hit.surface, cid);
}
