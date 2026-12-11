use std::{fmt, io, os::fd::AsFd};

use smithay::{
    backend::drm::{CreateDrmNodeError, DrmNode, NodeType},
    reexports::drm::{
        self,
        control::{self, Device as _, connector, crtc, encoder},
    },
    utils::DeviceFd,
};

mod planning;
mod source;
pub use planning::{
    CrtcAssignment, CrtcPlan, CrtcPlanError, CrtcUnavailable, CrtcUnavailableReason,
};
pub use source::{DrmOutputEvent, DrmOutputSource, DrmProbe, DrmProbeKind};

#[derive(Debug)]
pub enum DrmOutputError {
    Node(CreateDrmNodeError),
    UnsupportedNode(NodeType),
    Resources(io::Error),
    Connector(connector::Handle, io::Error),
    Encoder(encoder::Handle, io::Error),
    Worker(io::Error),
    WorkerStopped,
}

impl fmt::Display for DrmOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(error) => write!(f, "invalid output device: {error}"),
            Self::UnsupportedNode(node) => write!(
                f,
                "output discovery requires a primary DRM node, got {node:?}"
            ),
            Self::Resources(error) => write!(f, "failed to query DRM resources: {error}"),
            Self::Connector(handle, error) => write!(f, "failed to query DRM {handle:?}: {error}"),
            Self::Encoder(handle, error) => write!(f, "failed to query DRM {handle:?}: {error}"),
            Self::Worker(error) => write!(f, "failed to start DRM output worker: {error}"),
            Self::WorkerStopped => f.write_str("DRM output worker stopped unexpectedly"),
        }
    }
}

impl std::error::Error for DrmOutputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Node(error) => Some(error),
            Self::Resources(error)
            | Self::Connector(_, error)
            | Self::Encoder(_, error)
            | Self::Worker(error) => Some(error),
            Self::UnsupportedNode(_) | Self::WorkerStopped => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmConnector {
    pub handle: connector::Handle,
    pub name: String,
    pub interface: connector::Interface,
    pub state: connector::State,
    pub non_desktop: bool,
    pub physical_size: Option<(u32, u32)>,
    pub subpixel: connector::SubPixel,
    pub modes: Vec<control::Mode>,
    pub possible_crtcs: Vec<crtc::Handle>,
    pub current_crtc: Option<crtc::Handle>,
}

impl DrmConnector {
    /// Returns true for built-in laptop or tablet display panels (eDP, LVDS, DSI).
    pub fn is_internal(&self) -> bool {
        matches!(
            self.interface,
            connector::Interface::EmbeddedDisplayPort
                | connector::Interface::LVDS
                | connector::Interface::DSI
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrmConnectorChange {
    Added(DrmConnector),
    Changed(DrmConnector),
    Removed(connector::Handle),
}

// Unlike DrmDeviceFd, constructing this query handle never tries SET_MASTER.
#[derive(Debug)]
struct QueryDevice(DeviceFd);

impl AsFd for QueryDevice {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for QueryDevice {}
impl control::Device for QueryDevice {}

/// Last complete scan accepted by the owner event loop. A failed scan leaves
/// these outputs unchanged; workers never mutate this snapshot.
#[derive(Debug, Clone)]
pub struct DrmOutputSnapshot {
    probe: DrmProbe,
    connectors: Vec<DrmConnector>,
}

impl DrmOutputSnapshot {
    pub fn node(&self) -> DrmNode {
        self.probe.node()
    }

    pub fn probe(&self) -> &DrmProbe {
        &self.probe
    }

    pub fn connectors(&self) -> &[DrmConnector] {
        &self.connectors
    }
}

fn scan(device: &QueryDevice, kind: DrmProbeKind) -> Result<Vec<DrmConnector>, DrmOutputError> {
    let resources = device
        .resource_handles()
        .map_err(DrmOutputError::Resources)?;
    let mut scanned = Vec::with_capacity(resources.connectors().len());
    for handle in resources.connectors() {
        let info = device
            .get_connector(*handle, kind == DrmProbeKind::Refresh)
            .map_err(|error| DrmOutputError::Connector(*handle, error))?;
        let mut possible_crtcs = Vec::new();
        for encoder in info.encoders() {
            let encoder = device
                .get_encoder(*encoder)
                .map_err(|error| DrmOutputError::Encoder(*encoder, error))?;
            possible_crtcs.extend(resources.filter_crtcs(encoder.possible_crtcs()));
        }
        possible_crtcs.sort_unstable_by_key(|handle| u32::from(*handle));
        possible_crtcs.dedup();
        let current_crtc = info
            .current_encoder()
            .map(|encoder| {
                device
                    .get_encoder(encoder)
                    .map(|info| info.crtc())
                    .map_err(|error| DrmOutputError::Encoder(encoder, error))
            })
            .transpose()?
            .flatten();
        let non_desktop = connector_non_desktop(device, *handle);
        scanned.push(DrmConnector {
            handle: *handle,
            name: info.to_string(),
            interface: info.interface(),
            state: info.state(),
            non_desktop,
            physical_size: info.size(),
            subpixel: info.subpixel(),
            modes: info.modes().to_vec(),
            possible_crtcs,
            current_crtc,
        });
    }
    scanned.sort_unstable_by_key(|connector| u32::from(connector.handle));
    Ok(scanned)
}

fn connector_non_desktop(device: &QueryDevice, handle: connector::Handle) -> bool {
    let Ok(props) = device.get_properties(handle) else {
        return false;
    };
    props.into_iter().any(|(prop, value)| {
        value != 0
            && device
                .get_property(prop)
                .ok()
                .is_some_and(|info| info.name().to_str() == Ok("non-desktop"))
    })
}

fn replace(
    previous: &mut Vec<DrmConnector>,
    scanned: Vec<DrmConnector>,
) -> Vec<DrmConnectorChange> {
    let find = |connectors: &[DrmConnector], handle| {
        connectors.binary_search_by_key(&u32::from(handle), |connector| u32::from(connector.handle))
    };
    let mut changes = Vec::new();
    // Retire disappeared connectors before admitting new ones that may use the
    // same CRTC. A present-but-disconnected connector is a metadata change.
    for connector in previous.iter() {
        if find(&scanned, connector.handle).is_err() {
            changes.push(DrmConnectorChange::Removed(connector.handle));
        }
    }
    for connector in &scanned {
        match find(previous, connector.handle) {
            Err(_) => changes.push(DrmConnectorChange::Added(connector.clone())),
            Ok(index) if previous[index] != *connector => {
                changes.push(DrmConnectorChange::Changed(connector.clone()));
            }
            Ok(_) => (),
        }
    }
    *previous = scanned;
    changes
}

#[cfg(test)]
mod tests;
