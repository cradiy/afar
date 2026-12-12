use std::{fmt, io, rc::Rc, time::Duration};

use smithay::backend::renderer::{
    Color32F,
    element::{
        Element as _, Id, Kind, RenderElementPresentationState, RenderElementState,
        memory::MemoryRenderBufferRenderElement,
    },
    gles::{GlesError, GlesRenderer},
    sync::SyncPoint,
    utils::CommitCounter,
};

use super::capture::{CursorScene, OutputCapture};

use super::{
    DeviceRenderer, FrameCompletion, GbmFrame, GbmOutput, GbmOutputError, HardwareCursorBitmap,
    KmsDevice, KmsError, KmsEvent, KmsOutputId, OutputSchedule, UnexportableFrame,
    kms::{CursorPlaneSlot, DirectScanoutFrame, OverlayPlaneSlot},
};
use crate::{
    composition::OutputGeometry,
    wayland::{
        CursorImage, FrameCallbacks, HardwareCursorCandidate, LockFrame, SceneElement, SceneFifo,
        ScenePresentation, SceneVisibility, WaylandServer,
    },
};

mod scanout;

/// Named software cursors (and optional hardware cursor plane bitmap) prepared
/// for one direct-display frame.
#[derive(Default)]
pub struct CursorElements {
    pub pointer: Option<MemoryRenderBufferRenderElement<GlesRenderer>>,
    pub hardware_pointer: Option<HardwareCursorBitmap>,
    pub tablets: Vec<MemoryRenderBufferRenderElement<GlesRenderer>>,
}

#[derive(Debug)]
pub enum DirectOutputError {
    RetiredSceneOutput,
    Output(GbmOutputError),
    Scene(GlesError),
    Kms(KmsError),
    Flush(io::Error),
}

impl fmt::Display for DirectOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RetiredSceneOutput => f.write_str("scene output has been retired"),
            Self::Output(error) => error.fmt(f),
            Self::Scene(error) => write!(f, "scene import failed: {error}"),
            Self::Kms(error) => error.fmt(f),
            Self::Flush(error) => write!(f, "Wayland event flush failed: {error}"),
        }
    }
}
impl std::error::Error for DirectOutputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RetiredSceneOutput => None,
            Self::Output(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::Kms(error) => Some(error),
            Self::Flush(error) => Some(error),
        }
    }
}

struct RetainedSync(SyncPoint);

impl Drop for RetainedSync {
    fn drop(&mut self) {
        if !self.0.is_reached() {
            while self.0.wait().is_err() {}
        }
    }
}

/// One admitted scene. Its target retires before the input elements on teardown,
/// so a known GPU fence is drained before any sampled client buffer is released.
pub struct DirectFrame {
    target: Option<GbmFrame>,
    capture_sync: Option<RetainedSync>,
    direct_scanout: Option<DirectScanoutFrame>,
    zero_copy: bool,
    vrr_changed: bool,
    vrr_active: bool,
    allow_tearing: bool,
    elements: Vec<SceneElement<GlesRenderer>>,
    callbacks: Vec<FrameCallbacks>,
    presentation: Option<ScenePresentation>,
    lock: Option<LockFrame>,
    power_output: Option<smithay::output::WeakOutput>,
    visibility: Option<SceneVisibility>,
    capture: Option<OutputCapture>,
    fifo: Option<SceneFifo>,
    rendered: Result<bool, GbmOutputError>,
    cursor_plane: Option<Option<CursorPlaneSlot>>,
    cursor_changed: bool,
    overlay_plane: Option<Option<OverlayPlaneSlot>>,
    overlay_changed: bool,
    animating: bool,
    sync: Option<SyncPoint>,
    owner: Rc<()>,
    output: KmsOutputId,
    activation: u64,
    power_epoch: u64,
}

impl fmt::Debug for DirectFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectFrame")
            .field("target", &self.target)
            .field("rendered", &self.rendered)
            .finish_non_exhaustive()
    }
}

impl DirectFrame {
    /// Identity of the output instance which admitted this frame.
    pub fn output_id(&self) -> &KmsOutputId {
        &self.output
    }

    /// Register this one-shot source, then pass its result to gpu_ready.
    /// Registration failures must retain the source through GPU retirement.
    pub fn completion(self) -> Result<FrameCompletion<Self>, DirectFrameError> {
        let Some(sync) = self.sync.clone() else {
            return Err(DirectFrameError::Unfenced(Box::new(self)));
        };
        FrameCompletion::new(sync, self)
            .map_err(|frame| DirectFrameError::Unexportable(Box::new(frame)))
    }

    /// Read-only inspection after GPU completion and before KMS submission.
    pub fn target(&self) -> &GbmFrame {
        self.target
            .as_ref()
            .expect("composed direct frame has a GBM target")
    }

    /// Whether this frame bypasses GPU composition via fullscreen direct scanout.
    pub fn is_direct_scanout(&self) -> bool {
        self.zero_copy
    }
}

#[derive(Debug)]
pub enum DirectFrameError {
    /// Keep this frame until the failed renderer has been quiesced.
    Unfenced(Box<DirectFrame>),
    /// Normal dispatch cannot wait; retain this for teardown or explicit drain.
    Unexportable(Box<UnexportableFrame<DirectFrame>>),
}

impl fmt::Display for DirectFrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unfenced(frame) => write!(
                f,
                "scene failed without a completion fence: {}",
                frame.rendered.as_ref().unwrap_err()
            ),
            Self::Unexportable(_) => f.write_str("scene GPU fence cannot be exported for dispatch"),
        }
    }
}
impl std::error::Error for DirectFrameError {}

#[derive(Debug, Default)]
pub struct DirectProgress {
    /// Schedule one render wake; coalesced updates stay pending while in flight.
    pub redraw: bool,
    pub callbacks_sent: usize,
    pub capture_error: Option<String>,
}

struct ReadyFrame {
    target: Option<GbmFrame>,
    direct_scanout: Option<DirectScanoutFrame>,
    zero_copy: bool,
    vrr_active: bool,
    allow_tearing: bool,
    cursor_plane: Option<Option<CursorPlaneSlot>>,
    overlay_plane: Option<Option<OverlayPlaneSlot>>,
    callbacks: Vec<FrameCallbacks>,
    presentation: Option<ScenePresentation>,
    lock: Option<LockFrame>,
    power_output: Option<smithay::output::WeakOutput>,
    visibility: Option<SceneVisibility>,
    capture: Option<OutputCapture>,
    fifo: Option<SceneFifo>,
}

enum Phase {
    Idle,
    Rendering,
    Ready(ReadyFrame),
    Presenting {
        zero_copy: bool,
        vrr_active: bool,
        tearing: bool,
        callbacks: Vec<FrameCallbacks>,
        presentation: Option<ScenePresentation>,
        lock: Option<LockFrame>,
        power_output: Option<smithay::output::WeakOutput>,
        visibility: Option<SceneVisibility>,
        capture: Option<OutputCapture>,
        fifo: Option<SceneFifo>,
    },
}

/// Coordinates one physical output and an explicit scene output. The owner
/// registers GPU completions and routes KMS events; this object owns admission and callback
/// timing without taking ownership of windows, the device, or the event loop.
pub struct DirectOutput {
    output: GbmOutput,
    id: KmsOutputId,
    geometry: OutputGeometry,
    owner: Rc<()>,
    schedule: OutputSchedule,
    phase: Phase,
    sequence: Option<u64>,
    enabled: bool,
    power_epoch: u64,
    last_direct_scanout: Option<(Id, CommitCounter)>,
}

impl DirectOutput {
    pub fn new(
        kms: &KmsDevice<GbmFrame>,
        id: &KmsOutputId,
        graphics: &mut DeviceRenderer,
        geometry: OutputGeometry,
    ) -> Result<Self, GbmOutputError> {
        Ok(Self {
            output: GbmOutput::new(kms, id, graphics, geometry)?,
            id: id.clone(),
            geometry,
            owner: Rc::new(()),
            schedule: OutputSchedule::new(),
            phase: Phase::Idle,
            sequence: None,
            enabled: true,
            power_epoch: 0,
            last_direct_scanout: None,
        })
    }

    #[must_use]
    pub fn request_update(&mut self) -> bool {
        self.schedule.request_update()
    }

    pub(super) fn frame_requested(&self) -> bool {
        self.schedule.frame_requested()
    }

    pub(super) fn check_mode_change(&self) -> Result<(), KmsError> {
        if !self.enabled {
            return Err(KmsError::Inactive);
        }
        if !matches!(self.phase, Phase::Idle) {
            return Err(KmsError::FramePending);
        }
        Ok(())
    }

    pub(super) fn install_mode(&mut self, output: GbmOutput, geometry: OutputGeometry) {
        self.output = output;
        self.geometry = geometry;
        self.last_direct_scanout = None;
        let _ = self.schedule.request_update();
    }

    /// Draw errors with queued GPU work remain in DirectFrame until completion;
    /// gpu_ready reports them after safely retiring their sampled resources.
    /// None admits outputless scenes before any desktop output has been published.
    pub fn render(
        &mut self,
        kms: &mut KmsDevice<GbmFrame>,
        graphics: &mut DeviceRenderer,
        identity: Option<&smithay::output::WeakOutput>,
        server: &mut WaylandServer,
        clear: Color32F,
        cursor: CursorElements,
    ) -> Result<Option<DirectFrame>, DirectOutputError> {
        let configuration = match identity {
            Some(identity) => Some(
                server
                    .outputs()
                    .find_map(|(output, configuration)| {
                        (output == identity).then_some(configuration)
                    })
                    .ok_or(DirectOutputError::RetiredSceneOutput)?,
            ),
            None => {
                assert_eq!(
                    server.outputs().len(),
                    0,
                    "a published desktop requires an explicit render target"
                );
                None
            }
        };
        if !self.schedule.begin_frame() {
            return Ok(None);
        }
        assert!(
            matches!(self.phase, Phase::Idle),
            "one admitted scene owns the output"
        );
        if let Some(configuration) = configuration {
            assert_eq!(
                configuration.size, self.geometry.size,
                "scanout dimensions change through output reconfiguration"
            );
            let scale = configuration.scale.into();
            if self.geometry.scale != scale || self.geometry.transform != configuration.transform {
                self.geometry.scale = scale;
                self.geometry.transform = configuration.transform;
                self.output.configure_composition(self.geometry);
            }
        }
        let animating = server.advance_motion(std::time::Instant::now());
        let (vrr_changed, vrr_active, allow_tearing) = if let Some(identity) = identity {
            let vrr_policy = server.output_vrr_policy(identity);
            let fullscreen = server.output_has_foreground_fullscreen(identity);
            let vrr_changed = kms.sync_output_vrr(&self.id, vrr_policy, fullscreen);
            let _ = kms.sync_output_content_type(&self.id, server.output_content_type(identity));
            let vrr_active = kms.output_vrr_enabled(&self.id);
            let allow_tearing = server.output_wants_tearing(identity) && !vrr_active;
            (vrr_changed, vrr_active, allow_tearing)
        } else {
            (false, false, false)
        };
        let power_output = identity.cloned();
        let mut elements = match server.scene_render_elements(
            graphics.renderer(),
            identity,
            configuration.map_or((0, 0).into(), |configuration| configuration.location),
            self.geometry.scale,
        ) {
            Ok(elements) => elements,
            Err(error) => {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Scene(error));
            }
        };
        let has_pointer = cursor.pointer.is_some();
        let tablet_count = cursor.tablets.len();
        let hardware_candidate = if kms.has_cursor_plane(&self.id)
            && self.geometry.transform == smithay::utils::Transform::Normal
            && tablet_count == 0
            && let Some(configuration) = configuration
        {
            match (server.cursor_image(), server.cursor_position()) {
                (CursorImage::Hidden, _) | (_, None) => HardwareCursorCandidate::Hidden,
                (CursorImage::Named(_), Some(_)) => {
                    if !has_pointer {
                        HardwareCursorCandidate::Hidden
                    } else if let Some(bitmap) = cursor.hardware_pointer {
                        HardwareCursorCandidate::Hardware(bitmap)
                    } else {
                        HardwareCursorCandidate::SoftwareFallback
                    }
                }
                (CursorImage::Surface { .. }, Some(_)) => {
                    server.hardware_cursor_surface_candidate(configuration)
                }
            }
        } else {
            HardwareCursorCandidate::SoftwareFallback
        };
        elements.splice(0..0, cursor.tablets.into_iter().map(SceneElement::Cursor));
        if let Some(cursor) = cursor.pointer {
            elements.insert(0, SceneElement::Cursor(cursor));
        }
        let pointer = has_pointer.then(|| &elements[0]);
        let tablet_start = usize::from(has_pointer);
        let tablets = &elements[tablet_start..tablet_start + tablet_count];
        let cursor_image = match identity
            .map(|identity| {
                OutputCapture::prepare_cursor(server, identity, graphics.renderer(), pointer)
            })
            .transpose()
        {
            Ok(image) => image.flatten(),
            Err(error) => {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Scene(error));
            }
        };
        if let Some(identity) = identity {
            server.update_capture_damage(identity, &elements, clear);
        }
        let window_captures = identity
            .map(|identity| server.sample_window_captures(identity, graphics.renderer(), pointer));

        let current_fb = kms.current_framebuffer(&self.id);
        let prepared_cursor = current_fb.and_then(|test_primary_fb| match &hardware_candidate {
            HardwareCursorCandidate::Hidden => {
                kms.prepare_hardware_cursor(&self.id, None, test_primary_fb)
            }
            HardwareCursorCandidate::Hardware(bitmap) => {
                kms.prepare_hardware_cursor(&self.id, Some(bitmap), test_primary_fb)
            }
            HardwareCursorCandidate::SoftwareFallback => None,
        });
        let cross_gpu = graphics.is_cross_gpu();
        let capture_pending = identity.is_some_and(|id| server.output_capture_pending(id));
        let direct_attempt = if !cross_gpu
            && current_fb.is_some()
            && identity.is_some()
            && !server.session_locked()
            && !animating
            && !capture_pending
        {
            let use_hw_cursor = prepared_cursor.is_some();
            let primary_elements: Vec<&SceneElement<GlesRenderer>> = if use_hw_cursor {
                elements
                    .iter()
                    .filter(|element| element.kind() != Kind::Cursor)
                    .collect()
            } else {
                elements.iter().collect()
            };
            let cursor_slot = prepared_cursor
                .as_ref()
                .and_then(|prepared| prepared.slot.as_ref());
            scanout::try_prepare_direct_scanout(
                kms,
                &self.id,
                graphics,
                &primary_elements,
                self.geometry.size,
                self.geometry.scale,
                self.geometry.transform,
                cursor_slot,
                self.last_direct_scanout.as_ref(),
            )
        } else {
            None
        };

        let (
            mut target,
            direct_scanout,
            zero_copy,
            cursor_plane,
            cursor_changed,
            overlay_plane,
            overlay_changed,
            rendered,
            mut sync,
            callbacks,
            presentation,
            visibility,
            fifo,
        ) = if let Some(outcome) = direct_attempt {
            let (cursor_plane, cursor_changed) = match prepared_cursor {
                Some(prepared) => (Some(prepared.slot), prepared.changed),
                None => {
                    if kms.has_active_cursor_plane(&self.id) {
                        (Some(None), true)
                    } else {
                        (None, false)
                    }
                }
            };
            let (overlay_plane, overlay_changed) = if kms.has_active_overlay_plane(&self.id) {
                (Some(None), true)
            } else {
                (None, false)
            };
            let (damaged, direct_frame, states) = match outcome {
                scanout::DirectScanoutOutcome::Unchanged { states } => (false, None, states),
                scanout::DirectScanoutOutcome::Prepared { frame, key, states } => {
                    self.output.invalidate();
                    self.last_direct_scanout = Some(key);
                    (true, Some(frame), states)
                }
            };
            (
                None,
                direct_frame,
                true,
                cursor_plane,
                cursor_changed,
                overlay_plane,
                overlay_changed,
                Ok(damaged),
                Some(SyncPoint::signaled()),
                server.capture_scene_frame_callbacks(power_output.as_ref(), &states),
                power_output
                    .as_ref()
                    .and_then(|identity| server.capture_scene_presentation(identity, &states)),
                power_output
                    .as_ref()
                    .and_then(|identity| server.capture_scene_visibility(identity, &states)),
                power_output
                    .as_ref()
                    .and_then(|identity| server.capture_scene_fifo(identity)),
            )
        } else {
            self.last_direct_scanout = None;
            let mut gbm_target = match self.output.acquire(kms) {
                Ok(target) => target,
                Err(error) => {
                    self.schedule.close();
                    self.finish();
                    return Err(DirectOutputError::Output(error));
                }
            };
            let prepared_cursor = if current_fb.is_some() {
                prepared_cursor
            } else {
                let test_primary_fb = *gbm_target.as_ref();
                match &hardware_candidate {
                    HardwareCursorCandidate::Hidden => {
                        kms.prepare_hardware_cursor(&self.id, None, test_primary_fb)
                    }
                    HardwareCursorCandidate::Hardware(bitmap) => {
                        kms.prepare_hardware_cursor(&self.id, Some(bitmap), test_primary_fb)
                    }
                    HardwareCursorCandidate::SoftwareFallback => None,
                }
            };
            let (use_hardware_cursor, cursor_plane, cursor_changed) = match prepared_cursor {
                Some(prepared) => (true, Some(prepared.slot), prepared.changed),
                None => {
                    if kms.has_active_cursor_plane(&self.id) {
                        (false, Some(None), true)
                    } else {
                        (false, None, false)
                    }
                }
            };
            let base_elements: Vec<&SceneElement<GlesRenderer>> = if use_hardware_cursor {
                elements
                    .iter()
                    .filter(|element| element.kind() != Kind::Cursor)
                    .collect()
            } else {
                elements.iter().collect()
            };
            let cursor_slot = cursor_plane.as_ref().and_then(Option::as_ref);
            let prepared_overlay = if !cross_gpu
                && kms.has_overlay_plane(&self.id)
                && identity.is_some()
                && !server.session_locked()
                && !animating
                && !capture_pending
            {
                scanout::try_prepare_overlay_plane(
                    kms,
                    &self.id,
                    graphics,
                    &base_elements,
                    self.geometry.size,
                    self.geometry.scale,
                    self.geometry.transform,
                    *gbm_target.as_ref(),
                    cursor_slot,
                )
            } else {
                None
            };
            let (overlay_plane, overlay_changed, overlay_meta) = match prepared_overlay {
                Some(prepared) => (
                    Some(Some(prepared.slot)),
                    prepared.changed,
                    Some((prepared.index, prepared.elem_id, prepared.dst)),
                ),
                None => {
                    if kms.has_active_overlay_plane(&self.id) {
                        (Some(None), true, None)
                    } else {
                        (None, false, None)
                    }
                }
            };
            let render_result = if let Some((overlay_index, _, _)) = &overlay_meta {
                let primary_elements: Vec<&SceneElement<GlesRenderer>> = base_elements
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, element)| (idx != *overlay_index).then_some(*element))
                    .collect();
                self.output
                    .render(graphics, &mut gbm_target, &primary_elements, clear)
            } else {
                self.output
                    .render(graphics, &mut gbm_target, &base_elements, clear)
            };
            let (rendered, sync, callbacks, presentation, visibility, fifo) = match render_result {
                Ok(mut rendered) => {
                    if let Some((_, elem_id, dst)) = overlay_meta {
                        let visible_area = usize::try_from(dst.size.w)
                            .ok()
                            .and_then(|w| usize::try_from(dst.size.h).ok()?.checked_mul(w))
                            .unwrap_or(0);
                        rendered.states.states.insert(
                            elem_id,
                            RenderElementState {
                                visible_area,
                                presentation_state: RenderElementPresentationState::ZeroCopy,
                                needs_capture: false,
                            },
                        );
                    }
                    (
                        Ok(rendered.damaged),
                        Some(rendered.sync),
                        server.capture_scene_frame_callbacks(
                            power_output.as_ref(),
                            &rendered.states,
                        ),
                        power_output.as_ref().and_then(|identity| {
                            server.capture_scene_presentation(identity, &rendered.states)
                        }),
                        power_output.as_ref().and_then(|identity| {
                            server.capture_scene_visibility(identity, &rendered.states)
                        }),
                        power_output
                            .as_ref()
                            .and_then(|identity| server.capture_scene_fifo(identity)),
                    )
                }
                Err(error) => {
                    let sync = error.completion_sync();
                    (Err(error), sync, Vec::new(), None, None, None)
                }
            };
            (
                Some(gbm_target),
                None,
                false,
                cursor_plane,
                cursor_changed,
                overlay_plane,
                overlay_changed,
                rendered,
                sync,
                callbacks,
                presentation,
                visibility,
                fifo,
            )
        };
        let mut capture_sync = None;
        let capture = if rendered.is_ok()
            && let Some(identity) = identity
            && let Some(sync) = &mut sync
        {
            if cross_gpu {
                let mut separate = SyncPoint::signaled();
                let prepared = OutputCapture::prepare(
                    server,
                    identity,
                    graphics.renderer(),
                    clear,
                    window_captures.expect("window captures sampled for the rendering output"),
                    CursorScene {
                        named: pointer,
                        tablets,
                        image: cursor_image,
                    },
                    &mut separate,
                );
                if prepared.is_some() {
                    capture_sync = Some(RetainedSync(separate));
                }
                prepared
            } else {
                OutputCapture::prepare(
                    server,
                    identity,
                    graphics.renderer(),
                    clear,
                    window_captures.expect("window captures sampled for the rendering output"),
                    CursorScene {
                        named: pointer,
                        tablets,
                        image: cursor_image,
                    },
                    sync,
                )
            }
        } else {
            None
        };
        if !cross_gpu
            && capture.is_some()
            && let Some(gbm_target) = target.as_mut()
        {
            gbm_target.retain_until(
                sync.as_ref()
                    .expect("capture follows a fenced scene")
                    .clone(),
            );
        }
        self.phase = Phase::Rendering;
        if animating {
            let _ = self.schedule.request_update();
        }
        let lock = power_output
            .as_ref()
            .and_then(|identity| server.capture_lock_frame(identity));
        Ok(Some(DirectFrame {
            target,
            capture_sync,
            direct_scanout,
            zero_copy,
            vrr_changed,
            vrr_active,
            allow_tearing,
            elements,
            callbacks,
            presentation,
            lock,
            power_output,
            visibility,
            capture,
            fifo,
            rendered,
            cursor_plane,
            cursor_changed,
            overlay_plane,
            overlay_changed,
            animating,
            sync,
            owner: self.owner.clone(),
            output: self.id.clone(),
            activation: kms.activation(),
            power_epoch: self.power_epoch,
        }))
    }

    /// Call only with a frame delivered by its completion source. Client input
    /// buffers retire here; only the composed target continues into scanout.
    pub fn gpu_ready(
        &mut self,
        frame: DirectFrame,
        kms: &mut KmsDevice<GbmFrame>,
    ) -> Result<DirectProgress, DirectOutputError> {
        if !Rc::ptr_eq(&frame.owner, &self.owner) {
            return Ok(DirectProgress::default());
        }
        assert!(
            matches!(self.phase, Phase::Rendering),
            "one GPU completion owns rendering admission"
        );
        let DirectFrame {
            mut target,
            capture_sync,
            direct_scanout,
            zero_copy,
            vrr_changed,
            vrr_active,
            allow_tearing,
            elements,
            callbacks,
            presentation,
            lock,
            power_output,
            visibility,
            mut capture,
            fifo,
            rendered,
            cursor_plane,
            cursor_changed,
            overlay_plane,
            overlay_changed,
            animating,
            activation,
            power_epoch,
            ..
        } = frame;
        // Drain any separate render-GPU capture fence before retiring sampled
        // elements or reading capture mappings, and release the transfer slot.
        drop(capture_sync);
        if let Some(target) = &mut target {
            target.release_transfer();
        }
        drop(elements);
        if let Some(capture) = &mut capture {
            capture.gpu_ready();
        }
        let damaged = match rendered {
            Ok(damaged) => damaged,
            Err(error) => {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Output(error));
            }
        };
        if !self.schedule.is_active() {
            return Ok(self.finish());
        }
        if activation != kms.activation() || power_epoch != self.power_epoch {
            self.output.invalidate();
            self.last_direct_scanout = None;
            let _ = self.schedule.request_update();
            return Ok(self.finish());
        }
        if !damaged
            && !cursor_changed
            && !overlay_changed
            && !vrr_changed
            && !animating
            && callbacks.is_empty()
            && presentation.is_none()
            && lock.is_none()
            && visibility.is_none()
            && capture.is_none()
            && fifo.is_none()
        {
            return Ok(self.finish());
        }
        self.phase = Phase::Ready(ReadyFrame {
            target: if damaged { target } else { None },
            direct_scanout: if damaged { direct_scanout } else { None },
            zero_copy,
            vrr_active,
            allow_tearing,
            cursor_plane,
            overlay_plane,
            callbacks,
            presentation,
            lock,
            power_output,
            visibility,
            capture,
            fifo,
        });
        self.submit_ready(kms)
    }

    /// Route completion events for this CRTC, including an older output instance
    /// whose cancelled flip may be holding back the new output's ready frame.
    /// time is the owner's monotonic frame-callback clock, not a GPU timestamp.
    pub fn kms_event(
        &mut self,
        event: KmsEvent,
        kms: &mut KmsDevice<GbmFrame>,
        server: &mut WaylandServer,
        graphics: &mut DeviceRenderer,
        time: Duration,
    ) -> Result<DirectProgress, DirectOutputError> {
        let (id, metadata) = match event {
            KmsEvent::Presented { output, metadata } => (output, Some(metadata)),
            KmsEvent::Discarded { output } => (output, None),
            KmsEvent::Error(error) => {
                self.close();
                return Err(DirectOutputError::Kms(error));
            }
        };
        if id.crtc() != self.id.crtc() {
            return Ok(DirectProgress::default());
        }
        let sequence =
            metadata.map(|metadata| extend_sequence(&mut self.sequence, metadata.sequence));
        if matches!(self.phase, Phase::Ready(_)) {
            return self.submit_ready(kms);
        }
        if id != self.id || !matches!(self.phase, Phase::Presenting { .. }) {
            return Ok(DirectProgress::default());
        }
        let Phase::Presenting {
            zero_copy,
            vrr_active,
            tearing,
            callbacks,
            presentation,
            lock,
            power_output,
            visibility,
            capture,
            fifo,
        } = std::mem::replace(&mut self.phase, Phase::Idle)
        else {
            unreachable!()
        };
        let mut sent = 0;
        let mut capture_error = None;
        if let Some(metadata) = metadata.filter(|_| self.schedule.is_active()) {
            if let Some(output) = power_output {
                server.set_output_powered(&output, true);
            }
            if let Some(lock) = lock {
                server.present_lock_frame(lock);
            }
            if let Some(visibility) = visibility {
                server.present_scene_visibility(visibility);
            }
            if let Some(presentation) = presentation {
                use rustix::time::{ClockId, clock_gettime};
                use smithay::{
                    backend::drm::DrmEventTime,
                    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
                };
                let (clock, mut stamp) = match metadata.time {
                    DrmEventTime::Monotonic(stamp) => (ClockId::Monotonic, stamp),
                    DrmEventTime::Realtime(stamp) => (
                        ClockId::Realtime,
                        stamp
                            .duration_since(std::time::UNIX_EPOCH)
                            .expect("DRM timestamps are nonnegative"),
                    ),
                };
                let mut flags = Kind::HwCompletion;
                if !tearing {
                    flags |= Kind::Vsync;
                }
                if zero_copy {
                    flags |= Kind::ZeroCopy;
                }
                if stamp.is_zero() {
                    let now = clock_gettime(clock);
                    stamp = Duration::new(now.tv_sec as u64, now.tv_nsec as u32);
                } else {
                    flags |= Kind::HwClock;
                }
                presentation.presented_with_vrr(
                    clock,
                    stamp,
                    sequence.unwrap(),
                    flags,
                    vrr_active,
                );
            }
            if let Some(capture) = capture {
                match metadata.time {
                    smithay::backend::drm::DrmEventTime::Monotonic(stamp) if !stamp.is_zero() => {
                        capture_error = capture.completed(server, graphics.renderer(), stamp);
                    }
                    _ => {
                        capture.unavailable();
                        capture_error =
                            Some("capture presentation lacks a monotonic timestamp".into());
                    }
                }
            }
            for callbacks in callbacks {
                sent += server.send_frame_callbacks(callbacks, time);
            }
            if let Some(fifo) = fifo {
                server.present_scene_fifo(fifo);
            }
            if let Err(error) = server.flush() {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Flush(error));
            }
        } else {
            self.output.invalidate();
            self.last_direct_scanout = None;
            let _ = self.schedule.request_update();
        }
        let mut progress = self.finish();
        progress.callbacks_sent = sent;
        progress.capture_error = capture_error;
        Ok(progress)
    }

    pub fn suspend(&mut self) {
        self.last_direct_scanout = None;
        self.schedule.suspend();
        self.cancel_ready();
    }

    #[must_use]
    pub fn resume(&mut self) -> bool {
        self.enabled && self.schedule.resume()
    }

    /// Disable scanout without removing output identity or client state. A
    /// pending KMS flip returns FramePending with the current state unchanged.
    /// Enabling admits a fresh repaint; it does not establish presentation.
    pub fn set_enabled(
        &mut self,
        kms: &mut KmsDevice<GbmFrame>,
        enabled: bool,
    ) -> Result<bool, KmsError> {
        if self.enabled == enabled {
            return Ok(false);
        }
        if enabled {
            self.enabled = true;
            self.output.invalidate();
            self.last_direct_scanout = None;
            Ok(kms.is_active() && self.schedule.resume())
        } else {
            kms.clear_output(&self.id)?;
            self.enabled = false;
            self.last_direct_scanout = None;
            self.power_epoch = self
                .power_epoch
                .checked_add(1)
                .expect("output power epoch exhausted");
            self.schedule.suspend();
            self.cancel_ready();
            Ok(false)
        }
    }

    /// A disabled live output has no scanout framebuffer. Its old GPU frames
    /// cannot be submitted after re-enabling because their power epoch retired.
    pub fn confirm_lock_on_disabled_output(
        &self,
        kms: &KmsDevice<GbmFrame>,
        server: &mut WaylandServer,
        identity: &smithay::output::WeakOutput,
    ) {
        if !self.enabled && kms.is_active() && kms.output(&self.id).is_some() {
            server.confirm_cleared_output_lock(identity);
        }
    }

    pub fn close(&mut self) {
        self.last_direct_scanout = None;
        self.schedule.close();
        self.cancel_ready();
    }

    fn cancel_ready(&mut self) {
        if matches!(self.phase, Phase::Ready(_) | Phase::Presenting { .. }) {
            self.finish();
        }
    }

    fn finish(&mut self) -> DirectProgress {
        self.phase = Phase::Idle;
        DirectProgress {
            redraw: self.schedule.complete_frame(),
            callbacks_sent: 0,
            capture_error: None,
        }
    }

    fn submit_ready(
        &mut self,
        kms: &mut KmsDevice<GbmFrame>,
    ) -> Result<DirectProgress, DirectOutputError> {
        let Phase::Ready(mut frame) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            unreachable!()
        };
        let allow_async = frame.allow_tearing && !frame.vrr_active;
        let result = if let Some(direct) = frame.direct_scanout.take() {
            kms.submit_direct_scanout(
                &self.id,
                direct,
                frame.cursor_plane.clone(),
                frame.overlay_plane.clone(),
                allow_async,
            )
            .map_err(|error| {
                frame.direct_scanout = Some(error.frame);
                error.error
            })
        } else {
            match frame.target.take() {
                Some(target) => self
                    .output
                    .submit_with_planes(
                        kms,
                        target,
                        frame.cursor_plane.clone(),
                        frame.overlay_plane.clone(),
                        allow_async,
                    )
                    .map_err(|error| {
                        frame.target = Some(error.frame);
                        error.error
                    }),
                None => kms
                    .pace_output_with_planes(
                        &self.id,
                        frame.cursor_plane.clone(),
                        frame.overlay_plane.clone(),
                    )
                    .map(|()| false),
            }
        };
        match result {
            Ok(tearing) => {
                self.phase = Phase::Presenting {
                    zero_copy: frame.zero_copy,
                    vrr_active: frame.vrr_active,
                    tearing,
                    callbacks: frame.callbacks,
                    presentation: frame.presentation,
                    lock: frame.lock,
                    power_output: frame.power_output,
                    visibility: frame.visibility,
                    capture: frame.capture,
                    fifo: frame.fifo,
                };
                Ok(DirectProgress::default())
            }
            Err(KmsError::FramePending) => {
                self.phase = Phase::Ready(frame);
                Ok(DirectProgress::default())
            }
            Err(KmsError::StaleFrame) => {
                self.output.invalidate();
                self.last_direct_scanout = None;
                let _ = self.schedule.request_update();
                Ok(self.finish())
            }
            Err(KmsError::UnknownOutput) => {
                self.schedule.close();
                Ok(self.finish())
            }
            Err(error) => {
                self.schedule.close();
                self.finish();
                Err(DirectOutputError::Kms(error))
            }
        }
    }
}

fn extend_sequence(previous: &mut Option<u64>, current: u32) -> u64 {
    let sequence = previous.map_or(u64::from(current), |previous| {
        previous.wrapping_add(u64::from(current.wrapping_sub(previous as u32)))
    });
    *previous = Some(sequence);
    sequence
}

#[cfg(test)]
mod tests {
    #[test]
    fn drm_vblank_counter_keeps_increasing_across_32_bit_rollover_and_skipped_events() {
        let mut sequence = None;
        assert_eq!(
            super::extend_sequence(&mut sequence, 0xffff_fffe),
            0xffff_fffe
        );
        assert_eq!(super::extend_sequence(&mut sequence, 1), 0x1_0000_0001);
        assert_eq!(super::extend_sequence(&mut sequence, 7), 0x1_0000_0007);
    }
}
