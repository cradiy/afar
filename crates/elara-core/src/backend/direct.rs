use std::{fmt, io, rc::Rc, time::Duration};

use smithay::backend::renderer::{
    Color32F,
    element::memory::MemoryRenderBufferRenderElement,
    gles::{GlesError, GlesRenderer},
    sync::SyncPoint,
};

use super::{
    DeviceRenderer, FrameCompletion, GbmFrame, GbmOutput, GbmOutputError, KmsDevice, KmsError,
    KmsEvent, KmsOutputId, OutputSchedule, UnexportableFrame,
};
use crate::{
    composition::OutputGeometry,
    wayland::{FrameCallbacks, SceneElement, WaylandServer},
};

#[derive(Debug)]
pub enum DirectOutputError {
    Output(GbmOutputError),
    Scene(GlesError),
    Kms(KmsError),
    Flush(io::Error),
}

impl fmt::Display for DirectOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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
            Self::Output(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::Kms(error) => Some(error),
            Self::Flush(error) => Some(error),
        }
    }
}

/// One admitted scene. Its target retires before the input elements on teardown,
/// so a known GPU fence is drained before any sampled client buffer is released.
pub struct DirectFrame {
    target: GbmFrame,
    elements: Vec<SceneElement<GlesRenderer>>,
    callbacks: Vec<FrameCallbacks>,
    rendered: Result<bool, GbmOutputError>,
    sync: Option<SyncPoint>,
    owner: Rc<()>,
    activation: u64,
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
        &self.target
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
}

struct ReadyFrame {
    target: Option<GbmFrame>,
    callbacks: Vec<FrameCallbacks>,
}

enum Phase {
    Idle,
    Rendering,
    Ready(ReadyFrame),
    Presenting(Vec<FrameCallbacks>),
}

/// Coordinates one output at desktop origin (0, 0). The owner registers GPU
/// completions and routes KMS events; this object owns admission and callback
/// timing without taking ownership of windows, the device, or the event loop.
pub struct DirectOutput {
    output: GbmOutput,
    id: KmsOutputId,
    geometry: OutputGeometry,
    owner: Rc<()>,
    schedule: OutputSchedule,
    phase: Phase,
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
        })
    }

    #[must_use]
    pub fn request_update(&mut self) -> bool {
        self.schedule.request_update()
    }

    /// Draw errors with queued GPU work remain in DirectFrame until completion;
    /// gpu_ready reports them after safely retiring their sampled resources.
    pub fn render(
        &mut self,
        kms: &KmsDevice<GbmFrame>,
        graphics: &mut DeviceRenderer,
        server: &WaylandServer,
        clear: Color32F,
        cursor: Option<MemoryRenderBufferRenderElement<GlesRenderer>>,
    ) -> Result<Option<DirectFrame>, DirectOutputError> {
        if !self.schedule.begin_frame() {
            return Ok(None);
        }
        assert!(
            matches!(self.phase, Phase::Idle),
            "one admitted scene owns the output"
        );
        let mut target = match self.output.acquire(kms) {
            Ok(target) => target,
            Err(error) => {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Output(error));
            }
        };
        let mut elements = match server.scene_render_elements(
            graphics.renderer(),
            (0, 0).into(),
            self.geometry.scale,
        ) {
            Ok(elements) => elements,
            Err(error) => {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Scene(error));
            }
        };
        if let Some(cursor) = cursor {
            elements.insert(0, SceneElement::Cursor(cursor));
        }
        let (rendered, sync, callbacks) =
            match self.output.render(graphics, &mut target, &elements, clear) {
                Ok(rendered) => (
                    Ok(rendered.damaged),
                    Some(rendered.sync),
                    server.capture_scene_frame_callbacks(&rendered.states),
                ),
                Err(error) => {
                    let sync = error.completion_sync().cloned();
                    (Err(error), sync, Vec::new())
                }
            };
        self.phase = Phase::Rendering;
        Ok(Some(DirectFrame {
            target,
            elements,
            callbacks,
            rendered,
            sync,
            owner: self.owner.clone(),
            activation: kms.activation(),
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
            target,
            elements,
            callbacks,
            rendered,
            activation,
            ..
        } = frame;
        drop(elements);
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
        if activation != kms.activation() {
            self.output.invalidate();
            let _ = self.schedule.request_update();
            return Ok(self.finish());
        }
        if !damaged && callbacks.is_empty() {
            return Ok(self.finish());
        }
        self.phase = Phase::Ready(ReadyFrame {
            target: damaged.then_some(target),
            callbacks,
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
        time: Duration,
    ) -> Result<DirectProgress, DirectOutputError> {
        let (id, presented) = match event {
            KmsEvent::Presented { output, .. } => (output, true),
            KmsEvent::Discarded { output } => (output, false),
            KmsEvent::Error(error) => {
                self.close();
                return Err(DirectOutputError::Kms(error));
            }
        };
        if id.crtc() != self.id.crtc() {
            return Ok(DirectProgress::default());
        }
        if matches!(self.phase, Phase::Ready(_)) {
            return self.submit_ready(kms);
        }
        if id != self.id || !matches!(self.phase, Phase::Presenting(_)) {
            return Ok(DirectProgress::default());
        }
        let Phase::Presenting(callbacks) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            unreachable!()
        };
        let mut sent = 0;
        if presented && self.schedule.is_active() {
            for callbacks in callbacks {
                sent += server.send_frame_callbacks(callbacks, time);
            }
            if let Err(error) = server.flush() {
                self.schedule.close();
                self.finish();
                return Err(DirectOutputError::Flush(error));
            }
        } else {
            self.output.invalidate();
            let _ = self.schedule.request_update();
        }
        let mut progress = self.finish();
        progress.callbacks_sent = sent;
        Ok(progress)
    }

    pub fn suspend(&mut self) {
        self.schedule.suspend();
        self.cancel_ready();
    }

    #[must_use]
    pub fn resume(&mut self) -> bool {
        self.schedule.resume()
    }

    pub fn close(&mut self) {
        self.schedule.close();
        self.cancel_ready();
    }

    fn cancel_ready(&mut self) {
        if matches!(self.phase, Phase::Ready(_) | Phase::Presenting(_)) {
            self.finish();
        }
    }

    fn finish(&mut self) -> DirectProgress {
        self.phase = Phase::Idle;
        DirectProgress {
            redraw: self.schedule.complete_frame(),
            callbacks_sent: 0,
        }
    }

    fn submit_ready(
        &mut self,
        kms: &mut KmsDevice<GbmFrame>,
    ) -> Result<DirectProgress, DirectOutputError> {
        let Phase::Ready(mut frame) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            unreachable!()
        };
        let result = match frame.target.take() {
            Some(target) => self.output.submit(kms, target).map_err(|error| {
                frame.target = Some(error.frame);
                error.error
            }),
            None => kms.pace_output(&self.id),
        };
        match result {
            Ok(()) => {
                self.phase = Phase::Presenting(frame.callbacks);
                Ok(DirectProgress::default())
            }
            Err(KmsError::FramePending) => {
                self.phase = Phase::Ready(frame);
                Ok(DirectProgress::default())
            }
            Err(KmsError::StaleFrame) => {
                self.output.invalidate();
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
