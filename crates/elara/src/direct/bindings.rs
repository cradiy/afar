use smithay::backend::input::KeyState;

#[derive(Default)]
pub(super) struct VtBindings {
    modifiers: u8,
    consumed: u16,
}

pub(super) enum KeyAction {
    Forward,
    Consume,
    Switch(i32),
}

impl VtBindings {
    pub fn pause(&mut self) {
        self.modifiers = 0;
    }

    pub fn key(&mut self, code: u32, state: KeyState, count: u32) -> KeyAction {
        let logical = matches!(
            (state, count),
            (KeyState::Pressed, 1) | (KeyState::Released, 0)
        );
        if !logical {
            return KeyAction::Forward;
        }
        let modifier = match code {
            29 => 1,
            97 => 2,
            56 => 4,
            _ => 0,
        };
        if state == KeyState::Pressed {
            self.modifiers |= modifier;
        } else {
            self.modifiers &= !modifier;
        }
        let vt = match code {
            59..=68 => code - 58,
            87 => 11,
            88 => 12,
            _ => return KeyAction::Forward,
        };
        let bit = 1 << (vt - 1);
        if state == KeyState::Pressed {
            if self.modifiers & 3 != 0 && self.modifiers & 4 != 0 {
                self.consumed |= bit;
                return KeyAction::Switch(vt as i32);
            }
            self.consumed &= !bit;
        } else if self.consumed & bit != 0 {
            self.consumed &= !bit;
            return KeyAction::Consume;
        }
        KeyAction::Forward
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_modifier_release_and_seat_pause_preserve_consumed_function_pair() {
        let mut bindings = VtBindings::default();
        bindings.key(29, KeyState::Pressed, 1);
        bindings.key(29, KeyState::Pressed, 2);
        bindings.key(29, KeyState::Released, 1);
        bindings.key(56, KeyState::Pressed, 1);
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Switch(1)
        ));
        bindings.pause();
        assert!(matches!(
            bindings.key(59, KeyState::Released, 0),
            KeyAction::Consume
        ));
        assert!(matches!(
            bindings.key(59, KeyState::Pressed, 1),
            KeyAction::Forward
        ));
    }
}
