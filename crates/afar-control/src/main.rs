use std::{
    io::{self, Read as _, Write},
    path::PathBuf,
    process::ExitCode,
};

use afar_control::{Action, Client, Invocation, default_runtime_dir, select_endpoint};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "afar-ctl",
    version,
    about = "Inspect and control an Afar desktop"
)]
struct Arguments {
    #[arg(long)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Hello,
    State,
    Watch,
    Config {
        #[command(subcommand)]
        operation: ConfigCommand,
    },
    Output {
        #[command(subcommand)]
        operation: OutputCommand,
    },
    Gpu {
        #[command(subcommand)]
        operation: GpuCommand,
    },
    Shortcuts {
        #[command(subcommand)]
        operation: ShortcutCommand,
    },
    #[command(name = "command")]
    Execute {
        #[arg(long, global = true)]
        target: Option<String>,
        #[command(subcommand)]
        action: Action,
    },
    Window {
        #[command(subcommand)]
        operation: WindowCommand,
    },
    Agent {
        #[command(subcommand)]
        operation: AgentCommand,
    },
}

#[derive(Subcommand)]
enum GpuCommand {
    /// Inspect detected GPUs, active render/display nodes, and configured mode
    Status,
    /// Switch GPU mode (hybrid, integrated, or discrete)
    Set {
        #[arg(value_enum)]
        mode: afar_control::GpuMode,
        /// Apply to the running session without updating config.kdl
        #[arg(long)]
        no_persist: bool,
        /// Override the primary DRM render device path
        #[arg(long, conflicts_with = "auto_render_device")]
        render_device: Option<PathBuf>,
        /// Clear any explicit render-device override and return to automatic selection
        #[arg(long, conflicts_with = "render_device")]
        auto_render_device: bool,
    },
}

#[derive(Subcommand)]
enum WindowCommand {
    Screenshot {
        #[arg(long)]
        target: Option<String>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentLifetimeArg {
    Manual,
    #[value(name = "owner_connection")]
    OwnerConnection,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentButtonArg {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentKeyStateArg {
    Pressed,
    Released,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentScrollSourceArg {
    Wheel,
    Finger,
    Continuous,
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
enum AgentWaitConditionArg {
    WindowMapped,
    WindowClosed,
    WindowTitle,
    FrameCommit,
}

#[derive(Subcommand)]
enum AgentClipboardCommand {
    Get {
        #[arg(long)]
        space: String,
        #[arg(long)]
        mime: Option<String>,
    },
    Set {
        #[arg(long)]
        space: String,
        #[arg(long, required_unless_present = "stdin", conflicts_with = "stdin")]
        text: Option<String>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        mime: Option<String>,
    },
}

#[derive(Subcommand)]
enum AgentWindowCommand {
    Close {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: String,
    },
    Move {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: String,
        #[arg(long, allow_hyphen_values = true)]
        x: i32,
        #[arg(long, allow_hyphen_values = true)]
        y: i32,
    },
    Resize {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: String,
        #[arg(long)]
        width: i32,
        #[arg(long)]
        height: i32,
    },
    Mode {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: String,
        #[arg(long, value_enum)]
        mode: afar_control::Mode,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = 1280)]
        width: i32,
        #[arg(long, default_value_t = 720)]
        height: i32,
        #[arg(long, default_value_t = 1.0)]
        scale: f64,
        #[arg(long)]
        refresh_hz: Option<f64>,
        #[arg(long, value_enum, default_value_t = AgentLifetimeArg::Manual)]
        lifetime: AgentLifetimeArg,
        #[arg(long)]
        idle_timeout: Option<u64>,
    },
    List,
    State {
        #[arg(long)]
        space: String,
    },
    Destroy {
        #[arg(long)]
        space: String,
    },
    Spawn {
        #[arg(long)]
        space: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    Screenshot {
        #[arg(long)]
        space: String,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        advance_frame: bool,
        #[arg(long, conflicts_with = "region")]
        window: Option<String>,
        #[arg(long, conflicts_with = "window")]
        region: Option<String>,
    },
    Click {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        x: f64,
        #[arg(long, allow_hyphen_values = true)]
        y: f64,
        #[arg(long, value_enum, default_value_t = AgentButtonArg::Left)]
        button: AgentButtonArg,
        #[arg(long, default_value_t = 1)]
        count: u32,
    },
    Drag {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        from_x: f64,
        #[arg(long, allow_hyphen_values = true)]
        from_y: f64,
        #[arg(long, allow_hyphen_values = true)]
        to_x: f64,
        #[arg(long, allow_hyphen_values = true)]
        to_y: f64,
        #[arg(long, value_enum, default_value_t = AgentButtonArg::Left)]
        button: AgentButtonArg,
        #[arg(long, default_value_t = 8)]
        steps: u32,
    },
    Motion {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        x: f64,
        #[arg(long, allow_hyphen_values = true)]
        y: f64,
    },
    Key {
        #[arg(long)]
        space: String,
        #[arg(long)]
        keycode: u32,
        #[arg(long, value_enum, default_value_t = AgentKeyStateArg::Pressed)]
        state: AgentKeyStateArg,
    },
    Type {
        #[arg(long)]
        space: String,
        #[arg(long)]
        text: String,
    },
    Combo {
        #[arg(long)]
        space: String,
        #[arg(long)]
        keys: String,
    },
    Scroll {
        #[arg(long)]
        space: String,
        #[arg(long, requires_all = ["x", "y"])]
        window: Option<String>,
        #[arg(long, allow_hyphen_values = true, requires = "y")]
        x: Option<f64>,
        #[arg(long, allow_hyphen_values = true, requires = "x")]
        y: Option<f64>,
        #[arg(long, allow_hyphen_values = true, default_value_t = 0.0)]
        dx: f64,
        #[arg(long, allow_hyphen_values = true, default_value_t = 0.0)]
        dy: f64,
        #[arg(long, value_enum, default_value_t = AgentScrollSourceArg::Wheel)]
        source: AgentScrollSourceArg,
    },
    Batch {
        #[arg(long)]
        space: String,
        #[arg(long, required_unless_present = "stdin", conflicts_with = "stdin")]
        events_json: Option<String>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        continue_on_error: bool,
    },
    Wait {
        #[arg(long)]
        space: String,
        #[arg(long, value_enum)]
        condition: AgentWaitConditionArg,
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        app_id: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    Focus {
        #[arg(long)]
        space: String,
        #[arg(long)]
        window: Option<String>,
    },
    Clipboard {
        #[command(subcommand)]
        operation: AgentClipboardCommand,
    },
    Resize {
        #[arg(long)]
        space: String,
        #[arg(long)]
        width: i32,
        #[arg(long)]
        height: i32,
        #[arg(long)]
        scale: Option<f64>,
        #[arg(long)]
        refresh_hz: Option<f64>,
    },
    Window {
        #[command(subcommand)]
        operation: AgentWindowCommand,
    },
    Preview {
        #[arg(long)]
        space: String,
    },
    Observe {
        #[arg(long)]
        space: String,
    },
    Takeover {
        #[arg(long)]
        space: String,
        #[arg(long)]
        shared: bool,
    },
    Detach {
        #[arg(long)]
        space: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    Check,
    Reload,
    Get {
        #[arg(long, value_enum)]
        source: ConfigSource,
    },
    Apply {
        #[arg(long)]
        file: PathBuf,
        #[arg(long, required_unless_present = "runtime", conflicts_with = "runtime")]
        persist: bool,
        #[arg(long)]
        runtime: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ConfigSource {
    File,
    Runtime,
}

#[derive(Subcommand)]
enum OutputCommand {
    Scale {
        #[arg(long)]
        name: String,
        #[arg(long)]
        scale: f64,
    },
}

#[derive(Subcommand)]
enum ShortcutCommand {
    Check {
        #[arg(long)]
        trigger: String,
    },
    Listen {
        #[arg(long)]
        id: String,
        #[arg(long)]
        trigger: String,
    },
}

fn main() -> ExitCode {
    let arguments = Arguments::parse();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .format_timestamp(None)
        .init();
    match run(arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Arguments) -> Result<(), Box<dyn std::error::Error>> {
    let path = select_endpoint(
        arguments.socket,
        std::env::var_os("AFAR_CONTROL_SOCKET")
            .filter(|value| !value.is_empty())
            .map(Into::into),
        default_runtime_dir(),
    )?;
    let mut client = Client::connect(&path)?;
    match arguments.command {
        Command::Hello => println!("{}", serde_json::to_string(&client.hello()?)?),
        Command::State => println!("{}", client.call("state.get", serde_json::json!({}))?),
        Command::Config {
            operation: ConfigCommand::Check,
        } => println!("{}", client.call("config.check", serde_json::json!({}))?),
        Command::Config {
            operation: ConfigCommand::Reload,
        } => println!("{}", client.call("config.reload", serde_json::json!({}))?),
        Command::Config {
            operation: ConfigCommand::Get { source },
        } => println!("{}", client.call("config.get", serde_json::json!({"source":match source {ConfigSource::File => "file", ConfigSource::Runtime => "runtime"}}))?),
        Command::Config {
            operation: ConfigCommand::Apply { file, persist, runtime: _ },
        } => {
            let source = std::fs::read_to_string(file)?;
            println!("{}", client.call("config.apply", serde_json::json!({"kdl":source,"persist":persist}))?);
        }
        Command::Output {
            operation: OutputCommand::Scale { name, scale },
        } => {
            println!(
                "{}",
                client.call(
                    "output.set_scale",
                    afar_control::json!({"name":name,"scale":scale})
                )?
            );
        }
        Command::Gpu { operation } => match operation {
            GpuCommand::Status => println!("{}", client.gpu_get()?),
            GpuCommand::Set {
                mode,
                no_persist,
                render_device,
                auto_render_device,
            } => {
                let render_override = if auto_render_device {
                    Some(None)
                } else {
                    render_device.as_deref().map(Some)
                };
                println!(
                    "{}",
                    client.gpu_set_mode(mode, !no_persist, render_override)?
                );
            }
        },
        Command::Shortcuts {
            operation: ShortcutCommand::Check { trigger },
        } => {
            println!(
                "{}",
                client.call("shortcuts.check", afar_control::json!({"trigger":trigger}))?
            );
        }
        Command::Shortcuts {
            operation: ShortcutCommand::Listen { id, trigger },
        } => {
            let result = client.call(
                "shortcuts.register",
                afar_control::json!({"id":id,"trigger":trigger}),
            )?;
            let mut output = io::stdout().lock();
            writeln!(output, "{result}")?;
            output.flush()?;
            loop {
                let event = client.next_shortcut_event()?;
                let mut frame = serde_json::to_value(event)?;
                frame.as_object_mut().unwrap().insert("v".into(), 1.into());
                writeln!(output, "{frame}")?;
                output.flush()?;
            }
        }
        Command::Watch => {
            let snapshot = client.subscribe()?;
            let mut output = io::stdout().lock();
            writeln!(output, "{snapshot}")?;
            output.flush()?;
            loop {
                let event = client.next_event()?;
                writeln!(
                    output,
                    "{}",
                    afar_control::json!({"v":1,"event":"desktop.changed","data":event})
                )?;
                output.flush()?;
            }
        }
        Command::Execute { target, action } => println!(
            "{}",
            client.call("command.execute", Invocation { action, target }.params())?
        ),
        Command::Window { operation } => match operation {
            WindowCommand::Screenshot { target, output } => {
                let mut params = serde_json::Map::new();
                if let Some(target) = target {
                    params.insert("target".into(), target.into());
                }
                if let Some(output) = output {
                    params.insert(
                        "path".into(),
                        output.to_string_lossy().into_owned().into(),
                    );
                }
                println!(
                    "{}",
                    client.call("window.screenshot", serde_json::Value::Object(params))?
                );
            }
        },
        Command::Agent { operation } => run_agent(&mut client, operation)?,
    }
    Ok(())
}

fn parse_refresh_hz_to_millihertz(hz: f64) -> Result<i32, String> {
    if !hz.is_finite() || !(1.0..=1000.0).contains(&hz) {
        return Err("refresh-hz must be a finite number in 1..=1000".into());
    }
    let mhz = (hz * 1000.0).round() as i64;
    if !(1_000..=1_000_000).contains(&mhz) {
        return Err("refresh-hz must be in 1..=1000".into());
    }
    Ok(mhz as i32)
}

fn run_agent(
    client: &mut Client,
    operation: AgentCommand,
) -> Result<(), Box<dyn std::error::Error>> {
    let reply = match operation {
        AgentCommand::Create {
            name,
            width,
            height,
            scale,
            refresh_hz,
            lifetime,
            idle_timeout,
        } => {
            let mut params = serde_json::Map::new();
            params.insert("name".into(), afar_control::json!(name));
            params.insert("width".into(), afar_control::json!(width));
            params.insert("height".into(), afar_control::json!(height));
            params.insert("scale".into(), afar_control::json!(scale));
            if let Some(hz) = refresh_hz {
                let mhz = parse_refresh_hz_to_millihertz(hz)?;
                params.insert("refresh_millihertz".into(), afar_control::json!(mhz));
            }
            params.insert(
                "lifetime".into(),
                afar_control::json!(match lifetime {
                    AgentLifetimeArg::Manual => "manual",
                    AgentLifetimeArg::OwnerConnection => "owner_connection",
                }),
            );
            if let Some(secs) = idle_timeout {
                params.insert("idle_timeout_secs".into(), afar_control::json!(secs));
            }
            client.call("agent.create", serde_json::Value::Object(params))?
        }
        AgentCommand::List => client.call("agent.list", afar_control::json!({}))?,
        AgentCommand::State { space } => {
            client.call("agent.state", afar_control::json!({ "space": space }))?
        }
        AgentCommand::Destroy { space } => {
            client.call("agent.destroy", afar_control::json!({ "space": space }))?
        }
        AgentCommand::Spawn { space, argv } => client.call(
            "agent.spawn",
            afar_control::json!({ "space": space, "argv": argv }),
        )?,
        AgentCommand::Screenshot {
            space,
            output,
            advance_frame,
            window,
            region,
        } => {
            let mut params = serde_json::Map::new();
            params.insert("space".into(), afar_control::json!(space));
            params.insert("path".into(), afar_control::json!(output));
            params.insert("advance_frame".into(), afar_control::json!(advance_frame));
            if let Some(window) = window {
                params.insert("window".into(), afar_control::json!(window));
            }
            if let Some(region_raw) = region {
                let parts: Vec<&str> = region_raw.split(',').collect();
                if parts.len() != 4 {
                    return Err("region must be X,Y,WIDTH,HEIGHT".into());
                }
                let x: i32 = parts[0].trim().parse()?;
                let y: i32 = parts[1].trim().parse()?;
                let width: i32 = parts[2].trim().parse()?;
                let height: i32 = parts[3].trim().parse()?;
                params.insert(
                    "region".into(),
                    afar_control::json!({
                        "x": x,
                        "y": y,
                        "width": width,
                        "height": height,
                    }),
                );
            }
            client.call("agent.screenshot", serde_json::Value::Object(params))?
        }
        AgentCommand::Click {
            space,
            window,
            x,
            y,
            button,
            count,
        } => {
            let mut event = serde_json::Map::new();
            event.insert("type".into(), afar_control::json!("pointer_click"));
            if let Some(window) = window {
                event.insert("window".into(), afar_control::json!(window));
            }
            event.insert("x".into(), afar_control::json!(x));
            event.insert("y".into(), afar_control::json!(y));
            event.insert(
                "button".into(),
                afar_control::json!(match button {
                    AgentButtonArg::Left => "left",
                    AgentButtonArg::Right => "right",
                    AgentButtonArg::Middle => "middle",
                }),
            );
            if count != 1 {
                event.insert("count".into(), afar_control::json!(count));
            }
            client.call(
                "agent.input",
                afar_control::json!({
                    "space": space,
                    "event": serde_json::Value::Object(event),
                }),
            )?
        }
        AgentCommand::Drag {
            space,
            window,
            from_x,
            from_y,
            to_x,
            to_y,
            button,
            steps,
        } => {
            let mut event = serde_json::Map::new();
            event.insert("type".into(), afar_control::json!("pointer_drag"));
            if let Some(window) = window {
                event.insert("window".into(), afar_control::json!(window));
            }
            event.insert("from_x".into(), afar_control::json!(from_x));
            event.insert("from_y".into(), afar_control::json!(from_y));
            event.insert("to_x".into(), afar_control::json!(to_x));
            event.insert("to_y".into(), afar_control::json!(to_y));
            event.insert(
                "button".into(),
                afar_control::json!(match button {
                    AgentButtonArg::Left => "left",
                    AgentButtonArg::Right => "right",
                    AgentButtonArg::Middle => "middle",
                }),
            );
            event.insert("steps".into(), afar_control::json!(steps));
            client.call(
                "agent.input",
                afar_control::json!({
                    "space": space,
                    "event": serde_json::Value::Object(event),
                }),
            )?
        }
        AgentCommand::Motion { space, window, x, y } => {
            let mut event = serde_json::Map::new();
            event.insert("type".into(), afar_control::json!("pointer_motion"));
            if let Some(window) = window {
                event.insert("window".into(), afar_control::json!(window));
            }
            event.insert("x".into(), afar_control::json!(x));
            event.insert("y".into(), afar_control::json!(y));
            client.call(
                "agent.input",
                afar_control::json!({
                    "space": space,
                    "event": serde_json::Value::Object(event),
                }),
            )?
        }
        AgentCommand::Key {
            space,
            keycode,
            state,
        } => client.call(
            "agent.input",
            afar_control::json!({
                "space": space,
                "event": {
                    "type": "key",
                    "keycode": keycode,
                    "state": match state {
                        AgentKeyStateArg::Pressed => "pressed",
                        AgentKeyStateArg::Released => "released",
                    },
                },
            }),
        )?,
        AgentCommand::Type { space, text } => client.call(
            "agent.input",
            afar_control::json!({
                "space": space,
                "event": { "type": "text", "text": text },
            }),
        )?,
        AgentCommand::Combo { space, keys } => {
            let parts: Vec<&str> = keys.split('+').collect();
            client.call(
                "agent.input",
                afar_control::json!({
                    "space": space,
                    "event": { "type": "key_combo", "keys": parts },
                }),
            )?
        }
        AgentCommand::Scroll {
            space,
            window,
            x,
            y,
            dx,
            dy,
            source,
        } => {
            let mut event = serde_json::Map::new();
            event.insert("type".into(), afar_control::json!("pointer_scroll"));
            if let Some(window) = window {
                event.insert("window".into(), afar_control::json!(window));
            }
            if let (Some(x), Some(y)) = (x, y) {
                event.insert("x".into(), afar_control::json!(x));
                event.insert("y".into(), afar_control::json!(y));
            }
            event.insert("dx".into(), afar_control::json!(dx));
            event.insert("dy".into(), afar_control::json!(dy));
            event.insert(
                "source".into(),
                afar_control::json!(match source {
                    AgentScrollSourceArg::Wheel => "wheel",
                    AgentScrollSourceArg::Finger => "finger",
                    AgentScrollSourceArg::Continuous => "continuous",
                }),
            );
            client.call(
                "agent.input",
                afar_control::json!({
                    "space": space,
                    "event": serde_json::Value::Object(event),
                }),
            )?
        }
        AgentCommand::Batch {
            space,
            events_json,
            stdin,
            continue_on_error,
        } => {
            let raw = if stdin {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                events_json.expect("clap requires --events-json or --stdin")
            };
            let events: serde_json::Value = serde_json::from_str(&raw)?;
            client.call(
                "agent.input",
                afar_control::json!({
                    "space": space,
                    "event": {
                        "type": "batch",
                        "events": events,
                        "stop_on_error": !continue_on_error,
                    },
                }),
            )?
        }
        AgentCommand::Wait {
            space,
            condition,
            window,
            app_id,
            title,
            timeout_ms,
        } => {
            let mut params = serde_json::Map::new();
            params.insert("space".into(), afar_control::json!(space));
            params.insert(
                "condition".into(),
                afar_control::json!(match condition {
                    AgentWaitConditionArg::WindowMapped => "window_mapped",
                    AgentWaitConditionArg::WindowClosed => "window_closed",
                    AgentWaitConditionArg::WindowTitle => "window_title",
                    AgentWaitConditionArg::FrameCommit => "frame_commit",
                }),
            );
            if let Some(window) = window {
                params.insert("window".into(), afar_control::json!(window));
            }
            if let Some(app_id) = app_id {
                params.insert("app_id".into(), afar_control::json!(app_id));
            }
            if let Some(title) = title {
                params.insert("title".into(), afar_control::json!(title));
            }
            params.insert("timeout_ms".into(), afar_control::json!(timeout_ms));
            client.call("agent.wait", serde_json::Value::Object(params))?
        }
        AgentCommand::Focus { space, window } => client.call(
            "agent.input",
            afar_control::json!({
                "space": space,
                "event": { "type": "focus_window", "window": window },
            }),
        )?,
        AgentCommand::Clipboard { operation } => match operation {
            AgentClipboardCommand::Get { space, mime } => {
                let mut params = serde_json::Map::new();
                params.insert("space".into(), afar_control::json!(space));
                if let Some(mime) = mime {
                    params.insert("mime".into(), afar_control::json!(mime));
                }
                client.call("agent.clipboard.get", serde_json::Value::Object(params))?
            }
            AgentClipboardCommand::Set {
                space,
                text,
                stdin,
                mime,
            } => {
                let payload = if stdin {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                } else {
                    text.expect("clap requires text or --stdin")
                };
                let mut params = serde_json::Map::new();
                params.insert("space".into(), afar_control::json!(space));
                params.insert("text".into(), afar_control::json!(payload));
                if let Some(mime) = mime {
                    params.insert("mime".into(), afar_control::json!(mime));
                }
                client.call("agent.clipboard.set", serde_json::Value::Object(params))?
            }
        },
        AgentCommand::Resize {
            space,
            width,
            height,
            scale,
            refresh_hz,
        } => {
            let mut params = serde_json::Map::new();
            params.insert("space".into(), afar_control::json!(space));
            params.insert("width".into(), afar_control::json!(width));
            params.insert("height".into(), afar_control::json!(height));
            if let Some(scale) = scale {
                params.insert("scale".into(), afar_control::json!(scale));
            }
            if let Some(hz) = refresh_hz {
                let mhz = parse_refresh_hz_to_millihertz(hz)?;
                params.insert("refresh_millihertz".into(), afar_control::json!(mhz));
            }
            client.call("agent.resize", serde_json::Value::Object(params))?
        }
        AgentCommand::Window { operation } => match operation {
            AgentWindowCommand::Close { space, window } => client.call(
                "agent.window",
                afar_control::json!({
                    "space": space,
                    "window": window,
                    "action": "close",
                }),
            )?,
            AgentWindowCommand::Move {
                space,
                window,
                x,
                y,
            } => client.call(
                "agent.window",
                afar_control::json!({
                    "space": space,
                    "window": window,
                    "action": "move",
                    "x": x,
                    "y": y,
                }),
            )?,
            AgentWindowCommand::Resize {
                space,
                window,
                width,
                height,
            } => client.call(
                "agent.window",
                afar_control::json!({
                    "space": space,
                    "window": window,
                    "action": "resize",
                    "width": width,
                    "height": height,
                }),
            )?,
            AgentWindowCommand::Mode {
                space,
                window,
                mode,
            } => client.call(
                "agent.window",
                afar_control::json!({
                    "space": space,
                    "window": window,
                    "action": "set_mode",
                    "mode": mode,
                }),
            )?,
        },
        AgentCommand::Preview { space } => client.call(
            "agent.view",
            afar_control::json!({ "space": space, "mode": "preview" }),
        )?,
        AgentCommand::Observe { space } => client.call(
            "agent.view",
            afar_control::json!({ "space": space, "mode": "observe" }),
        )?,
        AgentCommand::Takeover { space, shared } => client.call(
            "agent.view",
            afar_control::json!({
                "space": space,
                "mode": "takeover",
                "exclusive": !shared,
            }),
        )?,
        AgentCommand::Detach { space } => {
            let mut params = serde_json::Map::new();
            params.insert("mode".into(), afar_control::json!("detached"));
            if let Some(space) = space {
                params.insert("space".into(), afar_control::json!(space));
            }
            client.call("agent.view", serde_json::Value::Object(params))?
        }
    };
    println!("{reply}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applying_configuration_requires_an_explicit_storage_choice() {
        let base = ["afar-ctl", "config", "apply", "--file", "config.kdl"];
        assert!(Arguments::try_parse_from(base).is_err());
        assert!(
            Arguments::try_parse_from(base.into_iter().chain(["--runtime", "--persist"])).is_err()
        );
        for mode in ["--runtime", "--persist"] {
            let arguments = Arguments::try_parse_from(base.into_iter().chain([mode])).unwrap();
            let Command::Config {
                operation:
                    ConfigCommand::Apply {
                        persist, runtime, ..
                    },
            } = arguments.command
            else {
                panic!("expected configuration apply");
            };
            assert_eq!(
                (persist, runtime),
                (mode == "--persist", mode == "--runtime")
            );
        }
    }

    #[test]
    fn spawn_cli_passes_program_options_and_whitespace_as_literal_arguments() {
        let args = Arguments::try_parse_from([
            "afar-ctl",
            "command",
            "app.spawn",
            "test-app",
            "--title",
            "two words",
            "$(touch marker)",
        ])
        .unwrap();
        let Command::Execute {
            target,
            action: Action::Spawn { argv, gpu },
        } = args.command
        else {
            panic!("expected spawn command")
        };
        assert!(target.is_none());
        assert!(gpu.is_none());
        assert_eq!(
            argv,
            ["test-app", "--title", "two words", "$(touch marker)"]
        );

        let gpu_spawn = Arguments::try_parse_from([
            "afar-ctl",
            "command",
            "app.spawn",
            "--gpu",
            "discrete",
            "--",
            "vkcube",
            "--gpu",
            "0",
        ])
        .unwrap();
        let Command::Execute {
            action: Action::Spawn { argv, gpu },
            ..
        } = gpu_spawn.command
        else {
            panic!("expected spawn command")
        };
        assert_eq!(gpu, Some(afar_control::SpawnGpu::Discrete));
        assert_eq!(argv, ["vkcube", "--gpu", "0"]);
    }

    #[test]
    fn gpu_cli_subcommands_parse_status_and_set_options() {
        let status = Arguments::try_parse_from(["afar-ctl", "gpu", "status"]).unwrap();
        assert!(matches!(
            status.command,
            Command::Gpu {
                operation: GpuCommand::Status
            }
        ));

        let set = Arguments::try_parse_from([
            "afar-ctl",
            "gpu",
            "set",
            "discrete",
            "--no-persist",
            "--render-device",
            "/dev/dri/renderD129",
        ])
        .unwrap();
        assert!(matches!(
            set.command,
            Command::Gpu {
                operation: GpuCommand::Set {
                    mode: afar_control::GpuMode::Discrete,
                    no_persist: true,
                    render_device: Some(ref path),
                    auto_render_device: false,
                }
            } if path == std::path::Path::new("/dev/dri/renderD129")
        ));

        let reset = Arguments::try_parse_from([
            "afar-ctl",
            "gpu",
            "set",
            "hybrid",
            "--auto-render-device",
        ])
        .unwrap();
        assert!(matches!(
            reset.command,
            Command::Gpu {
                operation: GpuCommand::Set {
                    mode: afar_control::GpuMode::Hybrid,
                    no_persist: false,
                    render_device: None,
                    auto_render_device: true,
                }
            }
        ));
    }

    #[test]
    fn agent_cli_subcommands_parse_space_view_and_spawn_arguments() {
        let create = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "create",
            "--name",
            "ci",
            "--lifetime",
            "owner_connection",
            "--idle-timeout",
            "30",
        ])
        .unwrap();
        assert!(matches!(
            create.command,
            Command::Agent {
                operation: AgentCommand::Create {
                    width: 1280,
                    height: 720,
                    idle_timeout: Some(30),
                    ..
                }
            }
        ));

        let spawn = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "spawn",
            "--space",
            "s2",
            "--",
            "foot",
            "-e",
            "sh",
        ])
        .unwrap();
        let Command::Agent {
            operation: AgentCommand::Spawn { space, argv },
        } = spawn.command
        else {
            panic!("expected agent spawn");
        };
        assert_eq!(space, "s2");
        assert_eq!(argv, ["foot", "-e", "sh"]);

        let takeover = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "takeover",
            "--space",
            "s2",
            "--shared",
        ])
        .unwrap();
        assert!(matches!(
            takeover.command,
            Command::Agent {
                operation: AgentCommand::Takeover { shared: true, .. }
            }
        ));

        let switch =
            Arguments::try_parse_from(["afar-ctl", "command", "space.switch", "--slot", "3"])
                .unwrap();
        assert!(matches!(
            switch.command,
            Command::Execute {
                action: Action::SpaceSwitch { slot: 3 },
                ..
            }
        ));

        let typed = Arguments::try_parse_from([
            "afar-ctl", "agent", "type", "--space", "s2", "--text", "hello",
        ])
        .unwrap();
        assert!(matches!(
            typed.command,
            Command::Agent {
                operation: AgentCommand::Type { .. }
            }
        ));

        let combo = Arguments::try_parse_from([
            "afar-ctl", "agent", "combo", "--space", "s2", "--keys", "Ctrl+Shift+t",
        ])
        .unwrap();
        assert!(matches!(
            combo.command,
            Command::Agent {
                operation: AgentCommand::Combo { .. }
            }
        ));

        let scroll = Arguments::try_parse_from([
            "afar-ctl", "agent", "scroll", "--space", "s2", "--x", "10", "--y", "20", "--dy",
            "-15", "--source", "finger",
        ])
        .unwrap();
        assert!(matches!(
            scroll.command,
            Command::Agent {
                operation: AgentCommand::Scroll {
                    x: Some(_),
                    y: Some(_),
                    source: AgentScrollSourceArg::Finger,
                    ..
                }
            }
        ));
        assert!(
            Arguments::try_parse_from([
                "afar-ctl", "agent", "scroll", "--space", "s2", "--x", "10", "--dy", "1",
            ])
            .is_err()
        );
        assert!(
            Arguments::try_parse_from([
                "afar-ctl", "agent", "scroll", "--space", "s2", "--window", "w1", "--dy", "1",
            ])
            .is_err()
        );

        let rel_click = Arguments::try_parse_from([
            "afar-ctl", "agent", "click", "--space", "s2", "--window", "w1", "--x", "12", "--y",
            "8",
        ])
        .unwrap();
        assert!(matches!(
            rel_click.command,
            Command::Agent {
                operation: AgentCommand::Click {
                    window: Some(ref w),
                    ..
                }
            } if w == "w1"
        ));

        let wait = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "wait",
            "--space",
            "s2",
            "--condition",
            "window_title",
            "--title",
            "*Ready*",
            "--timeout-ms",
            "2500",
        ])
        .unwrap();
        assert!(matches!(
            wait.command,
            Command::Agent {
                operation: AgentCommand::Wait {
                    condition: AgentWaitConditionArg::WindowTitle,
                    timeout_ms: 2500,
                    ..
                }
            }
        ));

        let create_fast = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "create",
            "--name",
            "bench",
            "--refresh-hz",
            "144",
        ])
        .unwrap();
        assert!(matches!(
            create_fast.command,
            Command::Agent {
                operation: AgentCommand::Create {
                    refresh_hz: Some(hz),
                    ..
                }
            } if (hz - 144.0).abs() < f64::EPSILON
        ));

        let resize_fast = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "resize",
            "--space",
            "s2",
            "--width",
            "1920",
            "--height",
            "1080",
            "--refresh-hz",
            "59.94",
        ])
        .unwrap();
        assert!(matches!(
            resize_fast.command,
            Command::Agent {
                operation: AgentCommand::Resize {
                    refresh_hz: Some(hz),
                    ..
                }
            } if (hz - 59.94).abs() < 1e-9
        ));
        assert_eq!(parse_refresh_hz_to_millihertz(1.0).unwrap(), 1_000);
        assert_eq!(parse_refresh_hz_to_millihertz(59.94).unwrap(), 59_940);
        assert_eq!(parse_refresh_hz_to_millihertz(144.0).unwrap(), 144_000);
        assert_eq!(parse_refresh_hz_to_millihertz(1000.0).unwrap(), 1_000_000);
        assert!(parse_refresh_hz_to_millihertz(0.5).is_err());
        assert!(parse_refresh_hz_to_millihertz(1000.1).is_err());
        assert!(parse_refresh_hz_to_millihertz(f64::NAN).is_err());

        let batch = Arguments::try_parse_from([
            "afar-ctl",
            "agent",
            "batch",
            "--space",
            "s2",
            "--events-json",
            "[{\"type\":\"text\",\"text\":\"hi\"}]",
            "--continue-on-error",
        ])
        .unwrap();
        assert!(matches!(
            batch.command,
            Command::Agent {
                operation: AgentCommand::Batch {
                    events_json: Some(_),
                    stdin: false,
                    continue_on_error: true,
                    ..
                }
            }
        ));
    }
}
