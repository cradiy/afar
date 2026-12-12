use std::{io, path::PathBuf, process::ExitCode};

use clap::{Parser, ValueEnum};

mod autostart;
mod commands;
mod config;
mod control;
mod cursor;
mod direct;
mod global_shortcuts;
mod launch;
mod logging;
mod policy;
mod portal;
mod screenshot;
mod session;
mod startup;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, ValueEnum)]
enum GpuModeArg {
    Hybrid,
    Integrated,
    Discrete,
}

impl From<GpuModeArg> for afar_core::backend::GpuMode {
    fn from(value: GpuModeArg) -> Self {
        match value {
            GpuModeArg::Hybrid => Self::Hybrid,
            GpuModeArg::Integrated => Self::Integrated,
            GpuModeArg::Discrete => Self::Discrete,
        }
    }
}

#[derive(Parser)]
#[command(
    version,
    about = "Run an Afar Wayland session",
    after_help = "Default bindings: Super+Q closes, Super+H/J/K/L or arrows focus, Super+F toggles full column width, Super+Shift+F toggles fullscreen, Super+M toggles maximization, Super+V toggles floating override.\nSuper+left drag moves; Super+right drag resizes.\nUse --print-default-config to inspect the built-in KDL configuration.\nStandalone: Ctrl+Alt+F1..F12 switches virtual terminal."
)]
struct Arguments {
    /// KDL configuration file (defaults to $XDG_CONFIG_HOME/afar/config.kdl)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Disable automatic configuration reloads from filesystem changes
    #[arg(long)]
    no_config_watch: bool,

    /// Validate configuration and exit without starting a display session
    #[arg(long, conflicts_with = "print_default_config")]
    check_config: bool,

    /// Print the built-in KDL configuration and exit
    #[arg(long)]
    print_default_config: bool,

    /// Override automatic DRM device selection and start a standalone session
    #[arg(long)]
    drm_device: Option<PathBuf>,

    /// Override GPU rendering/offload mode (hybrid, integrated, or discrete)
    #[arg(long, value_enum)]
    gpu_mode: Option<GpuModeArg>,

    /// Override the primary DRM render device path (e.g. /dev/dri/renderD129)
    #[arg(long)]
    render_device: Option<PathBuf>,

    /// Restrict DRM outputs to these connectors in left-to-right order
    #[arg(long, requires = "drm_device")]
    connector: Vec<String>,

    /// Absolute path of the Wayland listening socket
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Absolute automation socket path (otherwise created under XDG_RUNTIME_DIR)
    #[arg(long)]
    control_socket: Option<PathBuf>,

    /// Start an authenticated local XWayland server for X11 applications
    #[arg(long)]
    xwayland: bool,
}

fn main() -> ExitCode {
    let arguments = Arguments::parse();
    let log_dir = (!arguments.check_config && !arguments.print_default_config)
        .then(logging::default_log_dir)
        .flatten();
    let log_file = logging::init(log_dir);
    let result = run(arguments, log_file.as_deref());
    let code = match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    };
    log::logger().flush();
    code
}

fn run(arguments: Arguments, log_file: Option<&std::path::Path>) -> Result<()> {
    if arguments.print_default_config {
        print!("{}", config::DEFAULT);
        return Ok(());
    }
    let mut selection = config::FileSelection::resolve(arguments.config)?;
    selection.watch = !arguments.no_config_watch;
    let settings = selection.load()?.unwrap_or_else(config::Settings::defaults);
    if arguments.check_config {
        println!("Configuration is valid: {}", selection.path.display());
        return Ok(());
    }
    log::info!(
        "Starting Afar pid={} executable={} config={} log_file={} layout={:?} move_modifier={:?} resize_modifier={:?}",
        std::process::id(),
        std::env::current_exe()?.display(),
        selection.path.display(),
        log_file.map_or_else(|| "disabled".to_owned(), |path| path.display().to_string()),
        settings.layout.selected,
        settings.pointer.move_modifier,
        settings.pointer.resize_modifier
    );
    if let Some(render_device) = &arguments.render_device
        && !render_device.is_absolute()
    {
        return Err(io::Error::other("--render-device requires an absolute path").into());
    }
    let socket = socket_path(arguments.socket)?;
    let configuration = config::Startup {
        selection,
        settings,
    };
    let control = control::Startup::bind(arguments.control_socket)?;
    let options = startup::SessionOptions {
        socket,
        xwayland: arguments.xwayland,
        configuration,
        control,
        gpu_override: startup::GpuOverride {
            mode: arguments.gpu_mode.map(Into::into),
            render_device: arguments.render_device,
        },
    };
    let has_wayland_host = ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if arguments.drm_device.is_some() || !has_wayland_host {
        direct::run(options, arguments.drm_device, arguments.connector)
    } else {
        session::run(options)
    }
}

fn socket_path(explicit: Option<PathBuf>) -> Result<startup::SocketSelection> {
    if let Some(path) = explicit {
        return Ok(startup::SocketSelection::Explicit(path));
    }
    let directory = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?;
    Ok(startup::SocketSelection::Automatic {
        directory: PathBuf::from(directory),
        prefix: "afar",
    })
}
