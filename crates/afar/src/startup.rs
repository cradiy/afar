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

pub(crate) struct SessionOptions {
    pub socket: PathBuf,
    pub xwayland: bool,
    pub configuration: crate::config::Startup,
    pub control: crate::control::Startup,
}
