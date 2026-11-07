use std::{collections::HashMap, io};

use smithay::{
    backend::{
        allocator::{
            Buffer as _,
            dmabuf::{Dmabuf, WeakDmabuf},
            format::FormatSet,
        },
        drm::DrmNode,
        renderer::{ErasedContextId, ImportDma},
    },
    reexports::wayland_server::{Client, DisplayHandle},
    wayland::{
        compositor::{Barrier, BufferAssignment, SurfaceAttributes, add_blocker, with_states},
        dmabuf::{
            DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
            ImportNotifier, get_dmabuf,
        },
    },
};

use super::{ClientState, State, WaylandServer, WlSurface};

/// Import capabilities of one live renderer. Feedback advertises sampling only.
pub struct DmabufCapabilities {
    context: ErasedContextId,
    node: DrmNode,
    feedback: DmabufFeedback,
    formats: FormatSet,
}

impl DmabufCapabilities {
    pub fn device(&self) -> DrmNode {
        self.node
    }

    pub fn from_renderer<R: ImportDma>(renderer: &R, node: DrmNode) -> io::Result<Self>
    where
        R::TextureId: 'static,
    {
        let formats = renderer.dmabuf_formats();
        if formats.iter().next().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "renderer has no DMA-BUF import formats",
            ));
        }
        Ok(Self {
            context: renderer.context_id().erased(),
            node,
            feedback: DmabufFeedbackBuilder::new(node.dev_id(), formats.clone()).build()?,
            formats,
        })
    }
}

struct Backend {
    capabilities: DmabufCapabilities,
    global: DmabufGlobal,
}
struct Pending {
    buffer: Dmabuf,
    client: Client,
    notifier: ImportNotifier,
    barrier: Barrier,
}

pub(super) struct DmabufIntegration {
    state: DmabufState,
    backend: Option<Backend>,
    pending: HashMap<WeakDmabuf, Pending>,
}
impl DmabufIntegration {
    pub(super) fn device(&self) -> Option<DrmNode> {
        self.backend
            .as_ref()
            .map(|backend| backend.capabilities.node)
    }
    pub(super) fn retire_disconnected(&mut self, display: &DisplayHandle) {
        for (_, pending) in self.pending.extract_if(|_, pending| {
            display
                .backend_handle()
                .get_client_data(pending.client.id())
                .is_err()
        }) {
            pending.notifier.failed();
        }
    }
}

impl Default for DmabufIntegration {
    fn default() -> Self {
        Self {
            state: DmabufState::new(),
            backend: None,
            pending: HashMap::new(),
        }
    }
}

impl WaylandServer {
    /// Publishes linux-dmabuf v6 for this renderer. Replacement requires explicit
    /// withdrawal. The owner must prepare imports after dispatch, before drawing.
    pub fn enable_dmabuf(&mut self, capabilities: DmabufCapabilities) -> bool {
        if !self.accepting_clients || self.state.dmabuf.backend.is_some() {
            return false;
        }
        let global = self
            .state
            .dmabuf
            .state
            .create_global_with_default_feedback::<State>(
                &self.display.handle(),
                &capabilities.feedback,
            );
        self.state.dmabuf.backend = Some(Backend {
            capabilities,
            global,
        });
        true
    }

    /// Withdraws future imports. Accepted buffers and in-flight scene snapshots
    /// keep their own resources; retiring those still needs the renderer's fences.
    pub fn disable_dmabuf(&mut self) -> bool {
        let Some(backend) = self.state.dmabuf.backend.take() else {
            return false;
        };
        self.withdraw_explicit_sync();
        self.state
            .dmabuf
            .state
            .destroy_global::<State>(&self.display.handle(), backend.global);
        for (_, pending) in self.state.dmabuf.pending.drain() {
            pending.notifier.failed();
        }
        true
    }

    /// Validates imports in the owning backend, then releases blocked commits.
    /// No unverified create_immed buffer can map, render, or receive callbacks.
    /// A wrong context is an owner error; clients cannot select that context.
    pub fn prepare_dmabuf_imports<R: ImportDma>(
        &mut self,
        renderer: &mut R,
    ) -> Result<usize, R::Error>
    where
        R::TextureId: 'static,
    {
        if self.state.dmabuf.pending.is_empty() {
            return Ok(0);
        }
        let backend = self
            .state
            .dmabuf
            .backend
            .as_ref()
            .expect("pending imports have a live backend");
        assert_eq!(
            backend.capabilities.context,
            renderer.context_id().erased(),
            "DMA-BUF validation must use its advertised renderer"
        );
        let pending = std::mem::take(&mut self.state.dmabuf.pending);
        let mut accepted = 0;
        for (_, pending) in pending {
            let client = pending.client;
            if self
                .display
                .handle()
                .backend_handle()
                .get_client_data(client.id())
                .is_err()
            {
                pending.notifier.failed();
                continue;
            }
            if renderer.import_dmabuf(&pending.buffer, None).is_err() {
                pending.notifier.failed();
                continue;
            }
            if pending.notifier.successful::<State>().is_ok() {
                accepted += 1;
                pending.barrier.signal();
                client
                    .get_data::<ClientState>()
                    .unwrap()
                    .compositor
                    .blocker_cleared(&mut self.state, &self.display.handle());
            }
        }
        // Imports may finish without ever becoming a surface (for example,
        // cancelled params). Retire dead cache entries even while the output is idle.
        renderer.cleanup_texture_cache()?;
        Ok(accepted)
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf.state
    }
    fn dmabuf_imported(&mut self, global: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        // Bound unverified FD retention when the backend has not serviced a batch.
        const MAX_PENDING_IMPORTS: usize = 128;
        let Some(backend) = &self.dmabuf.backend else {
            notifier.failed();
            return;
        };
        if *global != backend.global
            || !backend.capabilities.formats.contains(&buffer.format())
            || self.dmabuf.pending.len() == MAX_PENDING_IMPORTS
            || notifier
                .sampling_device()
                .is_some_and(|device| device != backend.capabilities.node.dev_id())
            || buffer.flags().intersects(
                smithay::backend::allocator::dmabuf::DmabufFlags::INTERLACED
                    | smithay::backend::allocator::dmabuf::DmabufFlags::BOTTOM_FIRST,
            )
        {
            notifier.failed();
            return;
        }
        let Some(client) = notifier.client() else {
            notifier.failed();
            return;
        };
        self.dmabuf.pending.insert(
            buffer.weak(),
            Pending {
                buffer,
                client,
                notifier,
                barrier: Barrier::new(false),
            },
        );
    }
}

pub(super) fn block_unverified_buffer(state: &mut State, _: &DisplayHandle, surface: &WlSurface) {
    if state.dmabuf.pending.is_empty() {
        return;
    }
    let barrier = with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let Some(BufferAssignment::NewBuffer(buffer)) = &attributes.pending().buffer else {
            return None;
        };
        let buffer = get_dmabuf(buffer).ok()?;
        state
            .dmabuf
            .pending
            .get(&buffer.weak())
            .map(|pending| pending.barrier.clone())
    });
    if let Some(barrier) = barrier {
        add_blocker(surface, barrier);
    }
}
