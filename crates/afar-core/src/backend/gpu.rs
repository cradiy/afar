use std::{
    fmt, fs,
    path::{Path, PathBuf},
    str::FromStr,
};

use rustix::fs::Dev;
use serde::{Deserialize, Serialize};
use smithay::{
    backend::drm::{DrmNode, NodeType},
    reexports::udev,
};

/// Compositor GPU rendering and application offload policy.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuMode {
    /// Keep compositor rendering on the integrated/display GPU so a discrete GPU
    /// can sleep (RTD3), while allowing per-application PRIME offload.
    #[default]
    Hybrid,
    /// Keep compositor rendering on the integrated/display GPU and disable
    /// automatic PRIME offload for launched applications.
    Integrated,
    /// Render the compositor on the discrete GPU (publishing its render node as
    /// the Wayland DMA-BUF main device) and transfer frames to the display GPU
    /// when scanout lives on a different card.
    Discrete,
}

impl GpuMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Integrated => "integrated",
            Self::Discrete => "discrete",
        }
    }
}

impl fmt::Display for GpuMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GpuMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "hybrid" => Ok(Self::Hybrid),
            "integrated" => Ok(Self::Integrated),
            "discrete" => Ok(Self::Discrete),
            other => Err(format!(
                "invalid gpu mode {other:?}; expected hybrid, integrated, or discrete"
            )),
        }
    }
}

/// Hardware role inferred for a DRM device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuKind {
    Integrated,
    Discrete,
    Unknown,
}

impl GpuKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Integrated => "integrated",
            Self::Discrete => "discrete",
            Self::Unknown => "unknown",
        }
    }
}

/// Discovered primary DRM GPU node and its paired render node / PCI attributes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDeviceInfo {
    pub primary_node: PathBuf,
    pub render_node: Option<PathBuf>,
    pub kind: GpuKind,
    pub driver: Option<String>,
    pub pci_id: Option<String>,
    pub boot_vga: bool,
    pub connected_displays: usize,
}

/// Chosen render node for a direct-display session relative to the KMS display card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuRenderSelection {
    pub render_node: Option<PathBuf>,
    pub cross_gpu: bool,
}

/// Environment variables injected or cleared when overriding PRIME GPU offload.
pub const PRIME_OFFLOAD_ENV_KEYS: &[&str] = &[
    "__NV_PRIME_RENDER_OFFLOAD",
    "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
    "__GLX_VENDOR_LIBRARY_NAME",
    "__VK_LAYER_NV_optimus",
    "DRI_PRIME",
];

#[derive(Debug, Clone)]
struct RawGpuProbe {
    primary_node: PathBuf,
    render_node: Option<PathBuf>,
    driver: Option<String>,
    pci_id: Option<String>,
    pci_class: Option<u32>,
    boot_vga: bool,
    connected_displays: usize,
    has_internal_display: bool,
}

/// Inspects seat-visible primary DRM devices via udev/sysfs and classifies
/// integrated vs discrete GPUs without opening DRM master.
pub fn discover_gpu_devices(device_paths: &[(Dev, PathBuf)]) -> Vec<GpuDeviceInfo> {
    let probes: Vec<RawGpuProbe> = device_paths
        .iter()
        .map(|(dev_id, path)| probe_device(*dev_id, path))
        .collect();
    let mut devices = classify_probed_devices(&probes);
    devices.sort_by(|a, b| a.primary_node.cmp(&b.primary_node));
    devices
}

fn probe_device(dev_id: Dev, primary_path: &Path) -> RawGpuProbe {
    let render_node = DrmNode::from_dev_id(dev_id)
        .ok()
        .and_then(|node| node.dev_path_with_type(NodeType::Render));
    let Ok(udev_dev) = udev::Device::from_devnum(udev::DeviceType::Character, dev_id) else {
        return RawGpuProbe {
            primary_node: primary_path.to_path_buf(),
            render_node,
            driver: None,
            pci_id: None,
            pci_class: None,
            boot_vga: false,
            connected_displays: 0,
            has_internal_display: false,
        };
    };
    let syspath = udev_dev.syspath();
    let mut connected_displays = 0usize;
    let mut has_internal_display = false;
    if let Ok(entries) = fs::read_dir(syspath) {
        for entry in entries.flatten() {
            let path = entry.path();
            let connected = fs::read_to_string(path.join("status"))
                .is_ok_and(|value| value.trim() == "connected");
            if connected {
                connected_displays += 1;
                if let Some(name) = entry.file_name().to_str()
                    && is_internal_connector_sysfs_name(name)
                {
                    has_internal_display = true;
                }
            }
        }
    }
    let parent = udev_dev.parent();
    let driver = parent
        .as_ref()
        .and_then(|p| p.driver())
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .or_else(|| read_driver_from_sysfs(&syspath.join("device/driver")));
    let pci_id = parent
        .as_ref()
        .and_then(|p| p.property_value("PCI_SLOT_NAME"))
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .or_else(|| {
            parent
                .as_ref()
                .and_then(|p| p.sysname().to_str())
                .filter(|name| looks_like_pci_slot(name))
                .map(ToOwned::to_owned)
        });
    let device_dir = syspath.join("device");
    let boot_vga = fs::read_to_string(device_dir.join("boot_vga"))
        .is_ok_and(|value| value.trim() == "1");
    let pci_class = fs::read_to_string(device_dir.join("class"))
        .ok()
        .and_then(|value| parse_hex_u32(value.trim()));
    RawGpuProbe {
        primary_node: primary_path.to_path_buf(),
        render_node,
        driver,
        pci_id,
        pci_class,
        boot_vga,
        connected_displays,
        has_internal_display,
    }
}

fn read_driver_from_sysfs(driver_link: &Path) -> Option<String> {
    fs::read_link(driver_link)
        .ok()
        .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
}

fn looks_like_pci_slot(name: &str) -> bool {
    // Standard Linux PCI slot format: DDDD:BB:DD.F (e.g. 0000:01:00.0)
    let parts: Vec<&str> = name.split(':').collect();
    parts.len() == 3 && parts[2].contains('.')
}

fn parse_hex_u32(raw: &str) -> Option<u32> {
    let trimmed = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    u32::from_str_radix(trimmed, 16).ok()
}

fn is_internal_connector_sysfs_name(name: &str) -> bool {
    // sysfs entries look like "card1-eDP-1", "card0-LVDS-1", "card0-DSI-1"
    let Some((_, connector)) = name.split_once('-') else {
        return false;
    };
    connector.starts_with("eDP-")
        || connector.starts_with("LVDS-")
        || connector.starts_with("DSI-")
}

fn is_nvidia_driver(driver: Option<&str>) -> bool {
    matches!(driver, Some("nvidia" | "nvidia-drm" | "nouveau"))
}

fn is_virtual_driver(driver: Option<&str>) -> bool {
    matches!(
        driver,
        Some("vkms" | "virtio-pci" | "virtio_gpu" | "simpledrm" | "bochs-drm" | "qxl" | "vmwgfx")
    )
}

fn classify_probed_devices(probes: &[RawGpuProbe]) -> Vec<GpuDeviceInfo> {
    let has_any_boot_or_internal = probes
        .iter()
        .any(|p| !is_nvidia_driver(p.driver.as_deref()) && (p.boot_vga || p.has_internal_display));
    let multi_real_gpu = probes
        .iter()
        .filter(|p| !is_virtual_driver(p.driver.as_deref()))
        .count()
        > 1;

    probes
        .iter()
        .map(|probe| {
            let driver = probe.driver.as_deref();
            let pci_subclass = probe.pci_class.map(|class| class >> 8);
            let kind = if is_virtual_driver(driver) {
                GpuKind::Unknown
            } else if is_nvidia_driver(driver) || pci_subclass == Some(0x0302) {
                // NVIDIA GPUs and PCI 3D controllers (0x0302xx) are discrete.
                GpuKind::Discrete
            } else if probe.has_internal_display {
                GpuKind::Integrated
            } else if multi_real_gpu && has_any_boot_or_internal {
                if probe.boot_vga {
                    GpuKind::Integrated
                } else {
                    GpuKind::Discrete
                }
            } else if probe.boot_vga && matches!(driver, Some("i915" | "xe" | "amdgpu")) {
                GpuKind::Integrated
            } else {
                GpuKind::Unknown
            };
            GpuDeviceInfo {
                primary_node: probe.primary_node.clone(),
                render_node: probe.render_node.clone(),
                kind,
                driver: probe.driver.clone(),
                pci_id: probe.pci_id.clone(),
                boot_vga: probe.boot_vga,
                connected_displays: probe.connected_displays,
            }
        })
        .collect()
}

/// Returns `true` when `a` and `b` refer to the same physical DRM device
/// (for example `/dev/dri/card1` and `/dev/dri/renderD128` on an AMD iGPU).
///
/// Linux allocates primary (`card*`) and render (`renderD*`) minor numbers
/// independently in probe order, so comparing `minor() % 128` is invalid.
pub(crate) fn same_drm_device(a: DrmNode, b: DrmNode) -> bool {
    if a == b {
        return true;
    }
    if let (Some(Ok(ra)), Some(Ok(rb))) = (
        a.node_with_type(NodeType::Render),
        b.node_with_type(NodeType::Render),
    ) {
        return ra == rb;
    }
    if let (Some(Ok(pa)), Some(Ok(pb))) = (
        a.node_with_type(NodeType::Primary),
        b.node_with_type(NodeType::Primary),
    ) {
        return pa == pb;
    }
    false
}

/// Resolves which DRM render node the compositor should use for GLES rendering
/// and Wayland `zwp_linux_dmabuf_feedback_v1` `main_device`, relative to the
/// selected KMS display primary card.
pub fn select_render_device(
    mode: GpuMode,
    explicit_render: Option<&Path>,
    display_primary: &Path,
    devices: &[GpuDeviceInfo],
) -> GpuRenderSelection {
    let display_info = devices
        .iter()
        .find(|device| device.primary_node == display_primary);
    let display_render = display_info.and_then(|device| device.render_node.clone());

    if let Some(explicit) = explicit_render {
        if let Some(matched) = devices.iter().find(|device| {
            device.primary_node == explicit || device.render_node.as_deref() == Some(explicit)
        }) {
            let same_card = matched.primary_node == display_primary;
            return GpuRenderSelection {
                render_node: matched
                    .render_node
                    .clone()
                    .or_else(|| Some(explicit.to_path_buf())),
                cross_gpu: !same_card,
            };
        }
        // Unlisted explicit path: determine cross-GPU via DRM node identity if possible.
        let same_card = match (
            DrmNode::from_path(explicit),
            DrmNode::from_path(display_primary),
        ) {
            (Ok(render), Ok(display)) => same_drm_device(render, display),
            _ => explicit == display_primary || display_render.as_deref() == Some(explicit),
        };
        return GpuRenderSelection {
            render_node: Some(explicit.to_path_buf()),
            cross_gpu: !same_card,
        };
    }

    match mode {
        GpuMode::Hybrid | GpuMode::Integrated => {
            if display_info.is_some_and(|info| info.kind == GpuKind::Integrated) {
                return GpuRenderSelection {
                    render_node: display_render,
                    cross_gpu: false,
                };
            }
            if let Some(integrated) = devices
                .iter()
                .find(|device| device.kind == GpuKind::Integrated && device.render_node.is_some())
            {
                return GpuRenderSelection {
                    render_node: integrated.render_node.clone(),
                    cross_gpu: integrated.primary_node != display_primary,
                };
            }
            GpuRenderSelection {
                render_node: display_render,
                cross_gpu: false,
            }
        }
        GpuMode::Discrete => {
            if display_info.is_some_and(|info| info.kind == GpuKind::Discrete) {
                return GpuRenderSelection {
                    render_node: display_render,
                    cross_gpu: false,
                };
            }
            if let Some(discrete) = devices
                .iter()
                .find(|device| device.kind == GpuKind::Discrete && device.render_node.is_some())
            {
                return GpuRenderSelection {
                    render_node: discrete.render_node.clone(),
                    cross_gpu: discrete.primary_node != display_primary,
                };
            }
            GpuRenderSelection {
                render_node: display_render,
                cross_gpu: false,
            }
        }
    }
}

/// Builds PRIME render offload environment variables targeting the discrete GPU
/// discovered on a multi-GPU host, or returns an empty list on single-GPU systems.
pub fn prime_offload_env(devices: &[GpuDeviceInfo]) -> Vec<(String, String)> {
    if devices.len() <= 1 {
        return Vec::new();
    }
    let Some(discrete) = devices
        .iter()
        .find(|device| device.kind == GpuKind::Discrete)
    else {
        return Vec::new();
    };
    if is_nvidia_driver(discrete.driver.as_deref()) {
        vec![
            ("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into()),
            ("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into()),
            ("__VK_LAYER_NV_optimus".into(), "NVIDIA_only".into()),
        ]
    } else if let Some(pci_id) = &discrete.pci_id {
        let mesa_pci = format!("pci-{}", pci_id.replace([':', '.'], "_"));
        vec![("DRI_PRIME".into(), mesa_pci)]
    } else {
        vec![("DRI_PRIME".into(), "1".into())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(
        card: &str,
        render: &str,
        driver: &str,
        pci_id: &str,
        pci_class: u32,
        boot_vga: bool,
        connected_displays: usize,
        has_internal_display: bool,
    ) -> RawGpuProbe {
        RawGpuProbe {
            primary_node: PathBuf::from(card),
            render_node: Some(PathBuf::from(render)),
            driver: Some(driver.into()),
            pci_id: Some(pci_id.into()),
            pci_class: Some(pci_class),
            boot_vga,
            connected_displays,
            has_internal_display,
        }
    }

    #[test]
    fn classifies_amd_igpu_plus_nvidia_dgpu_and_selects_render_node_by_mode() {
        let probes = vec![
            probe(
                "/dev/dri/card0",
                "/dev/dri/renderD129",
                "nvidia",
                "0000:01:00.0",
                0x030000,
                false,
                0,
                false,
            ),
            probe(
                "/dev/dri/card1",
                "/dev/dri/renderD128",
                "amdgpu",
                "0000:c5:00.0",
                0x030000,
                true,
                1,
                true,
            ),
        ];
        let devices = classify_probed_devices(&probes);
        assert_eq!(devices[0].kind, GpuKind::Discrete);
        assert_eq!(devices[1].kind, GpuKind::Integrated);

        let display = Path::new("/dev/dri/card1");
        assert_eq!(
            select_render_device(GpuMode::Hybrid, None, display, &devices),
            GpuRenderSelection {
                render_node: Some(PathBuf::from("/dev/dri/renderD128")),
                cross_gpu: false,
            }
        );
        assert_eq!(
            select_render_device(GpuMode::Integrated, None, display, &devices),
            GpuRenderSelection {
                render_node: Some(PathBuf::from("/dev/dri/renderD128")),
                cross_gpu: false,
            }
        );
        assert_eq!(
            select_render_device(GpuMode::Discrete, None, display, &devices),
            GpuRenderSelection {
                render_node: Some(PathBuf::from("/dev/dri/renderD129")),
                cross_gpu: true,
            }
        );

        // Explicit render device override works with either renderD or card path.
        assert_eq!(
            select_render_device(
                GpuMode::Hybrid,
                Some(Path::new("/dev/dri/card0")),
                display,
                &devices,
            ),
            GpuRenderSelection {
                render_node: Some(PathBuf::from("/dev/dri/renderD129")),
                cross_gpu: true,
            }
        );
        // Selecting the display GPU's render node explicitly (even when primary
        // and render minor numbers do not share minor % 128) must stay single-GPU.
        assert_eq!(
            select_render_device(
                GpuMode::Hybrid,
                Some(Path::new("/dev/dri/renderD128")),
                display,
                &devices,
            ),
            GpuRenderSelection {
                render_node: Some(PathBuf::from("/dev/dri/renderD128")),
                cross_gpu: false,
            }
        );

        // NVIDIA PRIME offload environment variables.
        assert_eq!(
            prime_offload_env(&devices),
            vec![
                ("__NV_PRIME_RENDER_OFFLOAD".into(), "1".into()),
                ("__GLX_VENDOR_LIBRARY_NAME".into(), "nvidia".into()),
                ("__VK_LAYER_NV_optimus".into(), "NVIDIA_only".into()),
            ]
        );
    }

    #[test]
    fn classifies_intel_igpu_plus_amd_dgpu_and_generates_mesa_dri_prime_env() {
        let probes = vec![
            probe(
                "/dev/dri/card0",
                "/dev/dri/renderD128",
                "i915",
                "0000:00:02.0",
                0x030000,
                true,
                1,
                true,
            ),
            probe(
                "/dev/dri/card1",
                "/dev/dri/renderD129",
                "amdgpu",
                "0000:03:00.0",
                0x030000,
                false,
                0,
                false,
            ),
        ];
        let devices = classify_probed_devices(&probes);
        assert_eq!(devices[0].kind, GpuKind::Integrated);
        assert_eq!(devices[1].kind, GpuKind::Discrete);
        assert_eq!(
            prime_offload_env(&devices),
            vec![("DRI_PRIME".into(), "pci-0000_03_00_0".into())]
        );
    }

    #[test]
    fn single_gpu_degrades_cleanly_without_cross_gpu_or_prime_env() {
        let probes = vec![probe(
            "/dev/dri/card0",
            "/dev/dri/renderD128",
            "amdgpu",
            "0000:00:02.0",
            0x030000,
            true,
            1,
            true,
        )];
        let devices = classify_probed_devices(&probes);
        let display = Path::new("/dev/dri/card0");
        for mode in [GpuMode::Hybrid, GpuMode::Integrated, GpuMode::Discrete] {
            assert_eq!(
                select_render_device(mode, None, display, &devices),
                GpuRenderSelection {
                    render_node: Some(PathBuf::from("/dev/dri/renderD128")),
                    cross_gpu: false,
                }
            );
        }
        assert!(prime_offload_env(&devices).is_empty());
    }

    #[test]
    fn mux_switched_nvidia_stays_discrete_without_cross_gpu_overhead() {
        let probes = vec![probe(
            "/dev/dri/card0",
            "/dev/dri/renderD129",
            "nvidia-drm",
            "0000:01:00.0",
            0x030000,
            true,
            1,
            true,
        )];
        let devices = classify_probed_devices(&probes);
        assert_eq!(devices[0].kind, GpuKind::Discrete);
        assert_eq!(
            select_render_device(GpuMode::Discrete, None, Path::new("/dev/dri/card0"), &devices),
            GpuRenderSelection {
                render_node: Some(PathBuf::from("/dev/dri/renderD129")),
                cross_gpu: false,
            }
        );
    }

    #[test]
    fn same_drm_device_uses_drm_node_pairing_instead_of_minor_modulo() {
        // When real DRM nodes are visible in sysfs, verify each card matches
        // its own sysfs-paired render node and not another card's render node
        // (catches swapped card1/renderD128 vs card0/renderD129 numbering).
        let mut pairs = Vec::new();
        if let Ok(entries) = fs::read_dir("/dev/dri") {
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(primary) = DrmNode::from_path(&path) else {
                    continue;
                };
                if primary.ty() != NodeType::Primary {
                    continue;
                }
                assert!(same_drm_device(primary, primary));
                if let Some(Ok(render)) = primary.node_with_type(NodeType::Render) {
                    assert!(same_drm_device(render, render));
                    assert!(
                        same_drm_device(primary, render),
                        "expected {primary:?} and its paired {render:?} to match"
                    );
                    assert!(
                        same_drm_device(render, primary),
                        "expected {render:?} and its paired {primary:?} to match"
                    );
                    // Also verify unlisted explicit render path selection matches sysfs pairing.
                    let selection = select_render_device(
                        GpuMode::Hybrid,
                        render.dev_path().as_deref(),
                        &path,
                        &[],
                    );
                    assert!(
                        !selection.cross_gpu,
                        "expected paired render node for {} not to trigger cross_gpu",
                        path.display()
                    );
                    pairs.push((path, primary, render));
                }
            }
        }
        for (i, (path_a, primary_a, render_a)) in pairs.iter().enumerate() {
            for (j, (_, primary_b, render_b)) in pairs.iter().enumerate() {
                if i != j {
                    assert!(
                        !same_drm_device(*primary_a, *primary_b),
                        "expected {primary_a:?} and {primary_b:?} to differ"
                    );
                    assert!(
                        !same_drm_device(*primary_a, *render_b),
                        "expected {primary_a:?} and unrelated {render_b:?} to differ"
                    );
                    assert!(
                        !same_drm_device(*render_a, *render_b),
                        "expected {render_a:?} and {render_b:?} to differ"
                    );
                    let selection = select_render_device(
                        GpuMode::Hybrid,
                        render_b.dev_path().as_deref(),
                        path_a,
                        &[],
                    );
                    assert!(
                        selection.cross_gpu,
                        "expected unrelated render node for {} to trigger cross_gpu",
                        path_a.display()
                    );
                }
            }
        }
    }
}
