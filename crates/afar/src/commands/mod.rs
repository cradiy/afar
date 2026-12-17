use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io,
    os::fd::{AsFd, BorrowedFd},
    rc::Rc,
};

use afar_core::wayland::{
    KeyboardAction, KeyboardWindowOperation, OperationOutcome, WaylandServer, WindowId,
    WindowModeAction, WindowOperation,
};
use smithay::{
    backend::input::InputTime,
    input::keyboard::{Keycode, KeysymHandle, xkb::keysyms},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point},
};

use crate::config::{Action, Binding, Chord, Modifiers, OutputTarget, Settings};

mod repeat;

pub(super) enum Command {
    Focus(WindowId),
    Close(WindowId),
    Mode(WindowId, WindowModeAction),
    SetMinimized(WindowId, bool),
    ReleasePointer(WindowId),
    KeyboardInteraction {
        target: WindowId,
        operation: KeyboardWindowOperation,
    },
    KeyboardInteractionStep {
        target: WindowId,
        delta: Point<i32, Logical>,
    },
    KeyboardResize {
        target: WindowId,
        edge: ResizeEdge,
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
        Command::KeyboardResize { target, edge } => {
            server.begin_keyboard_window_resize(&target, edge)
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
        Command::Focus(target) => execute_window(server, &target, WindowOperation::Focus),
        Command::Close(target) => execute_window(server, &target, WindowOperation::Close),
        Command::Mode(target, action) => {
            execute_window(server, &target, WindowOperation::SetMode(action))
        }
        Command::SetMinimized(target, minimized) => {
            execute_window(server, &target, WindowOperation::SetMinimized(minimized))
        }
    }
}

fn execute_window(
    server: &mut WaylandServer,
    target: &WindowId,
    operation: WindowOperation,
) -> bool {
    server
        .execute_window_operation(target, operation)
        .is_ok_and(|outcome| outcome != OperationOutcome::Unchanged)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Clone, Copy)]
pub(super) enum SnapKey {
    Move(Direction),
    Group(usize),
    Confirm,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shortcut {
    ReleasePointer,
    Close,
    Move(Point<i32, Logical>),
    Resize(Point<i32, Logical>),
    Mode(WindowModeAction),
    Minimize,
    Center,
    ToggleFloating,
    SetFloating(bool),
    SetAlwaysOnTop(Option<bool>),
    SetSticky(Option<bool>),
    Focus(Direction),
    Reorder(Direction),
    Join(afar_control::HorizontalDirection),
    Split(afar_control::HorizontalDirection),
    ToggleFullWidth,
    Tabbed(Option<bool>),
    CycleWidth,
    CenterColumn,
    SnapPicker,
    MoveToSpace(u32),
    KeyboardOperation(KeyboardWindowOperation),
    KeyboardStep(Point<i32, Logical>),
    FinishKeyboardOperation,
}

#[derive(Clone, Copy)]
pub(super) enum OverviewKey {
    Move(Direction),
    First,
    Last,
    Confirm,
    Cancel,
    Close,
    CloseSelected,
    PushChar(char),
    Backspace,
    DeleteWord,
    ClearQuery,
}

#[derive(Clone)]
pub(super) enum Invocation {
    Spawn {
        argv: std::sync::Arc<[String]>,
        allow_when_locked: bool,
    },
    Quit,
    Global {
        binding: crate::global_shortcuts::BindingId,
        key: Keycode,
    },
    Window {
        operation: Shortcut,
        target: WindowId,
        key: Keycode,
    },
    Focus {
        origin: Option<WindowId>,
        direction: Direction,
    },
    Cycle {
        origin: Option<WindowId>,
        previous: bool,
    },
    Switch {
        origin: Option<WindowId>,
        previous: bool,
        key: Option<Keycode>,
    },
    SwitchSelect(usize),
    ConfirmSwitch,
    CancelSwitch,
    SwitchSpace(u32),
    StepSpace {
        previous: bool,
    },
    FocusOutput(OutputTarget),
    WindowMoveToOutput {
        target: WindowId,
        output: OutputTarget,
    },
    ToggleScratchpad(std::sync::Arc<str>),
    WindowToggleScratchpad {
        target: WindowId,
        name: std::sync::Arc<str>,
    },
    TriggerGlobalShortcut {
        app_id: std::sync::Arc<str>,
        id: std::sync::Arc<str>,
        modifiers: Modifiers,
        key: Keycode,
    },
    DetachAgentView,
    ToggleOverview,
    ScreenshotRegion,
    ScreenshotScreen,
    ScreenshotWindow,
    ScreenshotConfirm,
    ScreenshotCancel,
    Overview(OverviewKey),
    Snap(SnapKey),
    SnapAssist(SnapKey),
}

pub(super) struct Shortcuts {
    pub globals: Rc<RefCell<crate::global_shortcuts::Registry>>,
    pending: Rc<RefCell<VecDeque<Invocation>>>,
    repeat: repeat::Repeat,
    switching: Rc<Cell<bool>>,
    overview: Rc<Cell<bool>>,
    screenshot: Rc<Cell<bool>>,
    snap_picker: Rc<Cell<bool>>,
    snap_assist: Rc<Cell<bool>>,
    switch_modifiers: Rc<Cell<Option<Modifiers>>>,
    settings: Rc<RefCell<Settings>>,
}

impl Shortcuts {
    pub fn install(
        server: &mut WaylandServer,
        settings: Rc<RefCell<Settings>>,
    ) -> io::Result<Self> {
        let mut shortcuts = Self {
            globals: Rc::new(RefCell::new(crate::global_shortcuts::Registry::default())),
            pending: Rc::new(RefCell::new(VecDeque::new())),
            repeat: repeat::Repeat::new()?,
            switching: Rc::new(Cell::new(false)),
            overview: Rc::new(Cell::new(false)),
            screenshot: Rc::new(Cell::new(false)),
            snap_picker: Rc::new(Cell::new(false)),
            snap_assist: Rc::new(Cell::new(false)),
            switch_modifiers: Rc::new(Cell::new(None)),
            settings,
        };
        shortcuts.install_filter(server);
        Ok(shortcuts)
    }

    fn install_filter(&mut self, server: &mut WaylandServer) {
        let captured = self.pending.clone();
        let active_switch = self.switching.clone();
        let overview_active = self.overview.clone();
        let screenshot_active = self.screenshot.clone();
        let snap_picker = self.snap_picker.clone();
        let snap_assist = self.snap_assist.clone();
        let switch_modifiers = self.switch_modifiers.clone();
        let settings = self.settings.clone();
        let globals = self.globals.clone();
        server.set_keyboard_filter(
            move |mods, symbol, target, inhibited, locked, owned_operation| {
                let settings = settings.borrow();
                if locked {
                    let sym = binding_sym(&symbol);
                    let chord = Chord::current(mods, sym);
                    let raw_chord = (mods.shift && !settings.bindings.contains_key(&chord))
                        .then(|| {
                            symbol
                                .raw_syms()
                                .first()
                                .map(|raw| Chord::current(mods, raw.raw()))
                        })
                        .flatten();
                    let binding = settings
                        .bindings
                        .get(&chord)
                        .or_else(|| raw_chord.and_then(|fallback| settings.bindings.get(&fallback)));
                    if let Some(Binding {
                        action: Action::Spawn(argv),
                        allow_when_locked: true,
                    }) = binding
                    {
                        captured.borrow_mut().push_back(Invocation::Spawn {
                            argv: argv.clone(),
                            allow_when_locked: true,
                        });
                        return KeyboardAction::Consume;
                    }
                    return KeyboardAction::Forward;
                }
                if screenshot_active.get() {
                    let sym = binding_sym(&symbol);
                    if is_modifier_keysym(sym) {
                        return KeyboardAction::Forward;
                    }
                    match sym {
                        keysyms::KEY_Escape => {
                            captured
                                .borrow_mut()
                                .push_back(Invocation::ScreenshotCancel);
                        }
                        keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                            captured
                                .borrow_mut()
                                .push_back(Invocation::ScreenshotConfirm);
                        }
                        _ => {}
                    }
                    return KeyboardAction::Consume;
                }
                if snap_picker.get() {
                let sym = binding_sym(&symbol);
                let action = match sym {
                    keysyms::KEY_Left | keysyms::KEY_h | keysyms::KEY_H => {
                        Some(SnapKey::Move(Direction::Left))
                    }
                    keysyms::KEY_Right | keysyms::KEY_l | keysyms::KEY_L => {
                        Some(SnapKey::Move(Direction::Right))
                    }
                    keysyms::KEY_Up | keysyms::KEY_k | keysyms::KEY_K => {
                        Some(SnapKey::Move(Direction::Up))
                    }
                    keysyms::KEY_Down | keysyms::KEY_j | keysyms::KEY_J => {
                        Some(SnapKey::Move(Direction::Down))
                    }
                    keysyms::KEY_1..=keysyms::KEY_6 => {
                        Some(SnapKey::Group((sym - keysyms::KEY_1) as usize))
                    }
                    keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                        Some(SnapKey::Confirm)
                    }
                    keysyms::KEY_Escape => Some(SnapKey::Cancel),
                    _ => None,
                };
                if let Some(action) = action {
                    captured.borrow_mut().push_back(Invocation::Snap(action));
                }
                return KeyboardAction::Consume;
            }
            if owned_operation.is_some() {
                let step = settings.steps.size(mods);
                let operation = match binding_sym(&symbol) {
                    keysyms::KEY_Control_L
                    | keysyms::KEY_Control_R
                    | keysyms::KEY_Shift_L
                    | keysyms::KEY_Shift_R => return KeyboardAction::ConsumeModifier,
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
            let sym = binding_sym(&symbol);
            let chord = Chord::current(mods, sym);
            if mods.logo && mods.shift && sym == keysyms::KEY_Escape {
                captured.borrow_mut().push_back(Invocation::DetachAgentView);
                return KeyboardAction::Consume;
            }
            if active_switch.get() {
                let invocation = match settings.bindings.get(&chord).map(|binding| &binding.action) {
                    Some(Action::Switch { previous }) => Some(Invocation::Switch {
                        origin: target.cloned(),
                        previous: *previous,
                        key: Some(symbol.raw_code()),
                    }),
                    _ => match sym {
                        keysyms::KEY_Escape => Some(Invocation::CancelSwitch),
                        keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                            Some(Invocation::ConfirmSwitch)
                        }
                        keysyms::KEY_h | keysyms::KEY_H | keysyms::KEY_Left => {
                            Some(Invocation::Switch {
                                origin: target.cloned(),
                                previous: true,
                                key: Some(symbol.raw_code()),
                            })
                        }
                        keysyms::KEY_l | keysyms::KEY_L | keysyms::KEY_Right => {
                            Some(Invocation::Switch {
                                origin: target.cloned(),
                                previous: false,
                                key: Some(symbol.raw_code()),
                            })
                        }
                        keysyms::KEY_Tab => Some(Invocation::Switch {
                            origin: target.cloned(),
                            previous: mods.shift,
                            key: Some(symbol.raw_code()),
                        }),
                        keysyms::KEY_ISO_Left_Tab => Some(Invocation::Switch {
                            origin: target.cloned(),
                            previous: true,
                            key: Some(symbol.raw_code()),
                        }),
                        keysyms::KEY_1..=keysyms::KEY_9 => {
                            Some(Invocation::SwitchSelect((sym - keysyms::KEY_1) as usize))
                        }
                        _ => None,
                    },
                };
                if let Some(invocation) = invocation {
                    captured.borrow_mut().push_back(invocation);
                }
                return KeyboardAction::Consume;
            }
            if overview_active.get() {
                if is_modifier_keysym(sym) {
                    return KeyboardAction::Forward;
                }
                match settings.bindings.get(&chord).map(|binding| &binding.action) {
                    Some(Action::ToggleOverview) => {
                        captured
                            .borrow_mut()
                            .push_back(Invocation::Overview(OverviewKey::Close));
                        return KeyboardAction::Consume;
                    }
                    Some(Action::ScreenshotRegion)
                        if mods.ctrl
                            || mods.alt
                            || mods.logo
                            || symbol.modified_sym().key_char().is_none() =>
                    {
                        captured
                            .borrow_mut()
                            .push_back(Invocation::ScreenshotRegion);
                        return KeyboardAction::Consume;
                    }
                    Some(Action::ScreenshotScreen)
                        if mods.ctrl
                            || mods.alt
                            || mods.logo
                            || symbol.modified_sym().key_char().is_none() =>
                    {
                        captured
                            .borrow_mut()
                            .push_back(Invocation::ScreenshotScreen);
                        return KeyboardAction::Consume;
                    }
                    Some(Action::ScreenshotWindow)
                        if mods.ctrl
                            || mods.alt
                            || mods.logo
                            || symbol.modified_sym().key_char().is_none() =>
                    {
                        captured
                            .borrow_mut()
                            .push_back(Invocation::ScreenshotWindow);
                        return KeyboardAction::Consume;
                    }
                    _ => {}
                }
                let overview_key = match sym {
                    keysyms::KEY_Escape => Some(OverviewKey::Cancel),
                    keysyms::KEY_Return | keysyms::KEY_KP_Enter => Some(OverviewKey::Confirm),
                    keysyms::KEY_Left => Some(OverviewKey::Move(Direction::Left)),
                    keysyms::KEY_Right => Some(OverviewKey::Move(Direction::Right)),
                    keysyms::KEY_Up => Some(OverviewKey::Move(Direction::Up)),
                    keysyms::KEY_Down => Some(OverviewKey::Move(Direction::Down)),
                    keysyms::KEY_Home => Some(OverviewKey::First),
                    keysyms::KEY_End => Some(OverviewKey::Last),
                    keysyms::KEY_Tab => Some(OverviewKey::Move(if mods.shift {
                        Direction::Left
                    } else {
                        Direction::Right
                    })),
                    keysyms::KEY_ISO_Left_Tab => Some(OverviewKey::Move(Direction::Left)),
                    keysyms::KEY_Delete => Some(OverviewKey::CloseSelected),
                    keysyms::KEY_BackSpace if mods.ctrl && !mods.alt && !mods.logo => {
                        Some(OverviewKey::DeleteWord)
                    }
                    keysyms::KEY_BackSpace => Some(OverviewKey::Backspace),
                    keysyms::KEY_u | keysyms::KEY_U
                        if mods.ctrl && !mods.alt && !mods.logo =>
                    {
                        Some(OverviewKey::ClearQuery)
                    }
                    keysyms::KEY_w | keysyms::KEY_W | keysyms::KEY_q | keysyms::KEY_Q
                        if mods.ctrl && !mods.alt && !mods.logo =>
                    {
                        Some(OverviewKey::CloseSelected)
                    }
                    _ if !mods.ctrl && !mods.alt && !mods.logo => symbol
                        .modified_sym()
                        .key_char()
                        .filter(|ch| !ch.is_control())
                        .map(OverviewKey::PushChar),
                    _ => None,
                };
                if let Some(key) = overview_key {
                    captured.borrow_mut().push_back(Invocation::Overview(key));
                }
                return KeyboardAction::Consume;
            }
            if snap_assist.get() {
                if is_modifier_keysym(sym) {
                    return KeyboardAction::Forward;
                }
                if !mods.ctrl && !mods.alt && !mods.logo {
                    let assist_action = match sym {
                        keysyms::KEY_Left => Some(SnapKey::Move(Direction::Left)),
                        keysyms::KEY_Right => Some(SnapKey::Move(Direction::Right)),
                        keysyms::KEY_Up => Some(SnapKey::Move(Direction::Up)),
                        keysyms::KEY_Down => Some(SnapKey::Move(Direction::Down)),
                        keysyms::KEY_Tab => Some(SnapKey::Move(if mods.shift {
                            Direction::Left
                        } else {
                            Direction::Right
                        })),
                        keysyms::KEY_ISO_Left_Tab => Some(SnapKey::Move(Direction::Left)),
                        keysyms::KEY_Return | keysyms::KEY_KP_Enter => Some(SnapKey::Confirm),
                        keysyms::KEY_Escape => {
                            snap_assist.set(false);
                            Some(SnapKey::Cancel)
                        }
                        _ => None,
                    };
                    if let Some(action) = assist_action {
                        captured
                            .borrow_mut()
                            .push_back(Invocation::SnapAssist(action));
                        return KeyboardAction::Consume;
                    }
                }
                snap_assist.set(false);
                captured
                    .borrow_mut()
                    .push_back(Invocation::SnapAssist(SnapKey::Cancel));
            }
            let first = Chord::current(mods, 0);
            let configured_modifiers = settings
                .bindings
                .range(first..)
                .next()
                .is_some_and(|(chord, _)| chord.modifiers == first.modifiers);
            if !configured_modifiers && globals.borrow().is_empty() {
                return KeyboardAction::Forward;
            }
            let raw_chord = (mods.shift && !settings.bindings.contains_key(&chord))
                .then(|| {
                    symbol
                        .raw_syms()
                        .first()
                        .map(|raw| Chord::current(mods, raw.raw()))
                })
                .flatten();
            let binding = settings
                .bindings
                .get(&chord)
                .or_else(|| raw_chord.and_then(|fallback| settings.bindings.get(&fallback)));
            let Some(binding) = binding else {
                let fallback_chord = raw_chord.unwrap_or(chord);
                if !inhibited
                    && let Some(binding) = globals
                        .borrow()
                        .find(&chord)
                        .or_else(|| globals.borrow().find(&fallback_chord))
                {
                    captured.borrow_mut().push_back(Invocation::Global {
                        binding,
                        key: symbol.raw_code(),
                    });
                    return KeyboardAction::Consume;
                }
                return KeyboardAction::Forward;
            };
            let action = &binding.action;
            if *action == Action::ToggleInhibition {
                return KeyboardAction::ToggleShortcutInhibition;
            }
            if inhibited && *action != Action::Window(Shortcut::ReleasePointer) {
                return KeyboardAction::Forward;
            }
            let invocation = match action {
                Action::Spawn(argv) => Invocation::Spawn {
                    argv: argv.clone(),
                    allow_when_locked: false,
                },
                Action::Quit => Invocation::Quit,
                Action::Window(Shortcut::Focus(direction)) => Invocation::Focus {
                    origin: target.cloned(),
                    direction: *direction,
                },
                Action::Window(operation) => {
                    let Some(target) = target else {
                        return KeyboardAction::Forward;
                    };
                    Invocation::Window {
                        operation: *operation,
                        target: target.clone(),
                        key: symbol.raw_code(),
                    }
                }
                Action::Cycle { previous } => Invocation::Cycle {
                    origin: target.cloned(),
                    previous: *previous,
                },
                Action::Switch { previous } => {
                    switch_modifiers.set(Some(chord.modifiers));
                    Invocation::Switch {
                        origin: target.cloned(),
                        previous: *previous,
                        key: Some(symbol.raw_code()),
                    }
                }
                Action::SwitchSpace(slot) => Invocation::SwitchSpace(*slot),
                Action::StepSpace { previous } => Invocation::StepSpace {
                    previous: *previous,
                },
                Action::FocusOutput(output) => Invocation::FocusOutput(output.clone()),
                Action::WindowMoveToOutput(output) => {
                    let Some(target) = target else {
                        return KeyboardAction::Forward;
                    };
                    Invocation::WindowMoveToOutput {
                        target: target.clone(),
                        output: output.clone(),
                    }
                }
                Action::ToggleScratchpad(name) => Invocation::ToggleScratchpad(name.clone()),
                Action::WindowToggleScratchpad(name) => {
                    let Some(target) = target else {
                        return KeyboardAction::Forward;
                    };
                    Invocation::WindowToggleScratchpad {
                        target: target.clone(),
                        name: name.clone(),
                    }
                }
                Action::TriggerGlobalShortcut { app_id, id } => Invocation::TriggerGlobalShortcut {
                    app_id: app_id.clone(),
                    id: id.clone(),
                    modifiers: chord.modifiers,
                    key: symbol.raw_code(),
                },
                Action::ToggleOverview => Invocation::ToggleOverview,
                Action::ScreenshotRegion => Invocation::ScreenshotRegion,
                Action::ScreenshotScreen => Invocation::ScreenshotScreen,
                Action::ScreenshotWindow => Invocation::ScreenshotWindow,
                Action::ToggleInhibition => unreachable!(),
            };
            captured.borrow_mut().push_back(invocation);
            KeyboardAction::Consume
        });
    }

    pub fn reconfigure(&mut self, server: &mut WaylandServer) -> io::Result<()> {
        self.pending.borrow_mut().clear();
        self.repeat.reset()?;
        self.switch_modifiers.set(None);
        self.install_filter(server);
        Ok(())
    }

    pub fn switch_held(&self, server: &WaylandServer) -> bool {
        self.switch_modifiers
            .get()
            .is_some_and(|mods| mods.switch_held(&server.physical_keyboard_modifiers()))
    }

    // The owner drains after every input event and Wayland callback. Deferred
    // X11 matching inherits the core's bounded handoff queue.
    pub fn next(&mut self, server: &WaylandServer) -> io::Result<Option<Invocation>> {
        if let Some(invocation) = self.pending.borrow_mut().pop_front() {
            self.repeat.start(server, &invocation)?;
            return Ok(Some(invocation));
        }
        self.repeat.poll(server, self.settings.borrow().steps)
    }

    pub fn set_switching(&self, active: bool) {
        self.switching.set(active);
        if !active {
            self.switch_modifiers.set(None);
        }
    }

    pub fn set_overview(&self, active: bool) {
        self.overview.set(active);
    }

    pub fn set_screenshot(&self, active: bool) {
        self.screenshot.set(active);
    }

    pub fn set_snap_picker(&self, active: bool) {
        self.snap_picker.set(active);
    }

    pub fn set_snap_assist(&self, active: bool) {
        self.snap_assist.set(active);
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
// Ordinary text enters neither path without a configured modifier group or an admitted operation.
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

fn is_modifier_keysym(sym: u32) -> bool {
    matches!(
        sym,
        keysyms::KEY_Control_L
            | keysyms::KEY_Control_R
            | keysyms::KEY_Shift_L
            | keysyms::KEY_Shift_R
            | keysyms::KEY_Alt_L
            | keysyms::KEY_Alt_R
            | keysyms::KEY_Meta_L
            | keysyms::KEY_Meta_R
            | keysyms::KEY_Super_L
            | keysyms::KEY_Super_R
            | keysyms::KEY_Hyper_L
            | keysyms::KEY_Hyper_R
            | keysyms::KEY_ISO_Level3_Shift
    )
}
