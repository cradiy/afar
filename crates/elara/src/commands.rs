use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use elara_core::wayland::{WaylandServer, WindowId};
use smithay::input::keyboard::xkb::keysyms;

pub(super) enum Command {
    Focus(WindowId),
    Close(WindowId),
}

pub(super) fn execute(server: &mut WaylandServer, command: Command) -> bool {
    match command {
        Command::Focus(target) => {
            let changed = server.set_keyboard_focus(Some(&target));
            if server.keyboard_focus() == Some(&target) {
                server.raise_window(&target) || changed
            } else {
                false
            }
        }
        Command::Close(target) => server.close_window(&target),
    }
}

pub(super) enum Shortcut {
    Next,
    Previous,
    Close,
}

pub(super) struct Invocation {
    pub operation: Shortcut,
    pub target: WindowId,
}

pub(super) struct Shortcuts(Rc<RefCell<VecDeque<Invocation>>>);

impl Shortcuts {
    pub fn install(server: &mut WaylandServer) -> Self {
        let pending = Rc::new(RefCell::new(VecDeque::new()));
        let captured = pending.clone();
        server.set_keyboard_filter(move |mods, symbol, target| {
            if !mods.alt || mods.ctrl || mods.logo {
                return false;
            }
            let operation = match symbol.modified_sym().raw() {
                keysyms::KEY_F6 if mods.shift => Shortcut::Previous,
                keysyms::KEY_F6 => Shortcut::Next,
                keysyms::KEY_F4 if !mods.shift => Shortcut::Close,
                _ => return false,
            };
            let Some(target) = target else { return false };
            captured.borrow_mut().push_back(Invocation {
                operation,
                target: target.clone(),
            });
            true
        });
        Self(pending)
    }

    // The owner drains after every input event and Wayland callback. Deferred
    // X11 matching inherits the core's bounded handoff queue.
    pub fn next(&mut self) -> Option<Invocation> {
        self.0.borrow_mut().pop_front()
    }
}
