use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use afar_control::{Action, Client, Invocation, select_endpoint};
use clap::{Parser, Subcommand};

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
}

#[derive(Subcommand)]
enum ConfigCommand {
    Check,
    Reload,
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
        std::env::var_os("AFAR_CONTROL_SOCKET").map(Into::into),
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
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
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            action: Action::Spawn { argv },
        } = args.command
        else {
            panic!("expected spawn command")
        };
        assert!(target.is_none());
        assert_eq!(
            argv,
            ["test-app", "--title", "two words", "$(touch marker)"]
        );
    }
}
