use std::{io, path::PathBuf, process::ExitCode};

use clap::Parser;

mod commands;
mod config;
mod control;
mod cursor;
mod direct;
mod launch;
mod policy;
mod services;
mod session;
mod startup;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    version,
    about = "Run an Elara Wayland session",
    after_help = "Default bindings: Super+Q closes, Super+H/J/K/L or arrows focus, Super+F toggles full column width, Super+Shift+F toggles fullscreen, Super+M toggles maximization, Super+V toggles floating override.\nSuper+left drag moves; Super+right drag resizes.\nUse --print-default-config to inspect the built-in KDL configuration.\nStandalone: Ctrl+Alt+F1..F12 switches virtual terminal."
)]
struct Arguments {
    /// KDL configuration file (defaults to $XDG_CONFIG_HOME/elara/config.kdl)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Validate configuration and exit without starting a display session
    #[arg(long, conflicts_with = "print_default_config")]
    check_config: bool,

    /// Print the built-in KDL configuration and exit
    #[arg(long)]
    print_default_config: bool,

    /// Primary DRM device for a standalone session
    #[arg(long, requires = "connector")]
    drm_device: Option<PathBuf>,

    /// DRM connector name for the standalone session
    #[arg(long, requires = "drm_device")]
    connector: Option<String>,

    /// Absolute path of the Wayland listening socket
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Absolute automation socket path (otherwise created under XDG_RUNTIME_DIR)
    #[arg(long)]
    control_socket: Option<PathBuf>,

    /// Input method executable, connected through a private WAYLAND_SOCKET
    #[arg(long)]
    input_method: Option<PathBuf>,

    /// Desktop shell executable, authorized through a private WAYLAND_SOCKET
    #[arg(long)]
    shell: Option<PathBuf>,

    /// Start an authenticated local XWayland server for X11 applications
    #[arg(long)]
    xwayland: bool,
}

fn main() -> ExitCode {
    let arguments = Arguments::parse();
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,elara=info,elara_core=info"),
    )
    .format_timestamp_millis()
    .init();
    let result = run(arguments);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: Arguments) -> Result<()> {
    if arguments.print_default_config {
        print!("{}", config::DEFAULT);
        return Ok(());
    }
    let selection = config::FileSelection::resolve(arguments.config)?;
    let settings = selection.load()?.unwrap_or_else(config::Settings::defaults);
    if arguments.check_config {
        println!("Configuration is valid: {}", selection.path.display());
        return Ok(());
    }
    log::info!(
        "Starting Elara pid={} executable={} config={} layout={:?} move_modifier={:?} resize_modifier={:?}",
        std::process::id(),
        std::env::current_exe()?.display(),
        selection.path.display(),
        settings.layout.selected,
        settings.pointer.move_modifier,
        settings.pointer.resize_modifier
    );
    let socket = socket_path(arguments.socket)?;
    let configuration = config::Startup {
        selection,
        settings,
    };
    let control = control::Startup::bind(arguments.control_socket)?;
    let options = startup::SessionOptions {
        socket,
        input_method: arguments.input_method,
        shell: arguments.shell,
        xwayland: arguments.xwayland,
        configuration,
        control,
    };
    match (arguments.drm_device, arguments.connector) {
        (Some(device), Some(connector)) => direct::run(options, device, connector),
        (None, None) => session::run(options),
        _ => unreachable!("clap requires the DRM device and connector together"),
    }
}

fn socket_path(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    let directory = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?;
    Ok(PathBuf::from(directory).join("elara-0"))
}
