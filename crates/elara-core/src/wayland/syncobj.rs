use std::{collections::HashMap, io, os::fd::OwnedFd, sync::Arc};

use rustix::event::{Timespec, epoll};
use smithay::{
    backend::drm::{DrmDeviceFd, DrmNode},
    reexports::wayland_server::{Client, Resource, Weak},
    wayland::{
        compositor::{Barrier, BufferAssignment, SurfaceAttributes, add_blocker, with_states},
        drm_syncobj::{
            DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState, supports_syncobj_eventfd,
        },
    },
};

use super::{ClientState, State, WaylandServer, WlSurface};

/// Verified timeline and eventfd support on the DMA-BUF renderer's device.
pub struct ExplicitSyncCapabilities {
    device: DrmDeviceFd,
    node: DrmNode,
}

impl ExplicitSyncCapabilities {
    pub fn from_device(device: DrmDeviceFd) -> io::Result<Self> {
        use smithay::reexports::drm::{Device as _, DriverCapability, control::Device};
        let node = DrmNode::from_file(&device).map_err(io::Error::other)?;
        if device.get_driver_capability(DriverCapability::TimelineSyncObj)? == 0
            || !supports_syncobj_eventfd(&device)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DRM device lacks syncobj eventfd",
            ));
        }
        let handle = device.create_syncobj(false)?;
        let mut point = [0];
        let result = device.syncobj_timeline_query(&[handle], &mut point, false);
        device.destroy_syncobj(handle)?;
        result?;
        Ok(Self { device, node })
    }
}

struct Wait {
    fd: Arc<OwnedFd>,
    surface: Weak<WlSurface>,
    client: Client,
    barrier: Barrier,
}

struct Backend {
    protocol: DrmSyncobjState,
    node: DrmNode,
    advertised: bool,
}

pub(super) struct SyncobjIntegration {
    backend: Option<Backend>,
    pub poll: OwnedFd,
    waits: HashMap<u64, Wait>,
    next: u64,
    retired: Vec<Wait>,
}

impl SyncobjIntegration {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            backend: None,
            poll: epoll::create(epoll::CreateFlags::CLOEXEC)?,
            waits: HashMap::new(),
            next: 0,
            retired: Vec::new(),
        })
    }

    pub fn retire_surface(&mut self, surface: &WlSurface) {
        for (_, wait) in self
            .waits
            .extract_if(|_, wait| wait.surface == surface.downgrade())
        {
            self.retired.push(wait);
        }
    }

    fn wait(
        &mut self,
        surface: &WlSurface,
        point: smithay::wayland::drm_syncobj::DrmSyncPoint,
    ) -> io::Result<()> {
        // Bound client-controlled eventfds and blocked commits, including surface
        // destruction earlier in the same dispatch batch.
        if self.waits.len() + self.retired.len() >= 128 {
            return Err(io::Error::other("explicit-sync acquire queue is full"));
        }
        let fd = point.eventfd()?;
        let key = self.next;
        self.next = self
            .next
            .checked_add(1)
            .expect("acquire identity exhausted");
        epoll::add(
            &self.poll,
            &fd,
            epoll::EventData::new_u64(key),
            epoll::EventFlags::IN | epoll::EventFlags::ONESHOT,
        )?;
        let barrier = Barrier::new(false);
        add_blocker(surface, barrier.clone());
        self.waits.insert(
            key,
            Wait {
                fd,
                surface: surface.downgrade(),
                client: surface.client().unwrap(),
                barrier,
            },
        );
        Ok(())
    }
}

impl WaylandServer {
    /// Publishes explicit synchronization only alongside a matching DMA-BUF backend.
    /// Previously bound objects keep their timelines during capability withdrawal.
    pub fn enable_explicit_sync(&mut self, capabilities: ExplicitSyncCapabilities) -> bool {
        if !self.accepting_clients
            || self
                .state
                .syncobj
                .backend
                .as_ref()
                .is_some_and(|backend| backend.advertised)
            || self.state.dmabuf.device() != Some(capabilities.node)
        {
            return false;
        }
        let integration = &mut self.state.syncobj;
        if let Some(backend) = &mut integration.backend {
            assert_eq!(
                backend.node, capabilities.node,
                "live explicit-sync timelines belong to one backend device"
            );
            backend.protocol.republish::<State>(&self.display.handle());
            backend.advertised = true;
        } else {
            integration.backend = Some(Backend {
                protocol: DrmSyncobjState::new::<State>(
                    &self.display.handle(),
                    capabilities.device,
                ),
                node: capabilities.node,
                advertised: true,
            });
        }
        true
    }

    pub(super) fn withdraw_explicit_sync(&mut self) {
        if let Some(backend) = &mut self.state.syncobj.backend
            && backend.advertised
        {
            self.display
                .handle()
                .remove_global::<State>(backend.protocol.global());
            backend.advertised = false;
        }
    }

    pub(super) fn resolve_acquires(&mut self) -> io::Result<()> {
        let mut ready = std::mem::take(&mut self.state.syncobj.retired);
        if !self.state.syncobj.waits.is_empty() {
            let mut events = [epoll::Event {
                flags: epoll::EventFlags::empty(),
                data: epoll::EventData::new_u64(0),
            }; 32];
            loop {
                let count = match epoll::wait(
                    &self.state.syncobj.poll,
                    &mut events,
                    Some(&Timespec::default()),
                ) {
                    Err(rustix::io::Errno::INTR) => continue,
                    result => result?,
                };
                for event in &events[..count] {
                    if let Some(wait) = self.state.syncobj.waits.remove(&event.data.u64()) {
                        ready.push(wait);
                    }
                }
                if count < events.len() {
                    break;
                }
            }
        }
        for wait in ready {
            // Explicitly unregister before dropping the fd or applying commits:
            // their callbacks may destroy other surfaces in this batch.
            epoll::delete(&self.state.syncobj.poll, &wait.fd)?;
            wait.barrier.signal();
            wait.client
                .get_data::<ClientState>()
                .unwrap()
                .compositor
                .blocker_cleared(&mut self.state, &self.display.handle());
        }
        Ok(())
    }
}

impl DrmSyncobjHandler for State {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj
            .backend
            .as_mut()
            .map(|backend| &mut backend.protocol)
    }
}

pub(super) fn block_acquire(
    state: &mut State,
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    surface: &WlSurface,
) {
    if state.syncobj.backend.is_none() {
        return;
    }
    let point = with_states(surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        if !matches!(attrs.pending().buffer, Some(BufferAssignment::NewBuffer(_))) {
            return None;
        }
        states
            .cached_state
            .get::<DrmSyncobjCachedState>()
            .pending()
            .acquire_point
            .clone()
    });
    if let Some(point) = point
        && let Err(error) = state.syncobj.wait(surface, point)
    {
        let backend = dh.backend_handle();
        let mut display = None;
        backend
            .with_all_objects_for(surface.client().unwrap().id(), |object| {
                if object.protocol_id() == 1 {
                    display = Some(object);
                }
            })
            .expect("error is reported while dispatching a live client");
        backend.post_error(
            display.expect("live client has wl_display"),
            2, // wl_display.error.no_memory
            std::ffi::CString::new(format!("cannot wait for explicit-sync acquire: {error}"))
                .unwrap(),
        );
    }
}
