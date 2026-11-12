use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::drm::control::{Device as _, syncobj::Handle},
    utils::DeviceFd,
};
use std::os::fd::{AsRawFd, OwnedFd};
pub(super) use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_manager_v1 as manager;
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_surface_v1 as surface, wp_linux_drm_syncobj_timeline_v1 as timeline,
};

use super::*;

delegate_noop!(Probe: manager::WpLinuxDrmSyncobjManagerV1);
delegate_noop!(Probe: surface::WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(Probe: timeline::WpLinuxDrmSyncobjTimelineV1);

struct Timeline {
    device: DrmDeviceFd,
    handle: Handle,
    fd: OwnedFd,
    wire: timeline::WpLinuxDrmSyncobjTimelineV1,
}

impl Timeline {
    fn new(state: &Probe, qh: &QueueHandle<Probe>, device: &DrmDeviceFd) -> Self {
        let handle = device.create_syncobj(false).unwrap();
        let fd = device.syncobj_to_fd(handle, false).unwrap();
        let wire = state
            .syncobj
            .as_ref()
            .unwrap()
            .import_timeline(fd.as_fd(), qh, ());
        Self {
            device: device.clone(),
            handle,
            fd,
            wire,
        }
    }

    fn rebind(&mut self, device: &DrmDeviceFd) {
        let handle = device.fd_to_syncobj(self.fd.as_fd(), false).unwrap();
        // Both timelines share their device fd. Its last close releases all
        // old handles even when the removed device rejects further ioctls.
        self.device = device.clone();
        self.handle = handle;
    }

    fn value(&self) -> u64 {
        let mut points = [0];
        self.device
            .syncobj_timeline_query(&[self.handle], &mut points, false)
            .unwrap();
        points[0]
    }
}

pub(super) struct Sync {
    acquire: Timeline,
    release: Timeline,
    surface: surface::WpLinuxDrmSyncobjSurfaceV1,
}

impl Sync {
    pub(super) fn new(
        state: &Probe,
        qh: &QueueHandle<Probe>,
        surface: &wl_surface::WlSurface,
        node: &std::path::Path,
    ) -> Self {
        let device = open(node);
        Self {
            acquire: Timeline::new(state, qh, &device),
            release: Timeline::new(state, qh, &device),
            surface: state.syncobj.as_ref().unwrap().get_surface(surface, qh, ()),
        }
    }

    pub(super) fn rebind(&mut self, node: &std::path::Path) {
        let device = open(node);
        self.acquire.rebind(&device);
        self.release.rebind(&device);
    }

    pub(super) fn arm(&self, point: u32) {
        self.surface.set_acquire_point(&self.acquire.wire, 0, point);
        self.surface.set_release_point(&self.release.wire, 0, point);
    }

    pub(super) fn signal(&self, point: u32) {
        self.acquire
            .device
            .syncobj_timeline_signal(&[self.acquire.handle], &[u64::from(point)])
            .unwrap();
    }

    pub(super) fn released(&self) -> u64 {
        self.release.value()
    }

    pub(super) fn destroy_protocol_timelines(&self) {
        self.acquire.wire.destroy();
        self.release.wire.destroy();
    }

    pub(super) fn server_timeline_fds(&self, pid: u32) -> usize {
        let kind =
            std::fs::read_link(format!("/proc/self/fd/{}", self.release.fd.as_raw_fd())).unwrap();
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap()
            .filter_map(|entry| match std::fs::read_link(entry.unwrap().path()) {
                Ok(target) => Some(target),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => panic!("cannot inspect owned compositor fd: {error}"),
            })
            .filter(|target| *target == kind)
            .count()
    }
}

fn open(node: &std::path::Path) -> DrmDeviceFd {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .unwrap();
    DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)))
}
