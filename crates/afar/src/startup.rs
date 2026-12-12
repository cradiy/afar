use std::path::PathBuf;

use afar_core::backend::{
    GpuDeviceInfo, GpuMode, prime_offload_env, select_render_device,
};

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

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct GpuOverride {
    pub mode: Option<GpuMode>,
    pub render_device: Option<PathBuf>,
}

impl GpuOverride {
    pub(crate) fn effective(&self, config: &crate::config::GpuConfig) -> crate::config::GpuConfig {
        crate::config::GpuConfig {
            mode: self.mode.unwrap_or(config.mode),
            render_device: self
                .render_device
                .clone()
                .or_else(|| config.render_device.clone()),
            offload: config.offload.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GpuSessionState {
    pub active_mode: GpuMode,
    pub active_render_device: Option<PathBuf>,
    pub display_device: Option<PathBuf>,
    pub cross_gpu: bool,
    pub devices: Vec<GpuDeviceInfo>,
    pub cli_override: GpuOverride,
}

impl GpuSessionState {
    pub(crate) fn new(configured: &crate::config::GpuConfig, cli_override: GpuOverride) -> Self {
        let effective = cli_override.effective(configured);
        Self {
            active_mode: effective.mode,
            active_render_device: None,
            display_device: None,
            cross_gpu: false,
            devices: Vec::new(),
            cli_override,
        }
    }

    pub(crate) fn effective_config(
        &self,
        configured: &crate::config::GpuConfig,
    ) -> crate::config::GpuConfig {
        self.cli_override.effective(configured)
    }

    pub(crate) fn clear_cli_override(&mut self) {
        self.cli_override = GpuOverride::default();
    }

    pub(crate) fn restart_required(&self, configured: &crate::config::GpuConfig) -> bool {
        let Some(display_primary) = self.display_device.as_deref() else {
            return false;
        };
        let effective = self.effective_config(configured);
        let desired = select_render_device(
            effective.mode,
            effective.render_device.as_deref(),
            display_primary,
            &self.devices,
        );
        desired.cross_gpu != self.cross_gpu || desired.render_node != self.active_render_device
    }

    pub(crate) fn launch_policy(
        &self,
        configured: &crate::config::GpuConfig,
    ) -> crate::launch::GpuLaunchPolicy {
        let effective = self.effective_config(configured);
        crate::launch::GpuLaunchPolicy {
            mode: effective.mode,
            offload: effective.offload,
            discrete_env: prime_offload_env(&self.devices),
        }
    }

    pub(crate) fn sync_after_config_change(&mut self, configured: &crate::config::GpuConfig) {
        if !self.restart_required(configured) {
            self.active_mode = self.effective_config(configured).mode;
        }
    }
}

pub(crate) struct SessionOptions {
    pub socket: SocketSelection,
    pub xwayland: bool,
    pub configuration: crate::config::Startup,
    pub control: crate::control::Startup,
    pub gpu_override: GpuOverride,
}
