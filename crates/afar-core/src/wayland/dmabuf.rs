use std::{collections::HashMap, io};

use smithay::{
    backend::{
        allocator::{
            Buffer as _, Format, Modifier,
            dmabuf::{Dmabuf, WeakDmabuf},
            format::FormatSet,
        },
        drm::DrmNode,
        renderer::{ErasedContextId, ImportDma, utils::RendererSurfaceStateUserData},
    },
    output::WeakOutput,
    reexports::{
        wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
        wayland_server::{Client, DisplayHandle},
    },
    utils::Transform,
    wayland::{
        compositor::{
            Barrier, BufferAssignment, SurfaceAttributes, SurfaceData, add_blocker, with_states,
        },
        dmabuf::{
            DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
            ImportNotifier, SurfaceDmabufFeedbackState, get_dmabuf,
        },
    },
};

use super::{Resource, State, WaylandServer, WindowMode, WlSurface};

pub(super) struct OutputScanout {
    pub(super) device: DrmNode,
    pub(super) formats: FormatSet,
    pub(super) feedback: Option<DmabufFeedback>,
}

fn same_format_set(a: &FormatSet, b: &FormatSet) -> bool {
    a.iter().count() == b.iter().count() && a.iter().all(|format| b.contains(format))
}

fn build_scanout_feedback(
    capabilities: &DmabufCapabilities,
    scanout_device: DrmNode,
    scanout_formats: &FormatSet,
) -> io::Result<Option<DmabufFeedback>> {
    // Only advertise formats that are BOTH directly scannable on this CRTC's
    // primary plane AND importable by the GLES compositor for seamless fallback.
    let usable: Vec<Format> = scanout_formats
        .iter()
        .copied()
        .filter(|format| {
            format.modifier != Modifier::Invalid && capabilities.formats.contains(format)
        })
        .collect();
    if usable.is_empty() {
        return Ok(None);
    }
    DmabufFeedbackBuilder::new(capabilities.node.dev_id(), capabilities.formats.clone())
        .add_preference_tranche(
            scanout_device.dev_id(),
            TrancheFlags::Scanout,
            usable,
            4..=u32::MAX,
        )
        .build()
        .map(Some)
}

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

    #[cfg(test)]
    pub(crate) fn for_test(node: DrmNode, formats: FormatSet) -> io::Result<Self> {
        Ok(Self {
            context: smithay::backend::renderer::ContextId::<
                smithay::backend::renderer::pixman::PixmanTexture,
            >::new()
            .erased(),
            node,
            feedback: DmabufFeedbackBuilder::new(node.dev_id(), formats.clone()).build()?,
            formats,
        })
    }
}

struct Backend {
    capabilities: DmabufCapabilities,
    revalidate: bool,
    has_unavailable: bool,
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
    global: Option<DmabufGlobal>,
    pending: HashMap<WeakDmabuf, Pending>,
    accepted: HashMap<WeakDmabuf, bool>,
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
        self.accepted.retain(|buffer, _| !buffer.is_gone());
    }

    pub(super) fn unavailable(&self, states: &SurfaceData) -> bool {
        if !self
            .backend
            .as_ref()
            .is_some_and(|backend| backend.has_unavailable)
        {
            return false;
        }
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .is_some_and(|state| {
                let state = state.lock().unwrap();
                state
                    .buffer()
                    .and_then(|buffer| get_dmabuf(buffer).ok())
                    .is_some_and(|buffer| self.accepted.get(&buffer.weak()) == Some(&false))
            })
    }

    pub(super) fn unavailable_in(&self, states: &SurfaceData, context: ErasedContextId) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.capabilities.context == context)
            && self.unavailable(states)
    }
}

impl Default for DmabufIntegration {
    fn default() -> Self {
        Self {
            state: DmabufState::new(),
            backend: None,
            global: None,
            pending: HashMap::new(),
            accepted: HashMap::new(),
        }
    }
}

impl WaylandServer {
    /// Installs a verified import backend. The linux-dmabuf v6 global stays
    /// stable across backend outages; replacement updates existing feedback.
    /// The owner prepares imports after dispatch, before drawing.
    pub fn enable_dmabuf(&mut self, capabilities: DmabufCapabilities) -> bool {
        if !self.accepting_clients || self.state.dmabuf.backend.is_some() {
            return false;
        }
        if let Some(global) = self.state.dmabuf.global {
            self.state
                .dmabuf
                .state
                .set_default_feedback(&global, &capabilities.feedback);
            for surface in self.surfaces() {
                with_states(surface, |states| {
                    if let Some(feedback) = SurfaceDmabufFeedbackState::from_states(states) {
                        feedback.set_feedback(&capabilities.feedback);
                    }
                });
            }
        } else {
            self.state.dmabuf.global = Some(
                self.state
                    .dmabuf
                    .state
                    .create_global_with_default_feedback::<State>(
                        &self.display.handle(),
                        &capabilities.feedback,
                    ),
            );
        }
        self.state.dmabuf.backend = Some(Backend {
            capabilities,
            revalidate: true,
            has_unavailable: false,
        });
        self.state.rebuild_output_scanout_feedback();
        self.state.refresh_dmabuf_scanout_feedback();
        true
    }

    /// Registers an output's DRM primary-plane scanout device and supported
    /// formats so eligible foreground fullscreen surfaces receive a `SCANOUT`
    /// preference tranche in `zwp_linux_dmabuf_feedback_v1`.
    pub fn set_output_scanout_formats(
        &mut self,
        identity: &WeakOutput,
        device: DrmNode,
        formats: FormatSet,
    ) {
        let Some(output) = self.state.outputs.get_mut(identity) else {
            return;
        };
        if output.scanout.as_ref().is_some_and(|existing| {
            existing.device == device && same_format_set(&existing.formats, &formats)
        }) {
            return;
        }
        let feedback = self
            .state
            .dmabuf
            .backend
            .as_ref()
            .and_then(|backend| {
                build_scanout_feedback(&backend.capabilities, device, &formats)
                    .inspect_err(|error| {
                        log::warn!("Cannot build DMA-BUF scanout feedback: {error}");
                    })
                    .ok()
                    .flatten()
            });
        output.scanout = Some(OutputScanout {
            device,
            formats,
            feedback,
        });
        self.state.refresh_dmabuf_scanout_feedback();
    }

    /// Clears direct-scanout feedback metadata for `identity` and reverts
    /// surfaces on that output to the default sampling feedback.
    pub fn clear_output_scanout_formats(&mut self, identity: &WeakOutput) {
        let Some(output) = self.state.outputs.get_mut(identity) else {
            return;
        };
        if output.scanout.take().is_some() {
            self.state.refresh_dmabuf_scanout_feedback();
        }
    }

    /// Stops imports while retaining the protocol entry point and last verified
    /// feedback. Accepted buffers and in-flight snapshots retain their resources;
    /// the owner still retires GPU work before destroying its renderer.
    pub fn disable_dmabuf(&mut self) -> bool {
        if self.state.dmabuf.backend.take().is_none() {
            return false;
        }
        for output in self.state.outputs.iter_mut() {
            if let Some(scanout) = &mut output.scanout {
                scanout.feedback = None;
            }
        }
        self.suspend_explicit_sync();
        for (_, pending) in self.state.dmabuf.pending.drain() {
            pending.notifier.failed();
        }
        true
    }

    /// Validates imports in the owning backend, then releases blocked commits.
    /// Replacement renderers also revalidate live accepted buffers. An old
    /// buffer that can no longer be imported stays protocol-valid, but is not
    /// rendered until it can be imported by a later backend or is replaced.
    /// No unverified create_immed buffer can map, render, or receive callbacks.
    /// A wrong context is an owner error; clients cannot select that context.
    pub fn prepare_dmabuf_imports<R: ImportDma>(
        &mut self,
        renderer: &mut R,
    ) -> Result<usize, R::Error>
    where
        R::TextureId: 'static,
    {
        if self.state.dmabuf.pending.is_empty()
            && !self
                .state
                .dmabuf
                .backend
                .as_ref()
                .is_some_and(|backend| backend.revalidate)
        {
            return Ok(0);
        }
        let backend = self
            .state
            .dmabuf
            .backend
            .as_mut()
            .expect("pending imports have a live backend");
        assert_eq!(
            backend.capabilities.context,
            renderer.context_id().erased(),
            "DMA-BUF validation must use its advertised renderer"
        );
        let mut accepted = 0;
        self.state
            .dmabuf
            .accepted
            .retain(|buffer, _| !buffer.is_gone());
        if std::mem::take(&mut backend.revalidate) {
            for (buffer, available) in &mut self.state.dmabuf.accepted {
                let buffer = buffer.upgrade().expect("live accepted buffer");
                *available = match renderer.import_dmabuf(&buffer, None) {
                    Ok(_) => true,
                    Err(error) => {
                        log::warn!(
                            "Previously accepted DMA-BUF unavailable on replacement renderer: {error}"
                        );
                        false
                    }
                };
                backend.has_unavailable |= !*available;
            }
        }
        let pending = std::mem::take(&mut self.state.dmabuf.pending);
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
                self.state
                    .dmabuf
                    .accepted
                    .insert(pending.buffer.weak(), true);
                accepted += 1;
                pending.barrier.signal();
                super::xwayland::compositor_state(&client)
                    .blocker_cleared(&mut self.state, &self.display.handle());
            }
        }
        // Imports may finish without ever becoming a surface (for example,
        // cancelled params). Retire dead cache entries even while the output is idle.
        renderer.cleanup_texture_cache()?;
        Ok(accepted)
    }
}

impl State {
    pub(super) fn rebuild_output_scanout_feedback(&mut self) {
        let Some(backend) = &self.dmabuf.backend else {
            return;
        };
        for output in self.outputs.iter_mut() {
            if let Some(scanout) = &mut output.scanout {
                scanout.feedback = build_scanout_feedback(
                    &backend.capabilities,
                    scanout.device,
                    &scanout.formats,
                )
                .inspect_err(|error| {
                    log::warn!("Cannot rebuild DMA-BUF scanout feedback: {error}");
                })
                .ok()
                .flatten();
            }
        }
    }

    fn scanout_feedback_for_surface(&self, surface: &WlSurface) -> Option<&DmabufFeedback> {
        if self.session_lock.active() {
            return None;
        }
        let window = self.windows.get(&surface.id())?;
        if window.mode() != WindowMode::Fullscreen || window.is_minimized() {
            return None;
        }
        let output_handle = window.output.as_ref()?;
        let identity = output_handle.downgrade();
        let output = self.outputs.get(&identity)?;
        if output.configuration.transform != Transform::Normal {
            return None;
        }
        let scanout_feedback = output.scanout.as_ref()?.feedback.as_ref()?;
        let topmost = self
            .stacking
            .iter()
            .rev()
            .map(|id| &self.windows[&id.surface])
            .find(|candidate| {
                candidate.output.as_ref() == Some(output_handle)
                    && !candidate.is_minimized()
                    && self.window_space_visible(candidate, Some(&identity))
            })?;
        (topmost.id == window.id).then_some(scanout_feedback)
    }

    /// Updates per-surface `zwp_linux_dmabuf_feedback_v1` so eligible
    /// foreground fullscreen surfaces receive their output's `SCANOUT` tranche
    /// and all other surfaces receive the default sampling feedback.
    pub(super) fn refresh_dmabuf_scanout_feedback(&self) {
        let Some(backend) = &self.dmabuf.backend else {
            return;
        };
        let default = &backend.capabilities.feedback;
        for surface in self.surfaces.values() {
            let target = self
                .scanout_feedback_for_surface(surface)
                .unwrap_or(default);
            with_states(surface, |states| {
                if let Some(feedback) = SurfaceDmabufFeedbackState::from_states(states) {
                    feedback.set_feedback(target);
                }
            });
        }
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf.state
    }
    fn new_surface_feedback(
        &mut self,
        surface: &WlSurface,
        global: &DmabufGlobal,
    ) -> Option<DmabufFeedback> {
        if Some(*global) != self.dmabuf.global {
            return None;
        }
        self.scanout_feedback_for_surface(surface).cloned()
    }
    fn dmabuf_imported(&mut self, global: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        // Bound unverified FD retention when the backend has not serviced a batch.
        const MAX_PENDING_IMPORTS: usize = 128;
        let Some(backend) = &self.dmabuf.backend else {
            notifier.failed();
            return;
        };
        if Some(*global) != self.dmabuf.global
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
