use smithay::input::keyboard::{ModifiersState, xkb};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Modifiers(u8);

impl Modifiers {
    pub fn parse(value: &str) -> Result<Self, String> {
        let mut result = Self::default();
        for name in value.split('+') {
            let bit = match name {
                "Ctrl" => 1,
                "Shift" => 2,
                "Alt" => 4,
                "Super" => 8,
                _ => return Err(format!("unknown modifier {name:?}")),
            };
            if result.0 & bit != 0 {
                return Err(format!("duplicate modifier {name:?}"));
            }
            result.0 |= bit;
        }
        Ok(result)
    }

    pub fn current(state: &ModifiersState) -> Self {
        Self(
            u8::from(state.ctrl)
                | u8::from(state.shift) << 1
                | u8::from(state.alt) << 2
                | u8::from(state.logo) << 3,
        )
    }

    pub fn matches(self, state: &ModifiersState) -> bool {
        self == Self::current(state)
    }

    pub fn switch_held(self, state: &ModifiersState) -> bool {
        // Shift selects reverse traversal without ending the captured switch.
        let mask = self.0 & !2;
        mask != 0 && Self::current(state).0 & !2 == mask
    }

    pub fn can_switch(self) -> bool {
        self.0 & !2 != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Chord {
    pub modifiers: Modifiers,
    symbol: u32,
}

fn normalize(symbol: u32) -> u32 {
    match symbol {
        65..=90 => symbol + 32,
        xkb::keysyms::KEY_ISO_Left_Tab => xkb::keysyms::KEY_Tab,
        xkb::keysyms::KEY_Sys_Req => xkb::keysyms::KEY_Print,
        _ => symbol,
    }
}

impl Chord {
    pub fn parse(value: &str) -> Result<Self, String> {
        if value.contains('\0') {
            return Err("a chord cannot contain NUL".into());
        }
        let (modifiers, name) = match value.rsplit_once('+') {
            Some((modifiers, name)) => (Modifiers::parse(modifiers)?, name),
            None => (Modifiers::default(), value),
        };
        let name = if name == "Space" { "space" } else { name };
        let symbol = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS).raw();
        if symbol == xkb::keysyms::KEY_NoSymbol {
            return Err(format!("unknown XKB key name {name:?}"));
        }
        Ok(Self {
            modifiers,
            symbol: normalize(symbol),
        })
    }

    pub fn current(modifiers: &ModifiersState, symbol: u32) -> Self {
        Self {
            modifiers: Modifiers::current(modifiers),
            symbol: normalize(symbol),
        }
    }
}
