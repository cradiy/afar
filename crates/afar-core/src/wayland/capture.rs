use std::time::Duration;

use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        drm::DrmNode,
        renderer::ErasedContextId,
    },
    output::{Output, WeakOutput},
    reexports::wayland_server::{DisplayHandle, protocol::wl_shm},
    utils::{IsAlive, Physical, Rectangle, Size, Transform},
    wayland::{
        image_capture_source::{
            ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
            OutputCaptureSourceState,
        },
        image_copy_capture::{
            BufferConstraints, CaptureFailureReason, DmabufConstraints, Frame, FrameRef,
            ImageCopyCaptureHandler, ImageCopyCaptureState, Session, SessionRef,
        },
        shm::{BufferCopyError, BufferData, copy_buffer_contents},
    },
};

use super::{ClientState, OutputConfiguration, State, WaylandServer};

/// Verified writable capture format on one renderer's allocation device.
#[derive(Clone)]
pub struct CaptureDmabufCapabilities {
    pub(crate) context: ErasedContextId,
    pub(crate) node: DrmNode,
    pub(crate) format: Format,
}

pub(super) struct Capture {
    source: OutputCaptureSourceState,
    copy: ImageCopyCaptureState,
    sessions: Vec<Session>,
    pending: Vec<ImageRequest>,
    epoch: u64,
    active: bool,
    supported: bool,
    size: Option<Size<i32, Physical>>,
}

pub(crate) struct ImageRequest {
    pub configuration: OutputConfiguration,
    pub paint_cursor: bool,
    output: Output,
    epoch: u64,
    frame: Frame,
}

pub(crate) enum CaptureRequest {
    Image(ImageRequest),
    Screencopy(super::screencopy::Request),
}

impl CaptureRequest {
    pub fn dmabuf(&self) -> Option<Dmabuf> {
        let buffer = match self {
            Self::Image(request) => request.frame.buffer(),
            Self::Screencopy(request) => request.buffer().clone(),
        };
        smithay::wayland::dmabuf::get_dmabuf(&buffer).ok().cloned()
    }
    pub fn region(&self) -> Rectangle<i32, Physical> {
        match self {
            Self::Image(request) => Rectangle::from_size(request.configuration.size),
            Self::Screencopy(request) => request.region(),
        }
    }
    pub fn configuration(&self) -> OutputConfiguration {
        match self {
            Self::Image(request) => request.configuration,
            Self::Screencopy(request) => request.configuration(),
        }
    }
    pub fn paint_cursor(&self) -> bool {
        match self {
            Self::Image(request) => request.paint_cursor,
            Self::Screencopy(request) => request.paint_cursor(),
        }
    }
    pub fn failed(&self) -> bool {
        match self {
            Self::Image(request) => request.frame.has_failed(),
            Self::Screencopy(request) => request.failed(),
        }
    }
    pub fn fail(self, reason: CaptureFailureReason) {
        match self {
            Self::Image(request) => request.frame.fail(reason),
            Self::Screencopy(request) => request.fail(),
        }
    }
}

fn source_output(source: &ImageCaptureSource) -> Option<Output> {
    source.user_data().get::<WeakOutput>()?.upgrade()
}

fn constraints(
    configuration: OutputConfiguration,
    dma: Option<&CaptureDmabufCapabilities>,
) -> BufferConstraints {
    BufferConstraints {
        size: (configuration.size.w, configuration.size.h).into(),
        shm: vec![wl_shm::Format::Argb8888],
        dma: dma.map(|dma| DmabufConstraints {
            node: dma.node,
            formats: vec![(dma.format.code, vec![dma.format.modifier])],
        }),
    }
}

impl Capture {
    fn new(display: &DisplayHandle) -> Self {
        Self {
            source: OutputCaptureSourceState::new_with_filter::<State, _>(
                display,
                ClientState::is_native,
            ),
            copy: ImageCopyCaptureState::new_with_filter::<State, _>(
                display,
                ClientState::is_native,
            ),
            sessions: Vec::new(),
            pending: Vec::new(),
            epoch: 0,
            active: false,
            supported: true,
            size: None,
        }
    }
}

impl WaylandServer {
    pub(crate) fn check_capture_renderer(&self, context: ErasedContextId) {
        if let Some(capabilities) = &self.state.capture_dmabuf {
            assert_eq!(
                capabilities.context, context,
                "capture must use its advertised renderer"
            );
        }
    }
    /// The owner retires the previous producer before installing a replacement.
    pub fn enable_capture_dmabuf(&mut self, capabilities: CaptureDmabufCapabilities) {
        assert!(
            self.state
                .capture_dmabuf
                .as_ref()
                .is_none_or(|previous| previous.context == capabilities.context
                    && previous.format == capabilities.format),
            "capture capabilities change only after retiring the previous producer"
        );
        self.state.capture_dmabuf = Some(capabilities);
        if let Some(capture) = &self.state.capture {
            for session in &capture.sessions {
                if let Some(configuration) = self.state.capture_configuration() {
                    session.update_constraints(constraints(
                        configuration,
                        self.state.capture_dmabuf.as_ref(),
                    ));
                }
            }
        }
    }
    /// Install standard output image capture v1 for native connections.
    /// The owner must provide a GPU readback producer and monotonic output presentation.
    pub fn enable_output_capture(&mut self) {
        if !self.accepting_clients {
            return;
        }
        self.enable_screencopy();
        if let Some(capture) = &mut self.state.capture {
            capture.supported = true;
        } else {
            self.state.capture = Some(Capture::new(&self.display.handle()));
        }
        self.state.refresh_output_captures();
    }

    /// Stop current sessions when the readback producer becomes unavailable.
    pub fn disable_output_capture(&mut self) {
        self.state.capture_dmabuf = None;
        self.disable_screencopy();
        if let Some(capture) = &mut self.state.capture {
            capture.supported = false;
        }
        self.state.refresh_output_captures();
    }

    pub fn output_capture_pending(&self) -> bool {
        self.state
            .capture
            .as_ref()
            .is_some_and(|capture| !capture.pending.is_empty())
            || self
                .state
                .screencopy
                .as_ref()
                .is_some_and(|copy| copy.ready())
    }

    pub(crate) fn take_output_captures(&mut self) -> Vec<CaptureRequest> {
        self.state.refresh_output_captures();
        let mut requests: Vec<_> = self
            .state
            .capture
            .as_mut()
            .map_or_else(Vec::new, |capture| std::mem::take(&mut capture.pending))
            .into_iter()
            .map(CaptureRequest::Image)
            .collect();
        if let Some(copy) = &mut self.state.screencopy {
            requests.extend(
                copy.take_requests()
                    .into_iter()
                    .map(CaptureRequest::Screencopy),
            );
        }
        requests
    }

    pub(crate) fn complete_output_capture(
        &mut self,
        request: CaptureRequest,
        pixels: &[u8],
        transform: Transform,
        stamp: Duration,
    ) -> Result<(), BufferCopyError> {
        let request = match request {
            CaptureRequest::Screencopy(request) => {
                return request.complete(pixels, transform, stamp);
            }
            CaptureRequest::Image(request) => request,
        };
        self.complete_image_capture(request, pixels, transform, stamp)
    }

    fn complete_image_capture(
        &mut self,
        request: ImageRequest,
        pixels: &[u8],
        transform: Transform,
        stamp: Duration,
    ) -> Result<(), BufferCopyError> {
        let Some(request) = self.validate_image_capture(request) else {
            return Ok(());
        };
        let size = request.configuration.size;
        let layout = BufferData {
            offset: 0,
            width: size.w,
            height: size.h,
            stride: size.w * 4,
            format: wl_shm::Format::Argb8888,
        };
        if let Err(error) = copy_buffer_contents(&request.frame.buffer(), pixels, layout) {
            let reason = if matches!(error, BufferCopyError::InvalidLayout) {
                CaptureFailureReason::BufferConstraints
            } else {
                CaptureFailureReason::Unknown
            };
            request.frame.fail(reason);
            return Err(error);
        }
        request.frame.success(
            transform,
            Some(vec![Rectangle::from_size((size.w, size.h).into())]),
            stamp,
        );
        Ok(())
    }

    fn validate_image_capture(&self, request: ImageRequest) -> Option<ImageRequest> {
        if request.frame.has_failed() {
            return None;
        }
        let valid = self
            .state
            .capture
            .as_ref()
            .is_some_and(|capture| capture.epoch == request.epoch && capture.active)
            && self
                .state
                .output
                .as_ref()
                .is_some_and(|output| output.output == request.output);
        if !valid {
            request.frame.fail(CaptureFailureReason::Stopped);
            return None;
        }
        if self.output_configuration().unwrap().size != request.configuration.size {
            request.frame.fail(CaptureFailureReason::BufferConstraints);
            return None;
        }
        Some(request)
    }

    pub(crate) fn complete_output_capture_gpu(&mut self, request: CaptureRequest, stamp: Duration) {
        match request {
            CaptureRequest::Image(request) => {
                if let Some(request) = self.validate_image_capture(request) {
                    request.frame.success(
                        Transform::Normal,
                        Some(vec![Rectangle::from_size(
                            (request.configuration.size.w, request.configuration.size.h).into(),
                        )]),
                        stamp,
                    );
                }
            }
            CaptureRequest::Screencopy(request) => request.success(stamp),
        }
    }
}

impl State {
    pub(super) fn readback_configuration(&self) -> Option<OutputConfiguration> {
        if self.session_lock.active() || !self.rendering_active || !self.output_power.enabled() {
            return None;
        }
        let configuration = self.output.as_ref()?.configuration;
        // GLES readback and SHM strides use signed 32-bit byte extents.
        configuration
            .size
            .w
            .checked_mul(configuration.size.h)?
            .checked_mul(4)?;
        Some(configuration)
    }

    fn capture_configuration(&self) -> Option<OutputConfiguration> {
        if !self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.supported)
        {
            return None;
        }
        self.readback_configuration()
    }

    pub(super) fn refresh_output_captures(&mut self) {
        self.refresh_screencopy();
        if self.capture.is_none() {
            return;
        }
        let configuration = self.capture_configuration();
        let output = self.output.as_ref().map(|output| &output.output);
        let Some(capture) = &mut self.capture else {
            return;
        };
        capture.copy.cleanup();
        // Keep an owned session while its independent frame survives the parent
        // resource. A lock or output removal must still be able to revoke it.
        capture.sessions.retain(|session| {
            capture
                .copy
                .sessions()
                .iter()
                .any(|reference| session == reference)
        });
        let Some(configuration) = configuration else {
            if capture.active {
                capture.epoch = capture
                    .epoch
                    .checked_add(1)
                    .expect("capture epoch exhausted");
            }
            capture.active = false;
            capture.size = None;
            for request in capture.pending.drain(..) {
                request.frame.fail(CaptureFailureReason::Stopped);
            }
            for session in capture.sessions.drain(..) {
                session.stop();
            }
            return;
        };
        capture.active = true;
        capture
            .pending
            .retain(|request| !request.frame.has_failed());
        for request in capture.pending.extract_if(.., |request| {
            request.configuration.size != configuration.size
        }) {
            request.frame.fail(CaptureFailureReason::BufferConstraints);
        }
        for request in &mut capture.pending {
            request.configuration = configuration;
        }
        if capture.size != Some(configuration.size) {
            capture.size = Some(configuration.size);
            for session in &capture.sessions {
                if session.alive() && source_output(&session.source()).as_ref() == output {
                    session.update_constraints(constraints(
                        configuration,
                        self.capture_dmabuf.as_ref(),
                    ));
                }
            }
        }
    }
}

impl ImageCaptureSourceHandler for State {}
impl OutputCaptureSourceHandler for State {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.capture.as_mut().unwrap().source
    }
    fn output_source_created(&mut self, source: ImageCaptureSource, output: &Output) {
        source.user_data().insert_if_missing(|| output.downgrade());
    }
}
impl ImageCopyCaptureHandler for State {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.capture.as_mut().unwrap().copy
    }
    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        let configuration = self.capture_configuration()?;
        (source_output(source).as_ref() == self.output.as_ref().map(|output| &output.output))
            .then(|| constraints(configuration, self.capture_dmabuf.as_ref()))
    }
    fn new_session(&mut self, session: Session) {
        self.capture.as_mut().unwrap().sessions.push(session);
    }
    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        self.refresh_output_captures();
        if frame.has_failed() {
            return;
        }
        if smithay::wayland::dmabuf::get_dmabuf(&frame.buffer())
            .is_ok_and(|dma| !dma.flags().is_empty())
        {
            frame.fail(CaptureFailureReason::BufferConstraints);
            return;
        }
        let Some(configuration) = self.capture_configuration() else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };
        let output = self.output.as_ref().unwrap().output.clone();
        if source_output(&session.source()) != Some(output.clone()) {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        }
        let capture = self.capture.as_mut().unwrap();
        capture.pending.push(ImageRequest {
            configuration,
            paint_cursor: session.draw_cursor(),
            output,
            epoch: capture.epoch,
            frame,
        });
        self.output_update = true;
    }
    fn frame_aborted(&mut self, frame: FrameRef) {
        self.capture
            .as_mut()
            .unwrap()
            .pending
            .retain(|request| request.frame != frame);
    }
}
