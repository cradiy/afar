use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io,
    os::fd::{AsFd, BorrowedFd},
    rc::Rc,
};

use elara_core::wayland::{
    KeyboardAction, KeyboardWindowOperation, WaylandServer, WindowId, WindowModeAction,
};
use smithay::{
    backend::input::InputTime,
    input::keyboard::{Keycode, KeysymHandle, ModifiersState, xkb::keysyms},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point},
};

mod repeat;

fn keyboard_step_size(modifiers: &ModifiersState) -> i32 {
    if modifiers.ctrl {
        1
    } else if modifiers.shift {
        64
    } else {
        16
    }
}

pub(super) enum Command {
    Focus(WindowId),
    Close(WindowId),
    Move(WindowId, Point<i32, Logical>),
    Resize(WindowId, Point<i32, Logical>),
    Mode(WindowId, WindowModeAction),
    SetMinimized(WindowId, bool),
    ClearFocus,
    ReleasePointer(WindowId),
    KeyboardInteraction {
        target: WindowId,
        operation: KeyboardWindowOperation,
    },
    KeyboardInteractionStep {
        target: WindowId,
        delta: Point<i32, Logical>,
    },
    FinishKeyboardInteraction(WindowId),
    PointerInteraction {
        target: WindowId,
        button: u32,
        time: InputTime,
        edge: Option<ResizeEdge>,
    },
}

pub(super) fn execute(server: &mut WaylandServer, command: Command) -> bool {
    match command {
        Command::KeyboardInteraction { target, operation } => {
            server.begin_keyboard_window_interaction(&target, operation)
        }
        Command::KeyboardInteractionStep { target, delta } => {
            server.step_keyboard_window_interaction(&target, delta)
        }
        Command::FinishKeyboardInteraction(target) => {
            server.finish_keyboard_window_interaction(&target)
        }
        Command::PointerInteraction {
            target,
            button,
            time,
            edge,
        } => server.begin_pointer_window_interaction(&target, button, time, edge),
        Command::ReleasePointer(target) => server.release_pointer_constraint(&target),
        Command::Focus(target) => server.activate_window(&target),
        Command::Close(target) => server.close_window(&target),
        Command::Resize(target, delta) => server.resize_window(&target, delta),
        Command::Mode(target, action) => server.change_window_mode(&target, action),
        Command::SetMinimized(target, minimized) => server.set_window_minimized(&target, minimized),
        Command::ClearFocus => server.set_keyboard_focus(None),
        Command::Move(target, position) => {
            if server.pointer_grabbed()
                || server.touch_grabbed()
                || server
                    .window(&target)
                    .is_some_and(|window| window.is_resizing() || window.is_minimized())
            {
                return false;
            }
            server.place_window(&target, position)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Clone, Copy)]
pub(super) enum Shortcut {
    ReleasePointer,
    Close,
    Move(Point<i32, Logical>),
    Resize(Point<i32, Logical>),
    Mode(WindowModeAction),
    Minimize,
    Focus(Direction),
    KeyboardOperation(KeyboardWindowOperation),
    KeyboardStep(Point<i32, Logical>),
    FinishKeyboardOperation,
}

#[derive(Clone)]
pub(super) enum Invocation {
    Window {
        operation: Shortcut,
        target: WindowId,
        key: Keycode,
    },
    Cycle {
        origin: Option<WindowId>,
        previous: bool,
    },
    Switch {
        origin: Option<WindowId>,
        previous: bool,
    },
    CancelSwitch,
}

pub(super) struct Shortcuts {
    pending: Rc<RefCell<VecDeque<Invocation>>>,
    repeat: repeat::Repeat,
    switching: Rc<Cell<bool>>,
}

impl Shortcuts {
    pub fn install(server: &mut WaylandServer) -> io::Result<Self> {
        let repeat = repeat::Repeat::new()?;
        let pending = Rc::new(RefCell::new(VecDeque::new()));
        let captured = pending.clone();
        let switching = Rc::new(Cell::new(false));
        let active_switch = switching.clone();
        server.set_keyboard_filter(move |mods, symbol, target, inhibited, owned_operation| {
            if owned_operation.is_some() {
                let step = keyboard_step_size(mods);
                let operation = match binding_sym(&symbol) {
                    keysyms::KEY_Control_L
                    | keysyms::KEY_Control_R
                    | keysyms::KEY_Shift_L
                    | keysyms::KEY_Shift_R => {
                        return KeyboardAction::ConsumeModifier;
                    }
                    keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                        Some(Shortcut::FinishKeyboardOperation)
                    }
                    keysyms::KEY_Left | keysyms::KEY_h | keysyms::KEY_H => {
                        Some(Shortcut::KeyboardStep((-step, 0).into()))
                    }
                    keysyms::KEY_Right | keysyms::KEY_l | keysyms::KEY_L => {
                        Some(Shortcut::KeyboardStep((step, 0).into()))
                    }
                    keysyms::KEY_Up | keysyms::KEY_k | keysyms::KEY_K => {
                        Some(Shortcut::KeyboardStep((0, -step).into()))
                    }
                    keysyms::KEY_Down | keysyms::KEY_j | keysyms::KEY_J => {
                        Some(Shortcut::KeyboardStep((0, step).into()))
                    }
                    _ => None,
                };
                if let (Some(operation), Some(target)) = (operation, target) {
                    captured.borrow_mut().push_back(Invocation::Window {
                        operation,
                        target: target.clone(),
                        key: symbol.raw_code(),
                    });
                }
                return KeyboardAction::Consume;
            }
            if !mods.alt || mods.logo {
                return KeyboardAction::Forward;
            }
            let binding = binding_sym(&symbol);
            if !mods.ctrl && mods.shift && binding == keysyms::KEY_F12 {
                return KeyboardAction::ToggleShortcutInhibition;
            }
            let release_pointer = mods.ctrl && !mods.shift && binding == keysyms::KEY_Escape;
            let tab = matches!(binding, keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab);
            if !mods.ctrl && active_switch.get() {
                if binding == keysyms::KEY_Escape {
                    captured.borrow_mut().push_back(Invocation::CancelSwitch);
                    return KeyboardAction::Consume;
                }
                if tab {
                    captured.borrow_mut().push_back(Invocation::Switch {
                        origin: target.cloned(),
                        previous: mods.shift,
                    });
                    return KeyboardAction::Consume;
                }
            }
            if inhibited && !release_pointer {
                return KeyboardAction::Forward;
            }
            if !mods.ctrl && tab {
                captured.borrow_mut().push_back(Invocation::Switch {
                    origin: target.cloned(),
                    previous: mods.shift,
                });
                return KeyboardAction::Consume;
            }
            if !mods.ctrl && binding == keysyms::KEY_F6 {
                captured.borrow_mut().push_back(Invocation::Cycle {
                    origin: target.cloned(),
                    previous: mods.shift,
                });
                return KeyboardAction::Consume;
            }
            let operation = if release_pointer {
                Shortcut::ReleasePointer
            } else if mods.ctrl {
                if mods.shift {
                    return KeyboardAction::Forward;
                }
                match binding {
                    keysyms::KEY_Left => Shortcut::Resize((-32, 0).into()),
                    keysyms::KEY_Right => Shortcut::Resize((32, 0).into()),
                    keysyms::KEY_Up => Shortcut::Resize((0, -32).into()),
                    keysyms::KEY_Down => Shortcut::Resize((0, 32).into()),
                    _ => return KeyboardAction::Forward,
                }
            } else {
                match binding {
                    keysyms::KEY_h | keysyms::KEY_H if !mods.shift => {
                        Shortcut::Focus(Direction::Left)
                    }
                    keysyms::KEY_j | keysyms::KEY_J if !mods.shift => {
                        Shortcut::Focus(Direction::Down)
                    }
                    keysyms::KEY_k | keysyms::KEY_K if !mods.shift => {
                        Shortcut::Focus(Direction::Up)
                    }
                    keysyms::KEY_l | keysyms::KEY_L if !mods.shift => {
                        Shortcut::Focus(Direction::Right)
                    }
                    keysyms::KEY_F4 if !mods.shift => Shortcut::Close,
                    keysyms::KEY_F9 if !mods.shift => Shortcut::Minimize,
                    keysyms::KEY_F7 if !mods.shift => {
                        Shortcut::KeyboardOperation(KeyboardWindowOperation::Move)
                    }
                    keysyms::KEY_F8 if !mods.shift => {
                        Shortcut::KeyboardOperation(KeyboardWindowOperation::Resize)
                    }
                    keysyms::KEY_F10 if mods.shift => Shortcut::Mode(WindowModeAction::Restore),
                    keysyms::KEY_F10 => Shortcut::Mode(WindowModeAction::ToggleMaximize),
                    keysyms::KEY_F11 if !mods.shift => {
                        Shortcut::Mode(WindowModeAction::ToggleFullscreen)
                    }
                    keysyms::KEY_Left if mods.shift => Shortcut::Move((-32, 0).into()),
                    keysyms::KEY_Right if mods.shift => Shortcut::Move((32, 0).into()),
                    keysyms::KEY_Up if mods.shift => Shortcut::Move((0, -32).into()),
                    keysyms::KEY_Down if mods.shift => Shortcut::Move((0, 32).into()),
                    _ => return KeyboardAction::Forward,
                }
            };
            let Some(target) = target else {
                return KeyboardAction::Forward;
            };
            captured.borrow_mut().push_back(Invocation::Window {
                operation,
                target: target.clone(),
                key: symbol.raw_code(),
            });
            KeyboardAction::Consume
        });
        Ok(Self {
            pending,
            repeat,
            switching,
        })
    }

    // The owner drains after every input event and Wayland callback. Deferred
    // X11 matching inherits the core's bounded handoff queue.
    pub fn next(&mut self, server: &WaylandServer) -> io::Result<Option<Invocation>> {
        if let Some(invocation) = self.pending.borrow_mut().pop_front() {
            self.repeat.start(server, &invocation)?;
            return Ok(Some(invocation));
        }
        self.repeat.poll(server)
    }

    pub fn set_switching(&self, active: bool) {
        self.switching.set(active);
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.borrow().is_empty()
    }

    pub fn repeat_fd(&self) -> BorrowedFd<'_> {
        self.repeat.as_fd()
    }
}

// Resolve letters in non-Latin groups through a configured Latin group.
// A Latin key's alternate levels keep their own symbols, even when non-ASCII.
// Ordinary text enters neither path without Alt or an admitted operation.
fn binding_sym(symbol: &KeysymHandle<'_>) -> u32 {
    let modified = symbol.modified_sym();
    if modified
        .key_char()
        .is_some_and(|character| !character.is_ascii())
    {
        let non_latin_group = {
            let xkb = symbol.xkb().lock().unwrap();
            xkb.raw_syms_for_key_in_layout(symbol.raw_code(), xkb.active_layout())
                .first()
                .and_then(|base| base.key_char())
                .is_some_and(|character| !character.is_ascii())
        };
        if non_latin_group {
            return symbol
                .raw_latin_sym_or_raw_current_sym()
                .unwrap_or(modified)
                .raw();
        }
    }
    modified.raw()
}
