use std::path::PathBuf;

pub(crate) fn state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(".local/state"))
        })
}

pub(crate) fn enable_window_sessions(
    server: &mut afar_core::wayland::WaylandServer,
    backend: &str,
) {
    if let Some(state) = state_dir()
        && let Err(error) = server.enable_session_management(&state.join("afar").join(backend))
    {
        log::warn!("Application window sessions unavailable: {error}");
    }
}

pub(crate) enum SocketSelection {
    Explicit(PathBuf),
    Automatic {
        directory: PathBuf,
        prefix: &'static str,
    },
}

impl SocketSelection {
    pub(crate) fn bind(
        self,
        server: afar_core::wayland::WaylandServer,
    ) -> crate::Result<(afar_core::wayland::WaylandSource, PathBuf)> {
        match self {
            Self::Explicit(path) => {
                let source =
                    afar_core::wayland::WaylandSource::bind_absolute(server, path.clone())?;
                Ok((source, path))
            }
            Self::Automatic { directory, prefix } => {
                Ok(afar_core::wayland::WaylandSource::bind_auto(
                    server, &directory, prefix,
                )?)
            }
        }
    }
}

pub(crate) struct SessionOptions {
    pub socket: SocketSelection,
    pub xwayland: bool,
    pub configuration: crate::config::Startup,
    pub control: crate::control::Startup,
}
