use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};

use rustix::fs::Dev;
use smithay::{
    backend::udev::{UdevBackend, UdevEvent},
    reexports::calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
};

use super::{DrmProbe, DrmProbeKind};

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
