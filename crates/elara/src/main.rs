use std::{io, path::PathBuf, process::ExitCode};

use clap::Parser;

mod commands;
mod cursor;
mod direct;
mod policy;
mod services;
mod session;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(
    version,
    about = "Run an Elara Wayland session",
    after_help = "Window shortcuts:\n  Alt+Tab         Switch windows in recent-use order; release Alt to confirm\n  Alt+Shift+Tab   Switch backwards; Escape cancels while Alt is held\n  Alt+F7          Move a native window with arrows or H/J/K/L; restores maximization\n  Alt+F8          Resize a native floating window with arrows or H/J/K/L\n  Enter / click   Confirm keyboard move/resize; Escape cancels\n  Ctrl / Shift    Fine / fast keyboard move/resize steps\n  Alt+F6          Focus next window\n  Alt+Shift+F6    Focus previous window\n  Alt+H/J/K/L    Focus the window to the left/down/up/right\n  Alt+F4          Request window close\n  Alt+F9          Minimize the native window\n  Alt+F10         Toggle maximization\n  Alt+F11         Toggle fullscreen\n  Alt+Shift+F10   Restore floating mode\n  Alt+Shift+Arrow Move the floating window by 32 logical pixels\n  Alt+Ctrl+Arrow  Resize the floating window by 32 logical pixels\n  Alt+Shift+F12   Toggle the focused surface's shortcut inhibitor\n  Alt+Left drag  Move a native window; drag maximized windows to restore\n  Alt+Right drag Resize the native floating window from the nearest corner\n  Escape         Cancel a window move, resize or data drag\n\nStandalone session:\n  Ctrl+Alt+F1..F12 Switch virtual terminal"
)]
struct Arguments {
    /// Primary DRM device for a standalone session
    #[arg(long, requires = "connector")]
    drm_device: Option<PathBuf>,

    /// DRM connector name for the standalone session
    #[arg(long, requires = "drm_device")]
    connector: Option<String>,

    /// Absolute path of the Wayland listening socket
    #[arg(long)]
    socket: Option<PathBuf>,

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
    let result = socket_path(arguments.socket).and_then(|socket| {
        match (arguments.drm_device, arguments.connector) {
            (Some(device), Some(connector)) => direct::run(
                socket,
                arguments.input_method,
                arguments.shell,
                arguments.xwayland,
                device,
                connector,
            ),
            (None, None) => session::run(
                socket,
                arguments.input_method,
                arguments.shell,
                arguments.xwayland,
            ),
            _ => unreachable!("clap requires the DRM device and connector together"),
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("elara: {error}");
            ExitCode::FAILURE
        }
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
