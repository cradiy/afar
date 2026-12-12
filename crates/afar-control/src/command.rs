use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::Failure;

pub const ACTIONS: [&str; 31] = [
    "app.spawn",
    "window.focus",
    "window.close",
    "window.snap_picker",
    "window.move",
    "window.resize",
    "window.set_minimized",
    "window.set_mode",
    "window.toggle_fullscreen",
    "window.toggle_maximized",
    "window.set_floating",
    "window.toggle_floating",
    "window.set_always_on_top",
    "window.toggle_always_on_top",
    "window.move_to_space",
    "focus.direction",
    "focus.cycle",
    "space.switch",
    "space.step",
    "layout.move",
    "layout.join",
    "layout.split",
    "layout.set_tabbed",
    "layout.toggle_tabbed",
    "layout.toggle_full_width",
    "layout.cycle_width",
    "layout.center_column",
    "screenshot",
    "screenshot.screen",
    "screenshot.window",
    "session.quit",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum HorizontalDirection {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Normal,
    Maximized,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum GpuMode {
    Hybrid,
    Integrated,
    Discrete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SpawnGpu {
    Auto,
    Integrated,
    Discrete,
}

#[derive(Debug, Clone, Serialize, Deserialize, Subcommand)]
#[serde(tag = "action", content = "args", deny_unknown_fields)]
pub enum Action {
    #[serde(rename = "app.spawn")]
    #[command(name = "app.spawn")]
    Spawn {
        #[arg(long, value_enum)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gpu: Option<SpawnGpu>,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    #[serde(rename = "layout.center_column")]
    #[command(name = "layout.center_column")]
    LayoutCenterColumn {},
    #[serde(rename = "layout.cycle_width")]
    #[command(name = "layout.cycle_width")]
    LayoutCycleWidth {},
    #[serde(rename = "layout.toggle_full_width")]
    #[command(name = "layout.toggle_full_width")]
    LayoutToggleFullWidth {},
    #[serde(rename = "layout.set_tabbed")]
    #[command(name = "layout.set_tabbed")]
    LayoutSetTabbed {
        #[arg(long, required = true, action = clap::ArgAction::Set)]
        enabled: bool,
    },
    #[serde(rename = "layout.toggle_tabbed")]
    #[command(name = "layout.toggle_tabbed")]
    LayoutToggleTabbed {},
    #[serde(rename = "layout.move")]
    #[command(name = "layout.move")]
    LayoutMove {
        #[arg(long, value_enum)]
        direction: Direction,
    },
    #[serde(rename = "layout.join")]
    #[command(name = "layout.join")]
    LayoutJoin {
        #[arg(long, value_enum)]
        direction: HorizontalDirection,
    },
    #[serde(rename = "layout.split")]
    #[command(name = "layout.split")]
    LayoutSplit {
        #[arg(long, value_enum)]
        direction: HorizontalDirection,
    },
    #[serde(rename = "window.focus")]
    #[command(name = "window.focus")]
    Focus {},
    #[serde(rename = "window.close")]
    #[command(name = "window.close")]
    Close {},
    #[serde(rename = "window.snap_picker")]
    #[command(name = "window.snap_picker")]
    SnapPicker,
    #[serde(rename = "window.move")]
    #[command(name = "window.move")]
    Move {
        #[arg(long, allow_hyphen_values = true)]
        dx: i32,
        #[arg(long, allow_hyphen_values = true)]
        dy: i32,
    },
    #[serde(rename = "window.resize")]
    #[command(name = "window.resize")]
    Resize {
        #[arg(long, allow_hyphen_values = true)]
        dx: i32,
        #[arg(long, allow_hyphen_values = true)]
        dy: i32,
    },
    #[serde(rename = "window.set_minimized")]
    #[command(name = "window.set_minimized")]
    SetMinimized {
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        minimized: bool,
    },
    #[serde(rename = "window.set_mode")]
    #[command(name = "window.set_mode")]
    SetMode {
        #[arg(long, value_enum)]
        mode: Mode,
    },
    #[serde(rename = "window.toggle_fullscreen")]
    #[command(name = "window.toggle_fullscreen")]
    ToggleFullscreen {},
    #[serde(rename = "window.toggle_maximized")]
    #[command(name = "window.toggle_maximized")]
    ToggleMaximized {},
    #[serde(rename = "window.set_floating")]
    #[command(name = "window.set_floating")]
    SetFloating {
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        floating: bool,
    },
    #[serde(rename = "window.toggle_floating")]
    #[command(name = "window.toggle_floating")]
    ToggleFloating {},
    #[serde(rename = "window.set_always_on_top")]
    #[command(name = "window.set_always_on_top")]
    SetAlwaysOnTop {
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        enabled: bool,
    },
    #[serde(rename = "window.toggle_always_on_top")]
    #[command(name = "window.toggle_always_on_top")]
    ToggleAlwaysOnTop {},
    #[serde(rename = "focus.direction")]
    #[command(name = "focus.direction")]
    FocusDirection {
        #[arg(long, value_enum)]
        direction: Direction,
    },
    #[serde(rename = "focus.cycle")]
    #[command(name = "focus.cycle")]
    FocusCycle {
        #[arg(long)]
        previous: bool,
    },
    #[serde(rename = "space.switch")]
    #[command(name = "space.switch")]
    SpaceSwitch {
        #[arg(long)]
        slot: u32,
    },
    #[serde(rename = "space.step")]
    #[command(name = "space.step")]
    SpaceStep {
        #[arg(long)]
        previous: bool,
    },
    #[serde(rename = "window.move_to_space")]
    #[command(name = "window.move_to_space")]
    WindowMoveToSpace {
        #[arg(long)]
        slot: u32,
    },
    #[serde(rename = "screenshot")]
    #[command(name = "screenshot")]
    Screenshot {},
    #[serde(rename = "screenshot.screen")]
    #[command(name = "screenshot.screen")]
    ScreenshotScreen {},
    #[serde(rename = "screenshot.window")]
    #[command(name = "screenshot.window")]
    ScreenshotWindow {},
    #[serde(rename = "session.quit")]
    #[command(name = "session.quit")]
    SessionQuit {},
}

#[derive(Debug)]
pub struct Invocation {
    pub action: Action,
    pub target: Option<String>,
}

impl Invocation {
    pub fn parse(mut params: Map<String, Value>) -> Result<Self, Failure> {
        let invalid = |message| Failure::new("invalid_params", message);
        let target = match params.remove("target") {
            None => None,
            Some(Value::String(target)) if target == "focused" || valid_handle(&target) => {
                Some(target)
            }
            Some(_) => {
                return Err(invalid(
                    "Target must be focused or a canonical window handle",
                ));
            }
        };
        let has_args = params.contains_key("args");
        let action = serde_json::from_value(Value::Object(params))
            .map_err(|error| Failure::new("invalid_params", error.to_string()))?;
        if let Action::Spawn { argv, .. } = &action {
            validate_spawn(argv).map_err(invalid)?;
            if target.is_some() {
                return Err(invalid("app.spawn does not accept a window target"));
            }
        }
        if matches!(action, Action::SnapPicker) && (has_args || target.is_some()) {
            return Err(invalid("window.snap_picker does not accept args or target"));
        }
        match &action {
            Action::SpaceSwitch { slot } => {
                if !(1..=9).contains(slot) {
                    return Err(invalid("space.switch slot must be in 1..=9"));
                }
                if target.is_some() {
                    return Err(invalid("space.switch does not accept a window target"));
                }
            }
            Action::SpaceStep { .. } => {
                if target.is_some() {
                    return Err(invalid("space.step does not accept a window target"));
                }
            }
            Action::WindowMoveToSpace { slot } => {
                if !(1..=9).contains(slot) {
                    return Err(invalid("window.move_to_space slot must be in 1..=9"));
                }
            }
            Action::Screenshot {} if target.is_some() => {
                return Err(invalid("screenshot does not accept a window target"));
            }
            Action::ScreenshotScreen {} if target.is_some() => {
                return Err(invalid(
                    "screenshot.screen does not accept a window target",
                ));
            }
            Action::SessionQuit {} if target.is_some() => {
                return Err(invalid("session.quit does not accept a window target"));
            }
            _ => {}
        }
        Ok(Self { action, target })
    }

    pub fn params(&self) -> Value {
        let mut value = serde_json::to_value(&self.action).expect("command serializes");
        if let Some(target) = &self.target {
            value
                .as_object_mut()
                .unwrap()
                .insert("target".into(), Value::String(target.clone()));
        }
        value
    }
}

pub fn validate_spawn(argv: &[String]) -> Result<(), &'static str> {
    if argv.first().is_none_or(|program| program.is_empty()) {
        return Err("app.spawn requires a nonempty executable");
    }
    if argv.iter().any(|argument| argument.contains('\0')) {
        return Err("app.spawn arguments cannot contain NUL");
    }
    Ok(())
}

fn valid_handle(handle: &str) -> bool {
    let Some(counter) = handle.strip_prefix('w') else {
        return false;
    };
    counter
        .as_bytes()
        .first()
        .is_some_and(|byte| (b'1'..=b'9').contains(byte))
        && counter.bytes().all(|byte| byte.is_ascii_digit())
}
