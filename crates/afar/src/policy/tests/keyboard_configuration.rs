use super::switching::key;
use super::*;
use smithay::input::keyboard::{XkbConfig, xkb};
use std::sync::Mutex;
use wayland_client::protocol::wl_keyboard;

#[derive(Default)]
struct Wire {
    maps: Vec<String>,
    repeats: Vec<(i32, i32)>,
    order: Vec<&'static str>,
}
type Log = Arc<Mutex<Wire>>;
impl Dispatch<wl_keyboard::WlKeyboard, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => {
                let mut bytes = vec![0; size as usize];
                File::from(fd).read_exact_at(&mut bytes, 0).unwrap();
                assert_eq!(bytes.pop(), Some(0));
                log.maps.push(String::from_utf8(bytes).unwrap());
                log.order.push("map");
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => log.repeats.push((rate, delay)),
            wl_keyboard::Event::Key {
                state: wayland_client::WEnum::Value(wl_keyboard::KeyState::Released),
                ..
            } => log.order.push("release"),
            _ => (),
        }
    }
}
fn settings(source: &str) -> Settings {
    Settings::parse(
        std::path::Path::new("keyboard.kdl"),
        &format!("{source}\nlayout {{ default \"floating\"; }}"),
    )
    .unwrap()
}
fn symbol(log: &Log) -> u32 {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        log.lock().unwrap().maps.last().unwrap().clone(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    xkb::State::new(&keymap)
        .key_get_one_sym(xkb::Keycode::new(44))
        .raw()
}

#[test]
fn kdl_keyboard_startup_and_reload_preserve_release_order_and_restore_the_initial_default() {
    let mut server = WaylandServer::with_keyboard(XkbConfig {
        rules: "evdev",
        model: "pc105",
        layout: "us",
        variant: "",
        options: Some(String::new()),
    })
    .unwrap();
    let initial = server.physical_keyboard_keymap().id();
    let mut policy = DesktopPolicy::new(
        &mut server,
        settings(
            r#"keyboard {
        xkb { rules "evdev"; model "pc105"; layout "us"; variant "dvorak"; options ""; }
        repeat-delay 250
        repeat-rate 35
    }"#,
        ),
    )
    .unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.set_keyboard_focus(Some(&window.id));
    let log = Log::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), log.clone());
    client.sync(&mut server);
    assert_eq!(symbol(&log), xkb::keysyms::KEY_h);
    assert_eq!(log.lock().unwrap().repeats, [(35, 250)]);
    key(&mut server, &mut policy, 42, KeyState::Pressed);
    assert!(
        !policy
            .offer_configuration(
                &mut server,
                settings(
                    r#"keyboard {
        xkb { rules "evdev"; model "pc105"; layout "us"; options ""; }
        repeat-delay 0
        repeat-rate 0
        operation { fine-step 7; }
    }"#
                )
            )
            .unwrap()
    );
    client.sync(&mut server);
    assert!(policy.configuration_deferred());
    assert_eq!(policy.settings.borrow().steps.fine, 1);
    assert_eq!(log.lock().unwrap().maps.len(), 1);
    key(&mut server, &mut policy, 42, KeyState::Released);
    client.sync(&mut server);
    assert!(!policy.configuration_deferred());
    assert_eq!(policy.settings.borrow().steps.fine, 7);
    assert_eq!(symbol(&log), xkb::keysyms::KEY_j);
    assert_eq!(log.lock().unwrap().order, ["map", "release", "map"]);
    assert_eq!(log.lock().unwrap().repeats, [(35, 250), (0, 0)]);

    // A key consumed by the owner VT layer does not appear in the core seat.
    policy.set_keyboard_owner_busy(true);
    assert!(server.keyboard_configuration_ready());
    assert!(
        !policy
            .offer_configuration(&mut server, settings("keyboard { repeat-rate 40; }"))
            .unwrap()
    );
    assert_eq!(log.lock().unwrap().repeats.last(), Some(&(0, 0)));
    policy.set_keyboard_owner_busy(false);
    policy.dispatch_shortcuts(&mut server).unwrap();
    client.sync(&mut server);
    assert_eq!(server.physical_keyboard_keymap().id(), initial);
    assert_eq!(log.lock().unwrap().repeats.last(), Some(&(40, 600)));
}

#[test]
fn unrelated_reload_keeps_the_active_xkb_group_and_does_not_resend_the_keymap() {
    let source = r#"keyboard { xkb { rules "evdev"; model "pc105"; layout "us,ru"; options "grp:alt_shift_toggle"; } }"#;
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, settings(source)).unwrap();
    output(&mut server, (800, 600), 1.);
    let mut client = Client::new(&mut server);
    let _window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    let log = Log::default();
    let _keyboard = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&client.queue.handle(), log.clone());
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 42]);
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
    assert!(
        policy
            .offer_configuration(
                &mut server,
                settings(&format!("{source}\npointer {{ edge-threshold 12; }}"))
            )
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
    assert_eq!(log.lock().unwrap().maps.len(), 1);
}
