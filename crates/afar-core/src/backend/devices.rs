use std::{
    collections::HashMap,
    fmt, fs, io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
};

use rustix::fs::Dev;
use smithay::{
    backend::{
        drm::{DrmNode, NodeType},
        udev::{UdevBackend, UdevEvent},
    },
    reexports::calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
    utils::DeviceFd,
};

use super::{
    DirectDeviceError, DirectDeviceSource, DrmOutputError, DrmOutputSource, DrmProbe, DrmProbeKind,
    SeatError, SeatSession,
};

#[derive(Debug)]
pub enum DrmDeviceOpenError {
    AlreadyOpen(Dev),
    Seat(SeatError),
    Probe(DrmOutputError),
    UnexpectedDevice { expected: Dev, actual: DrmNode },
    Graphics(DirectDeviceError),
}

impl fmt::Display for DrmDeviceOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyOpen(device) => {
                write!(f, "DRM device {device} already has a current instance")
            }
            Self::Seat(error) => error.fmt(f),
            Self::Probe(error) => error.fmt(f),
            Self::UnexpectedDevice { expected, actual } => write!(
                f,
                "seat returned DRM device {actual:?} instead of device {expected}"
            ),
            Self::Graphics(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DrmDeviceOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Seat(error) => Some(error),
            Self::Probe(error) => Some(error),
            Self::Graphics(error) => Some(error),
            Self::AlreadyOpen(_) | Self::UnexpectedDevice { .. } => None,
        }
    }
}

#[derive(Debug)]
pub enum DrmDeviceEvent {
    Added { device_id: Dev, path: PathBuf },
    Changed { device_id: Dev, path: PathBuf },
    Removed { device_id: Dev },
}

/// Current probe instances, independent of reusable kernel device numbers.
/// Retire a probe only if it is still current; a late callback from a replaced
/// worker must not tear down a newly attached device.
#[derive(Debug, Default)]
pub struct DrmDeviceProbes {
    probes: HashMap<Dev, DrmProbe>,
}

impl DrmDeviceProbes {
    /// Open a device from the seat-filtered initial list or Added event. Verify
    /// its identity before acquiring master; a path can change during hotplug.
    /// Register both returned sources, and retire this probe if registration
    /// fails. Keep SeatSource alive until the worker and GPU leases retire.
    pub fn open_device(
        &mut self,
        seat: &mut SeatSession,
        device_id: Dev,
        path: &Path,
    ) -> Result<(DrmProbe, DrmOutputSource, DirectDeviceSource), DrmDeviceOpenError> {
        self.open_device_with_renderer(seat, device_id, path, None)
    }

    /// Open a KMS display device, optionally pairing it with a separate DRM
    /// render node (`render_path`, e.g. `/dev/dri/renderD129` on a discrete GPU).
    /// Render nodes are opened directly without acquiring DRM master on the
    /// secondary card.
    pub fn open_device_with_renderer(
        &mut self,
        seat: &mut SeatSession,
        device_id: Dev,
        path: &Path,
        render_path: Option<&Path>,
    ) -> Result<(DrmProbe, DrmOutputSource, DirectDeviceSource), DrmDeviceOpenError> {
        if self.probes.contains_key(&device_id) {
            return Err(DrmDeviceOpenError::AlreadyOpen(device_id));
        }
        let fd = seat.open_device(path).map_err(DrmDeviceOpenError::Seat)?;
        let (probe, discovery) =
            DrmOutputSource::new(fd.clone()).map_err(DrmDeviceOpenError::Probe)?;
        if probe.node().dev_id() != device_id {
            return Err(DrmDeviceOpenError::UnexpectedDevice {
                expected: device_id,
                actual: probe.node(),
            });
        }
        let render_fd = match render_path {
            Some(render_path) => open_render_device_fd(seat, render_path, probe.node()),
            None => None,
        };
        let graphics = DirectDeviceSource::new_with_render_node(fd, probe.clone(), render_fd)
            .map_err(DrmDeviceOpenError::Graphics)?;
        self.track(probe.clone());
        Ok((probe, discovery, graphics))
    }

    pub fn track(&mut self, probe: DrmProbe) {
        if self.is_current(&probe) {
            return;
        }
        if let Some(old) = self.probes.insert(probe.node().dev_id(), probe) {
            old.stop();
        }
    }

    pub fn is_current(&self, probe: &DrmProbe) -> bool {
        self.probes.get(&probe.node().dev_id()) == Some(probe)
    }

    pub fn retire(&mut self, probe: &DrmProbe) -> bool {
        if !self.is_current(probe) {
            return false;
        }
        self.stop_device(probe.node().dev_id());
        true
    }

    /// Cancel all queries on seat suspension or backend shutdown. The device
    /// monitor stays active; the owner must reopen seat FDs and track new probes
    /// after resuming.
    pub fn stop_all(&mut self) {
        for (_, probe) in self.probes.drain() {
            probe.stop();
        }
    }

    fn stop_device(&mut self, device_id: Dev) {
        if let Some(probe) = self.probes.remove(&device_id) {
            probe.stop();
        }
    }

    fn route(&mut self, event: &DrmDeviceEvent) {
        match event {
            DrmDeviceEvent::Added { device_id, .. } | DrmDeviceEvent::Removed { device_id } => {
                self.stop_device(*device_id);
            }
            DrmDeviceEvent::Changed { device_id, .. } => {
                if let Some(probe) = self.probes.get(device_id) {
                    probe.request(DrmProbeKind::Refresh);
                }
            }
        }
    }
}

impl Drop for DrmDeviceProbes {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn open_render_device_fd(
    seat: &mut SeatSession,
    render_path: &Path,
    display_node: DrmNode,
) -> Option<DeviceFd> {
    let target = match DrmNode::from_path(render_path) {
        Ok(node) => {
            if node.major() == display_node.major()
                && node.minor() % 128 == display_node.minor() % 128
            {
                return None;
            }
            node.dev_path_with_type(NodeType::Render)
                .unwrap_or_else(|| render_path.to_path_buf())
        }
        Err(_) => render_path.to_path_buf(),
    };
    match fs::OpenOptions::new().read(true).write(true).open(&target) {
        Ok(file) => Some(DeviceFd::from(OwnedFd::from(file))),
        Err(open_err) => {
            log::warn!(
                "Cannot open render node {} directly ({open_err}); trying seat device",
                target.display()
            );
            match seat.open_device(render_path) {
                Ok(fd) => Some(fd),
                Err(seat_err) => {
                    log::warn!(
                        "Cannot open render device {} ({seat_err}); falling back to display GPU",
                        render_path.display()
                    );
                    None
                }
            }
        }
    }
}

/// Seat-filtered udev events with probe cancellation applied before delivery.
/// The owner opens devices through SeatSession and registers their output
/// sources. This monitor never acquires a seat, DRM master or a display mode.
#[derive(Debug)]
pub struct DrmDeviceSource {
    udev: UdevBackend,
    probes: DrmDeviceProbes,
}

impl DrmDeviceSource {
    pub fn new(seat: &str) -> io::Result<Self> {
        Ok(Self {
            udev: UdevBackend::new(seat)?,
            probes: DrmDeviceProbes::default(),
        })
    }

    pub fn device_list(&self) -> impl Iterator<Item = (Dev, &Path)> {
        self.udev.device_list()
    }

    pub fn probes(&self) -> &DrmDeviceProbes {
        &self.probes
    }

    pub fn probes_mut(&mut self) -> &mut DrmDeviceProbes {
        &mut self.probes
    }
}

impl EventSource for DrmDeviceSource {
    type Event = DrmDeviceEvent;
    type Metadata = DrmDeviceProbes;
    type Ret = ();
    type Error = io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, io::Error>
    where
        F: FnMut(DrmDeviceEvent, &mut DrmDeviceProbes),
    {
        self.udev
            .process_events(readiness, token, |event, devices| {
                let event = match event {
                    UdevEvent::Added { device_id, path } => {
                        DrmDeviceEvent::Added { device_id, path }
                    }
                    UdevEvent::Changed { device_id } => DrmDeviceEvent::Changed {
                        device_id,
                        path: devices[&device_id].clone(),
                    },
                    UdevEvent::Removed { device_id } => DrmDeviceEvent::Removed { device_id },
                };
                self.probes.route(&event);
                callback(event, &mut self.probes);
            })
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.udev.register(poll, factory)
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.udev.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.udev.unregister(poll)
    }
}

#[cfg(test)]
mod tests;
