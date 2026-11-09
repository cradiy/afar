use super::*;

fn decoded(events: Vec<Event>) -> Vec<(u32, xkb::Keysym, String)> {
    let mut state = None;
    let mut presses = Vec::new();
    for event in events {
        match event {
            Event::Keymap(map) => {
                let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                let map = xkb::Keymap::new_from_string(
                    &context,
                    map,
                    xkb::KEYMAP_FORMAT_TEXT_V1,
                    xkb::KEYMAP_COMPILE_NO_FLAGS,
                )
                .unwrap();
                state = Some(xkb::State::new(&map));
            }
            Event::Modifiers(depressed, latched, locked, group) => {
                state
                    .as_mut()
                    .unwrap()
                    .update_mask(depressed, latched, locked, 0, 0, group);
            }
            Event::Key(code, wl_keyboard::KeyState::Pressed, ..) => {
                let state = state.as_ref().unwrap();
                let key = Keycode::new(code + 8);
                presses.push((code, state.key_get_one_sym(key), state.key_get_utf8(key)));
            }
            _ => (),
        }
    }
    presses
}

#[test]
fn standard_environment_selects_layout_variant_and_options_for_real_client_input() {
    const CHILD: &str = "ELARA_XKB_ENV_TEST";
    if std::env::var_os(CHILD).is_none() {
        let test = format!(
            "{}::standard_environment_selects_layout_variant_and_options_for_real_client_input",
            module_path!().split_once("::").unwrap().1
        );
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env(CHILD, "1")
            .env("XKB_DEFAULT_RULES", "evdev")
            .env("XKB_DEFAULT_MODEL", "pc105")
            .env("XKB_DEFAULT_LAYOUT", "de")
            .env("XKB_DEFAULT_VARIANT", "nodeadkeys")
            .env("XKB_DEFAULT_OPTIONS", "caps:escape")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "isolated XKB environment regression failed"
        );
        return;
    }
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut client, &mut server);
    let (_keyboard, events) = bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    for code in [21, 58] {
        for state in [KeyState::Pressed, KeyState::Released] {
            key(&mut server, code, state, 1);
        }
    }
    client.sync(&mut server);
    let presses = decoded(take(&events));
    assert_eq!(
        presses[0].2, "z",
        "the client decoded a hardcoded US keymap"
    );
    assert_eq!(presses[1].1.raw(), xkb::keysyms::KEY_Escape);
}

#[test]
fn client_keymaps_and_group_updates_preserve_the_selected_physical_layout() {
    use smithay::input::keyboard::XkbConfig;
    let mut server = WaylandServer::with_keyboard(XkbConfig {
        rules: "evdev",
        model: "pc105",
        layout: "us,ru",
        variant: "",
        options: Some("grp:alt_shift_toggle".into()),
    })
    .unwrap();
    let mut client = TestClient::connect(&mut server);
    let (_native, _buffer, id) = placed(&mut client, &mut server);
    let (_keyboard, events) = bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    for (code, state) in [
        (56, KeyState::Pressed),
        (42, KeyState::Pressed),
        (42, KeyState::Released),
        (56, KeyState::Released),
    ] {
        key(&mut server, code, state, 1);
    }
    for state in [KeyState::Pressed, KeyState::Released] {
        key(&mut server, 35, state, 2);
    }
    client.sync(&mut server);
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
    // A client starting its keyboard while group 1 is active receives that group,
    // rather than silently interpreting the next press against group 0.
    let (_later, later) = bind(&mut client, &mut server);
    for state in [KeyState::Pressed, KeyState::Released] {
        key(&mut server, 35, state, 3);
    }
    client.sync(&mut server);
    let original = decoded(take(&events));
    assert_eq!(
        original
            .iter()
            .filter(|(code, _, text)| *code == 35 && text == "р")
            .count(),
        2
    );
    let later = decoded(take(&later));
    assert_eq!(
        later.iter().find(|(code, _, _)| *code == 35).unwrap().2,
        "р"
    );
    server.set_input_active(false);
    server.set_input_active(true);
    server.set_keyboard_focus(Some(&id));
    assert_eq!(
        server
            .physical_keyboard_modifiers()
            .serialized
            .layout_effective,
        1
    );
}

#[test]
fn an_invalid_physical_layout_fails_without_substituting_us() {
    let result = WaylandServer::with_keyboard(smithay::input::keyboard::XkbConfig {
        layout: "elara-no-such-keyboard-layout",
        ..Default::default()
    });
    assert!(matches!(
        result,
        Err(crate::wayland::InitError::Keyboard(_))
    ));
}
