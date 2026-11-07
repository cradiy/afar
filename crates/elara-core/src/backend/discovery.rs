use std::{fmt, io, os::fd::AsFd};

use smithay::{
    backend::drm::{CreateDrmNodeError, DrmNode, NodeType},
    reexports::drm::{
        self,
        control::{self, Device as _, connector, crtc, encoder},
    },
    utils::DeviceFd,
};

#[derive(Debug)]
pub enum DrmOutputError {
    Node(CreateDrmNodeError),
    UnsupportedNode(NodeType),
    Resources(io::Error),
    Connector(connector::Handle, io::Error),
    Encoder(encoder::Handle, io::Error),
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
        }
    }
}

impl std::error::Error for DrmOutputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Node(error) => Some(error),
            Self::Resources(error) | Self::Connector(_, error) | Self::Encoder(_, error) => {
                Some(error)
            }
            Self::UnsupportedNode(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmConnector {
    pub handle: connector::Handle,
    pub name: String,
    pub state: connector::State,
    pub physical_size: Option<(u32, u32)>,
    pub subpixel: connector::SubPixel,
    pub modes: Vec<control::Mode>,
    pub possible_crtcs: Vec<crtc::Handle>,
    pub current_crtc: Option<crtc::Handle>,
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

/// Cached kernel output metadata for one open primary device. No forced probe,
/// CRTC reservation or modeset is performed. A failed refresh keeps the previous
/// complete snapshot; callers receive the error instead of removal events.
#[derive(Debug)]
pub struct DrmOutputDevice {
    device: QueryDevice,
    node: DrmNode,
    connectors: Vec<DrmConnector>,
}

impl DrmOutputDevice {
    pub fn new(device: DeviceFd) -> Result<Self, DrmOutputError> {
        let node = DrmNode::from_file(&device).map_err(DrmOutputError::Node)?;
        if node.ty() != NodeType::Primary {
            return Err(DrmOutputError::UnsupportedNode(node.ty()));
        }
        let device = QueryDevice(device);
        let connectors = scan(&device)?;
        Ok(Self {
            device,
            node,
            connectors,
        })
    }

    pub fn node(&self) -> DrmNode {
        self.node
    }

    pub fn connectors(&self) -> &[DrmConnector] {
        &self.connectors
    }

    pub fn refresh(&mut self) -> Result<Vec<DrmConnectorChange>, DrmOutputError> {
        let scanned = scan(&self.device)?;
        Ok(replace(&mut self.connectors, scanned))
    }
}

fn scan(device: &QueryDevice) -> Result<Vec<DrmConnector>, DrmOutputError> {
    let resources = device
        .resource_handles()
        .map_err(DrmOutputError::Resources)?;
    let mut scanned = Vec::with_capacity(resources.connectors().len());
    for handle in resources.connectors() {
        let info = device
            .get_connector(*handle, false)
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
        scanned.push(DrmConnector {
            handle: *handle,
            name: info.to_string(),
            state: info.state(),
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
