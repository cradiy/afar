use std::{collections::HashSet, fs::File, io, os::unix::fs::FileExt};

use smithay::{
    backend::input::KeyState,
    input::keyboard::{KeymapFile, KeymapFileId, ModifiersState, xkb},
};

// VT admission follows physical XKB state before client focus handoffs or IME
// routing. It must remain available while an X11 client delays focus acknowledgement.
pub(super) struct VtBindings {
    state: xkb::State,
    keymap_id: KeymapFileId,
    held: HashSet<xkb::Keycode>,
    consumed: HashSet<xkb::Keycode>,
}

pub(super) enum KeyAction {
    Forward,
    Consume,
    Switch(i32),
}

impl VtBindings {
    pub fn new(keymap: KeymapFile) -> io::Result<Self> {
        let keymap_id = keymap.id();
        let mut descriptor = None;
        keymap.with_fd(true, |fd, size| {
            descriptor = Some((fd.try_clone_to_owned(), size))
        })?;
        let (fd, size) = descriptor.expect("KeymapFile supplies one descriptor");
        let mut bytes = vec![0; size];
        File::from(fd?).read_exact_at(&mut bytes, 0)?;
        assert_eq!(bytes.pop(), Some(0), "compiled keymap includes its NUL");
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            String::from_utf8(bytes).expect("compiled physical keymap is UTF-8"),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| io::Error::other("cannot instantiate the physical VT keymap"))?;
        Ok(Self {
            state: xkb::State::new(&keymap),
            keymap_id,
            held: HashSet::new(),
            consumed: HashSet::new(),
        })
    }

    pub fn keys_held(&self) -> bool {
        !self.held.is_empty()
    }

    pub fn refresh(&mut self, keymap: KeymapFile, modifiers: ModifiersState) -> io::Result<()> {
        if self.keymap_id == keymap.id() {
            return Ok(());
        }
        assert!(
            self.held.is_empty(),
            "keyboard configuration waits for physical releases"
        );
        let mut replacement = Self::new(keymap)?;
        replacement.consumed = std::mem::take(&mut self.consumed);
        replacement.reset(modifiers);
        *self = replacement;
        Ok(())
    }

    /// Clear physical holds at a seat/output boundary, preserving the core's
    /// physical lock and layout state. Consumed releases remain owned.
    pub fn reset(&mut self, modifiers: ModifiersState) {
        for key in self.held.drain() {
            self.state.update_key(key, xkb::KeyDirection::Up);
        }
        let mods = modifiers.serialized;
        self.state.update_mask(
            mods.depressed,
            mods.latched,
            mods.locked,
            0,
            0,
            mods.layout_effective,
        );
    }

    pub fn key(&mut self, code: u32, state: KeyState, count: u32) -> KeyAction {
        if !matches!(
            (state, count),
            (KeyState::Pressed, 1) | (KeyState::Released, 0)
        ) {
            return KeyAction::Forward;
        }
        let key = xkb::Keycode::new(code + 8);
        match state {
            KeyState::Pressed => {
                if !self.held.insert(key) {
                    return if self.consumed.contains(&key) {
                        KeyAction::Consume
                    } else {
                        KeyAction::Forward
                    };
                }
                self.consumed.remove(&key);
                self.state.update_key(key, xkb::KeyDirection::Down);
                let symbol = self.state.key_get_one_sym(key).raw();
                if (xkb::keysyms::KEY_XF86Switch_VT_1..=xkb::keysyms::KEY_XF86Switch_VT_12)
                    .contains(&symbol)
                {
                    self.consumed.insert(key);
                    return KeyAction::Switch(
                        (symbol - xkb::keysyms::KEY_XF86Switch_VT_1 + 1) as i32,
                    );
                }
            }
            KeyState::Released => {
                if self.held.remove(&key) {
                    self.state.update_key(key, xkb::KeyDirection::Up);
                }
                if self.consumed.remove(&key) {
                    return KeyAction::Consume;
                }
            }
        }
        KeyAction::Forward
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use afar_core::wayland::WaylandServer;
    use smithay::input::keyboard::XkbConfig;

    fn bindings(options: &str) -> (WaylandServer, VtBindings) {
        let server = WaylandServer::with_keyboard(XkbConfig {
            rules: "evdev",
            model: "pc105",
            layout: "us",
            variant: "",
            options: Some(options.into()),
        })
        .unwrap();
        let bindings = VtBindings::new(server.physical_keyboard_keymap()).unwrap();
        (server, bindings)
    }

    #[test]
    fn duplicate_modifier_release_and_seat_pause_preserve_consumed_function_pair() {
        let (server, mut bindings) = bindings("");
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(29, KeyState::Pressed, 2);
        bindings.key(29, KeyState::Released, 1);
        bindings.key(56, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Switch(1)
        ));
        bindings.reset(server.physical_keyboard_modifiers());
        assert!(matches!(
            bindings.key(59, KeyState::Released, 0),
            KeyAction::Consume
        ));
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Forward
        ));
    }

    #[test]
    fn vt_chords_follow_remapped_control_and_keep_their_release_after_modifiers_change() {
        let (_server, mut bindings) = bindings("ctrl:swapcaps");
        bindings.key(58, KeyState::Pressed, 1);
        bindings.key(56, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Switch(1)
        ));
        bindings.key(58, KeyState::Released, 0);
        assert!(matches!(
            bindings.key(59, KeyState::Released, 0),
            KeyAction::Consume
        ));
        // The original Ctrl key is Caps Lock now and cannot authorize a VT switch.
        bindings.key(29, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Forward
        ));
    }

    #[test]
    fn standard_server_key_disabling_is_respected_instead_of_using_physical_f_keys() {
        let (_server, mut bindings) = bindings("srvrkeys:none");
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(56, KeyState::Pressed, 1);
        for code in [59, 68, 87, 88] {
            assert!(matches!(
                bindings.key(code, KeyState::Pressed, 1),
                KeyAction::Forward
            ));
            assert!(matches!(
                bindings.key(code, KeyState::Released, 0),
                KeyAction::Forward
            ));
        }
    }

    #[test]
    fn standard_vt_symbols_cover_all_twelve_terminals_without_repeating_a_held_press() {
        let (_server, mut bindings) = bindings("");
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(56, KeyState::Pressed, 1);
        for (code, vt) in [
            (59, 1),
            (60, 2),
            (61, 3),
            (62, 4),
            (63, 5),
            (64, 6),
            (65, 7),
            (66, 8),
            (67, 9),
            (68, 10),
            (87, 11),
            (88, 12),
        ] {
            assert!(
                matches!(bindings.key(code, KeyState::Pressed, 1), KeyAction::Switch(actual) if actual == vt)
            );
            assert!(matches!(
                bindings.key(code, KeyState::Pressed, 1),
                KeyAction::Consume
            ));
            assert!(matches!(
                bindings.key(code, KeyState::Released, 0),
                KeyAction::Consume
            ));
        }
    }
    #[test]
    fn keyboard_reload_refreshes_vt_symbols_and_preserves_consumed_releases_from_a_paused_seat() {
        use afar_core::wayland::WaylandServer;
        use smithay::input::keyboard::XkbConfig;
        let mut server = WaylandServer::with_keyboard(XkbConfig {
            rules: "evdev",
            model: "pc105",
            layout: "us",
            variant: "",
            options: Some(String::new()),
        })
        .unwrap();
        let original = server.physical_keyboard_keymap();
        let mut bindings = VtBindings::new(original.clone()).unwrap();
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(56, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Switch(1)
        ));
        assert!(bindings.keys_held());
        bindings.reset(server.physical_keyboard_modifiers());
        assert!(!bindings.keys_held());
        let settings = crate::config::Settings::parse(
            std::path::Path::new("vt.kdl"),
            r#"
        keyboard { xkb { rules "evdev"; model "pc105"; layout "us"; options "srvrkeys:none"; } }
    "#,
        )
        .unwrap();
        server.configure_keyboard(settings.keyboard.keymap.unwrap(), 25, 600);
        bindings
            .refresh(
                server.physical_keyboard_keymap(),
                server.physical_keyboard_modifiers(),
            )
            .unwrap();
        assert!(matches!(
            bindings.key(59, KeyState::Released, 0),
            KeyAction::Consume
        ));
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(56, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Forward
        ));
        bindings.key(59, KeyState::Released, 0);
        bindings.key(56, KeyState::Released, 0);
        bindings.key(29, KeyState::Released, 0);
        server.configure_keyboard(original, 25, 600);
        bindings
            .refresh(
                server.physical_keyboard_keymap(),
                server.physical_keyboard_modifiers(),
            )
            .unwrap();
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(56, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Switch(1)
        ));
    }
}
