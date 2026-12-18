use std::{cell::Cell, rc::Rc, time::Duration};

use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        drm::DrmNode,
        renderer::ErasedContextId,
    },
    output::{Output, WeakOutput},
    reexports::wayland_server::{DisplayHandle, Resource, protocol::wl_shm},
    utils::{Physical, Rectangle, Size, Transform},
    wayland::{
        image_capture_source::{
            ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
            OutputCaptureSourceState, ToplevelCaptureSourceHandler, ToplevelCaptureSourceState,
        },
        image_copy_capture::{
            BufferConstraints, CaptureFailureReason, DmabufConstraints, Frame, FrameRef,
            ImageCopyCaptureHandler, ImageCopyCaptureState, Session, SessionRef,
        },
        shm::BufferCopyError,
    },
};

use super::{ClientState, OutputConfiguration, State, WaylandServer, Window, WindowId, WindowMapping};

/// Controls which screen-capture paths redact a matching window to opaque black.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockOutFrom {
    /// Window renders normally in all capture paths.
    #[default]
    None,
    /// Redact from external screen-capture protocols (screencast / screencopy / dmabuf export),
    /// while still allowing built-in user screenshots.
    Screencast,
    /// Redact from both external screen-capture protocols and built-in screenshots.
    ScreenCapture,
}

/// Render destination used to decide whether capture-privacy rules redact a window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenderTarget {
    #[default]
    Display,
    Screencast,
    Screenshot,
}

impl BlockOutFrom {
    pub(crate) fn blocks(self, target: RenderTarget) -> bool {
        match (self, target) {
            (Self::None, _) | (_, RenderTarget::Display) => false,
            (Self::Screencast, RenderTarget::Screencast) => true,
            (Self::Screencast, RenderTarget::Screenshot) => false,
            (Self::ScreenCapture, RenderTarget::Screencast | RenderTarget::Screenshot) => true,
        }
    }
}

/// Ordered rule controlling whether matching windows are redacted in screen captures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockOutRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub target: BlockOutFrom,
}

impl BlockOutRule {
    pub fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        if let Some(pattern) = self.app_id.as_deref()
            && !app_id.is_some_and(|value| super::glob_match(pattern, value))
        {
            return false;
        }
        if let Some(pattern) = self.title.as_deref()
            && !title.is_some_and(|value| super::glob_match(pattern, value))
        {
            return false;
        }
        true
    }
}

impl WaylandServer {
    /// Set ordered rules controlling capture privacy (`block-out-from`); later rules win.
    pub fn set_block_out_rules(&mut self, rules: Vec<BlockOutRule>) {
        if self.state.block_out_rules == rules {
            return;
        }
        self.state.block_out_rules = rules;
        self.state.output_capture_damage.mark_all_damaged();
        if let Some(capture) = &mut self.state.capture {
            capture.window_damage.mark_all_damaged();
        }
        self.state.output_update = true;
    }
}

impl State {
    fn own_window_block_out(&self, window: &Window) -> BlockOutFrom {
        if self.block_out_rules.is_empty() {
            return BlockOutFrom::None;
        }
        let app_id = window.app_id();
        let title = window.title();
        self.block_out_rules
            .iter()
            .rev()
            .find(|rule| rule.matches(app_id.as_deref(), title.as_deref()))
            .map_or(BlockOutFrom::None, |rule| rule.target)
    }

    pub(super) fn window_block_out(&self, window: &Window) -> BlockOutFrom {
        if self.block_out_rules.is_empty() {
            return BlockOutFrom::None;
        }
        let mut effective = self.own_window_block_out(window);
        let mut current = window.parent.as_ref();
        for _ in 0..16 {
            let Some(parent_id) = current else {
                break;
            };
            let Some(parent) = self.windows.get(&parent_id.surface) else {
                break;
            };
            effective = effective.max(self.own_window_block_out(parent));
            if effective == BlockOutFrom::ScreenCapture {
                break;
            }
            current = parent.parent.as_ref();
        }
        effective
    }

    pub(super) fn window_blocked_for(&self, window: &Window, target: RenderTarget) -> bool {
        target != RenderTarget::Display && self.window_block_out(window).blocks(target)
    }

    pub(super) fn window_blocked_for_id(&self, id: &WindowId, target: RenderTarget) -> bool {
        target != RenderTarget::Display
            && self
                .windows
                .get(&id.surface)
                .is_some_and(|window| self.window_block_out(window).blocks(target))
    }
}

mod cursor;
pub(super) mod damage;
mod shm;
mod window;

use damage::{CaptureScope, Damage, DamageHistory, OutputDamage, Rect, accumulate};
pub(crate) use shm::ShmReadback;
pub(crate) use window::WindowCaptureScene;
pub use window::WindowCaptureScenes;
use window::WindowScope;

/// Verified writable capture format on one renderer's allocation device.
#[derive(Clone)]
pub struct CaptureDmabufCapabilities {
    pub(crate) context: ErasedContextId,
    pub(crate) node: DrmNode,
    pub(crate) format: Format,
    pub(crate) allocator: std::rc::Rc<
        std::cell::RefCell<smithay::backend::allocator::gbm::GbmAllocator<std::fs::File>>,
    >,
}

pub(super) struct Capture {
    source: OutputCaptureSourceState,
    toplevel: ToplevelCaptureSourceState,
    copy: ImageCopyCaptureState,
    sessions: Vec<CaptureSession>,
    cursors: cursor::Cursors,
    pending: Vec<ImageRequest>,
    window_damage: DamageHistory<WindowScope>,
    epoch: u64,
    active: bool,
    supported: bool,
}

struct CaptureSession {
    session: Session,
    size: Size<i32, Physical>,
    output_scope: Option<CaptureScope>,
    window_scope: Option<WindowScope>,
}

fn target_configuration(
    mut configuration: OutputConfiguration,
    target: Option<&WindowMapping>,
    windows: &std::collections::HashMap<super::ObjectId, super::Window>,
) -> Option<OutputConfiguration> {
    if let Some(target) = target {
        let window = windows.get(&target.id.surface)?;
        if window.mapping().as_ref() != Some(target) || !window.surface().is_alive() {
            return None;
        }
        let geometry = window.geometry()?;
        configuration.location = geometry.loc;
        configuration.size = geometry
            .size
            .to_f64()
            .to_physical(configuration.scale)
            .to_i32_ceil::<i32>();
        configuration
            .size
            .w
            .checked_mul(configuration.size.h)?
            .checked_mul(4)?;
    }
    Some(configuration)
}

pub(crate) struct ImageRequest {
    pub configuration: OutputConfiguration,
    pub paint_cursor: bool,
    pub target: Option<WindowMapping>,
    output: Output,
    epoch: u64,
    generation: u64,
    frame: Frame,
    dma: Option<Dmabuf>,
    damage: SessionDamage,
}

#[derive(Clone, Default)]
struct LastFrame(Rc<Cell<Option<u64>>>);

struct SessionDamage {
    last_ready: LastFrame,
    captured: Option<SampledDamage>,
}

struct SampledDamage {
    revision: u64,
    scene: Vec<Rect>,
    shm: Option<Vec<Rect>>,
}

impl ImageRequest {
    fn history<'a>(
        &self,
        outputs: &'a OutputDamage,
        windows: &'a DamageHistory<WindowScope>,
    ) -> Option<&'a Damage> {
        match self.window_scope() {
            Some(scope) => windows.scopes.get(&scope),
            None => outputs
                .scopes
                .get(&(self.output.downgrade(), self.paint_cursor)),
        }
    }

    fn ready(&self, history: Option<&Damage>) -> bool {
        Damage::regions(
            history,
            self.damage.last_ready.0.get(),
            Rectangle::from_size(self.configuration.size),
        )
        .next()
        .is_some()
    }

    fn admit(&mut self, history: Option<&Damage>) -> bool {
        let damage = &mut self.damage;
        let bounds = Rectangle::from_size(self.configuration.size);
        let mut regions = Vec::new();
        accumulate(
            Damage::regions(history, damage.last_ready.0.get(), bounds),
            &mut regions,
        );
        if regions.is_empty() {
            return false;
        }
        let shm = if self.dma.is_none() {
            shm::with_client_damage(&self.frame, &regions, bounds)
        } else {
            None
        };
        damage.captured = Some(SampledDamage {
            revision: history.map_or(0, |history| history.revision),
            scene: regions,
            shm,
        });
        true
    }

    fn success(self, transform: Transform, stamp: Duration) {
        let sampled = self.damage.captured.expect("capture sampled scene damage");
        self.damage.last_ready.0.set(Some(sampled.revision));
        let regions = sampled
            .scene
            .into_iter()
            .map(|rect| {
                Rectangle::new(
                    (rect.loc.x, rect.loc.y).into(),
                    (rect.size.w, rect.size.h).into(),
                )
            })
            .collect();
        self.frame.success(transform, Some(regions), stamp);
    }

    fn shm_damage(&self) -> &[Rect] {
        let sampled = self
            .damage
            .captured
            .as_ref()
            .expect("capture sampled scene damage");
        sampled.shm.as_deref().unwrap_or(&sampled.scene)
    }
}

pub(crate) enum CaptureRequest {
    Image(ImageRequest),
    Screencopy(super::screencopy::Request),
    Cursor(cursor::Request),
    Export(super::export_dmabuf::Request),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CaptureContent {
    Scene {
        window: Option<WindowMapping>,
        cursor: bool,
    },
    Cursor,
}

impl CaptureRequest {
    pub fn content(&self) -> CaptureContent {
        if matches!(self, Self::Cursor(_)) {
            CaptureContent::Cursor
        } else {
            CaptureContent::Scene {
                window: self.window().cloned(),
                cursor: self.paint_cursor(),
            }
        }
    }

    pub fn window(&self) -> Option<&WindowMapping> {
        match self {
            Self::Image(request) => request.target.as_ref(),
            Self::Screencopy(_) | Self::Cursor(_) | Self::Export(_) => None,
        }
    }
    pub fn dmabuf(&self) -> Option<Dmabuf> {
        let buffer = match self {
            Self::Image(request) => return request.dma.clone(),
            Self::Screencopy(request) => request.buffer().clone(),
            Self::Cursor(request) => request.frame.buffer(),
            Self::Export(_) => return None,
        };
        smithay::wayland::dmabuf::get_dmabuf(&buffer).ok().cloned()
    }
    pub fn region(&self) -> Rectangle<i32, Physical> {
        match self {
            Self::Image(request) => Rectangle::from_size(request.configuration.size),
            Self::Screencopy(request) => request.region(),
            Self::Cursor(request) => Rectangle::from_size(request.configuration.size),
            Self::Export(request) => Rectangle::from_size(request.configuration().size),
        }
    }
    pub fn shm_region(&self) -> Rect {
        if let Self::Image(request) = self {
            return request
                .shm_damage()
                .iter()
                .copied()
                .reduce(Rect::merge)
                .expect("admitted capture has damage");
        }
        self.region()
    }
    pub fn configuration(&self) -> OutputConfiguration {
        match self {
            Self::Image(request) => request.configuration,
            Self::Screencopy(request) => request.configuration(),
            Self::Cursor(request) => request.configuration,
            Self::Export(request) => request.configuration(),
        }
    }
    pub fn paint_cursor(&self) -> bool {
        match self {
            Self::Image(request) => request.paint_cursor,
            Self::Screencopy(request) => request.paint_cursor(),
            Self::Cursor(_) => false,
            Self::Export(request) => request.paint_cursor(),
        }
    }
    pub fn failed(&self) -> bool {
        match self {
            Self::Image(request) => request.frame.has_failed(),
            Self::Screencopy(request) => request.failed(),
            Self::Cursor(request) => request.frame.has_failed(),
            Self::Export(request) => request.failed(),
        }
    }
    pub fn fail(self, reason: CaptureFailureReason) {
        match self {
            Self::Image(request) => request.frame.fail(reason),
            Self::Screencopy(request) => request.fail(),
            Self::Cursor(request) => request.frame.fail(reason),
            Self::Export(request) => request.fail(reason),
        }
    }
}

fn source_output(
    source: &ImageCaptureSource,
    windows: &std::collections::HashMap<super::ObjectId, super::Window>,
) -> Option<Output> {
    if let Some(mapping) = source.user_data().get::<WindowMapping>() {
        let window = windows.get(&mapping.id.surface)?;
        if window.mapping().as_ref() != Some(mapping) {
            return None;
        }
        return window.output.clone();
    }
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
    fn tracks_output(&self, scope: &CaptureScope) -> bool {
        self.active
            && (self
                .sessions
                .iter()
                .any(|entry| entry.output_scope.as_ref() == Some(scope))
                || self.pending.iter().any(|request| {
                    request.target.is_none()
                        && request.output == scope.0
                        && request.paint_cursor == scope.1
                }))
    }

    fn new(display: &DisplayHandle) -> Self {
        Self {
            source: OutputCaptureSourceState::new_with_filter::<State, _>(
                display,
                ClientState::is_unrestricted,
            ),
            toplevel: ToplevelCaptureSourceState::new_with_filter::<State, _>(
                display,
                ClientState::is_unrestricted,
            ),
            copy: ImageCopyCaptureState::new_with_filter::<State, _>(
                display,
                ClientState::is_unrestricted,
            ),
            sessions: Vec::new(),
            cursors: cursor::Cursors::default(),
            pending: Vec::new(),
            window_damage: DamageHistory::default(),
            epoch: 0,
            active: false,
            supported: true,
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
    /// Install verified capture allocation capabilities and publish
    /// wlr-export-dmabuf v1 for unrestricted native clients. The owner retires
    /// the previous producer before installing a replacement.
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
        self.enable_export_dmabuf();
        if let Some(capture) = &self.state.capture {
            for session in &capture.sessions {
                if let Some(configuration) =
                    self.state.source_configuration(&session.session.source())
                {
                    session.session.update_constraints(constraints(
                        configuration,
                        self.state.capture_dmabuf.as_ref(),
                    ));
                }
            }
        }
        if let Some(capture) = &mut self.state.capture {
            capture.cursors.invalidate_constraints();
        }
        self.state.refresh_cursor_captures();
    }
    /// Install standard output and foreign-toplevel image capture v1 for native connections.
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

    pub fn output_capture_pending(&self, identity: &WeakOutput) -> bool {
        let history = &self.state.output_capture_damage;
        self.state.capture.as_ref().is_some_and(|capture| {
            capture.pending.iter().any(|request| {
                request.output == *identity
                    && request.ready(request.history(history, &capture.window_damage))
            }) || capture.cursors.ready(&self.state, identity)
        }) || self
            .state
            .screencopy
            .as_ref()
            .is_some_and(|copy| copy.ready(identity, history))
            || self
                .state
                .export_dmabuf
                .as_ref()
                .is_some_and(|export| export.ready(identity))
    }

    pub(crate) fn take_output_captures(&mut self, identity: &WeakOutput) -> Vec<CaptureRequest> {
        self.state.refresh_output_captures();
        let mut requests = Vec::new();
        if let Some(capture) = &mut self.state.capture {
            let history = &self.state.output_capture_damage;
            requests.extend(
                capture
                    .pending
                    .extract_if(.., |request| {
                        request.output == *identity
                            && request.admit(request.history(history, &capture.window_damage))
                    })
                    .map(CaptureRequest::Image),
            );
        }
        if let Some(mut cursors) = self
            .state
            .capture
            .as_mut()
            .map(|capture| std::mem::take(&mut capture.cursors))
        {
            requests.extend(
                cursors
                    .take_ready(&self.state, identity)
                    .into_iter()
                    .map(CaptureRequest::Cursor),
            );
            self.state.capture.as_mut().unwrap().cursors = cursors;
        }
        if let Some(copy) = &mut self.state.screencopy {
            requests.extend(
                copy.take_requests(identity, &self.state.output_capture_damage)
                    .into_iter()
                    .map(CaptureRequest::Screencopy),
            );
        }
        if let Some(export) = &mut self.state.export_dmabuf {
            requests.extend(
                export
                    .take_requests(identity)
                    .into_iter()
                    .map(CaptureRequest::Export),
            );
        }
        requests
    }

    #[cfg(test)]
    pub(crate) fn complete_output_capture(
        &mut self,
        request: CaptureRequest,
        pixels: &[u8],
        transform: Transform,
        stamp: Duration,
    ) -> Result<(), BufferCopyError> {
        assert_eq!(transform, Transform::Normal);
        let bounds = Rectangle::from_size(request.configuration().size);
        self.complete_shm_capture(request, ShmReadback { bounds, pixels }, stamp)
    }

    pub(crate) fn complete_shm_capture(
        &mut self,
        request: CaptureRequest,
        readback: ShmReadback<'_>,
        stamp: Duration,
    ) -> Result<(), BufferCopyError> {
        self.state.refresh_output_captures();
        let request = match request {
            CaptureRequest::Screencopy(request) => {
                return request.complete(readback, stamp);
            }
            CaptureRequest::Image(request) => request,
            CaptureRequest::Cursor(request) => {
                return self.complete_cursor_capture(request, Some(readback.pixels), stamp);
            }
            CaptureRequest::Export(_) => {
                unreachable!("export capture uses compositor-owned DMA-BUFs")
            }
        };
        let Some(request) = self.validate_image_capture(request) else {
            return Ok(());
        };
        if let Err(error) = readback.copy_image(&request.frame, request.shm_damage()) {
            let reason = if matches!(error, BufferCopyError::InvalidLayout) {
                CaptureFailureReason::BufferConstraints
            } else {
                CaptureFailureReason::Unknown
            };
            request.frame.fail(reason);
            return Err(error);
        }
        request.success(Transform::Normal, stamp);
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
                .outputs
                .get(&request.output.downgrade())
                .is_some();
        if !valid {
            request.frame.fail(CaptureFailureReason::Stopped);
            return None;
        }
        let Some(configuration) = self
            .state
            .target_configuration(&request.output.downgrade(), request.target.as_ref())
        else {
            request.frame.fail(CaptureFailureReason::Stopped);
            return None;
        };
        if self
            .state
            .outputs
            .get(&request.output.downgrade())
            .unwrap()
            .frame_generation
            != request.generation
            || configuration.size != request.configuration.size
            || (request.target.is_some()
                && (configuration.location != request.configuration.location
                    || configuration.scale != request.configuration.scale))
        {
            request.frame.fail(CaptureFailureReason::BufferConstraints);
            return None;
        }
        Some(request)
    }

    pub(crate) fn complete_output_capture_gpu(&mut self, request: CaptureRequest, stamp: Duration) {
        self.state.refresh_output_captures();
        match request {
            CaptureRequest::Image(request) => {
                if let Some(request) = self.validate_image_capture(request) {
                    request.success(Transform::Normal, stamp);
                }
            }
            CaptureRequest::Screencopy(request) => request.success(stamp),
            CaptureRequest::Cursor(request) => {
                self.complete_cursor_capture(request, None, stamp)
                    .expect("GPU cursor capture does not copy SHM contents");
            }
            CaptureRequest::Export(_) => unreachable!("export capture completes with its DMA-BUF"),
        }
    }
}

impl State {
    pub(super) fn schedule_cursor_captures(&mut self) {
        self.output_update = self.output_update
            || self
                .capture
                .as_ref()
                .is_some_and(|capture| capture.pending.iter().any(|request| request.paint_cursor));
    }

    pub(super) fn readback_configuration(
        &self,
        identity: &WeakOutput,
    ) -> Option<OutputConfiguration> {
        if self.session_lock.active() || !self.rendering_active {
            return None;
        }
        self.outputs.get(identity)?.readback_configuration()
    }

    fn capture_configuration(&self, identity: &WeakOutput) -> Option<OutputConfiguration> {
        if !self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.supported)
        {
            return None;
        }
        self.readback_configuration(identity)
    }

    fn target_configuration(
        &self,
        identity: &WeakOutput,
        target: Option<&WindowMapping>,
    ) -> Option<OutputConfiguration> {
        if target.is_some_and(|target| {
            self.windows
                .get(&target.id.surface)
                .and_then(|window| window.output.as_ref())
                .is_none_or(|output| output != identity)
        }) {
            return None;
        }
        target_configuration(self.capture_configuration(identity)?, target, &self.windows)
    }

    fn source_configuration(&self, source: &ImageCaptureSource) -> Option<OutputConfiguration> {
        let output = source_output(source, &self.windows)?;
        self.target_configuration(
            &output.downgrade(),
            source.user_data().get::<WindowMapping>(),
        )
    }

    pub(super) fn refresh_output_captures(&mut self) {
        if self.capture.is_none()
            && self.screencopy.is_none()
            && self.export_dmabuf.is_none()
            && self.output_capture_damage.scopes.is_empty()
        {
            return;
        }
        self.refresh_export_dmabuf();
        self.refresh_screencopy();
        if let Some(capture) = &mut self.capture {
            capture.copy.cleanup();
            capture.sessions.retain(|session| {
                capture
                    .copy
                    .sessions()
                    .iter()
                    .any(|reference| &session.session == reference)
            });
        }
        self.refresh_capture_damage();
        self.refresh_cursor_captures();
        let active = self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.supported)
            && !self.session_lock.active()
            && self.rendering_active;
        let outputs = &self.outputs;
        let windows = &self.windows;
        let Some(capture) = &mut self.capture else {
            return;
        };
        if !active {
            if capture.active {
                capture.epoch = capture
                    .epoch
                    .checked_add(1)
                    .expect("capture epoch exhausted");
            }
            capture.active = false;
            for request in capture.pending.drain(..) {
                request.frame.fail(CaptureFailureReason::Stopped);
            }
            for session in capture.sessions.drain(..) {
                session.session.stop();
            }
            capture.window_damage.scopes.clear();
            return;
        }
        capture.active = true;
        let configuration = |output: &Output, target: Option<&WindowMapping>| {
            if let Some(target) = target {
                let window = windows.get(&target.id.surface)?;
                if window.output.as_ref() != Some(output) {
                    return None;
                }
            }
            target_configuration(
                outputs.get(&output.downgrade())?.readback_configuration()?,
                target,
                windows,
            )
        };
        for request in capture.pending.extract_if(.., |request| {
            if request.frame.has_failed() {
                return true;
            }
            let Some(current) = configuration(&request.output, request.target.as_ref()) else {
                return true;
            };
            if current.size != request.configuration.size {
                return true;
            }
            request.configuration = current;
            request.generation = outputs
                .get(&request.output.downgrade())
                .unwrap()
                .frame_generation;
            false
        }) {
            if !request.frame.has_failed() {
                request.frame.fail(
                    if configuration(&request.output, request.target.as_ref()).is_none() {
                        CaptureFailureReason::Stopped
                    } else {
                        CaptureFailureReason::BufferConstraints
                    },
                );
            }
        }
        for entry in capture.sessions.extract_if(.., |entry| {
            let source = entry.session.source();
            let Some(current) = source_output(&source, windows).and_then(|output| {
                configuration(&output, source.user_data().get::<WindowMapping>())
            }) else {
                return true;
            };
            if entry.size != current.size {
                entry.size = current.size;
                if entry.window_scope.is_some() {
                    entry
                        .session
                        .user_data()
                        .get::<LastFrame>()
                        .unwrap()
                        .0
                        .set(None);
                }
                entry
                    .session
                    .update_constraints(constraints(current, self.capture_dmabuf.as_ref()));
            }
            false
        }) {
            entry.session.stop();
        }
        capture.window_damage.scopes.retain(|target, _| {
            capture
                .sessions
                .iter()
                .any(|entry| entry.window_scope.as_ref() == Some(target))
                || capture
                    .pending
                    .iter()
                    .any(|request| request.matches_window_scope(target))
        });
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
impl ToplevelCaptureSourceHandler for State {
    fn toplevel_capture_source_state(&mut self) -> &mut ToplevelCaptureSourceState {
        &mut self.capture.as_mut().unwrap().toplevel
    }
    fn toplevel_source_created(
        &mut self,
        source: ImageCaptureSource,
        toplevel: smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle,
    ) {
        if let Some(mapping) = self
            .windows
            .values()
            .find(|window| {
                window
                    .foreign
                    .as_ref()
                    .is_some_and(|handle| handle.matches(&toplevel))
            })
            .and_then(super::Window::mapping)
        {
            source.user_data().insert_if_missing(|| mapping);
        }
    }
}
impl ImageCopyCaptureHandler for State {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.capture.as_mut().unwrap().copy
    }
    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        let configuration = self.source_configuration(source)?;
        Some(constraints(configuration, self.capture_dmabuf.as_ref()))
    }
    fn new_session(&mut self, session: Session) {
        let source = session.source();
        let configuration = self
            .source_configuration(&source)
            .expect("new capture session has valid constraints");
        let output_scope = source
            .user_data()
            .get::<WeakOutput>()
            .map(|identity| (identity.clone(), session.draw_cursor()));
        let window_scope = source
            .user_data()
            .get::<WindowMapping>()
            .map(|target| (target.clone(), session.draw_cursor()));
        session.user_data().insert_if_missing(LastFrame::default);
        self.capture
            .as_mut()
            .unwrap()
            .sessions
            .push(CaptureSession {
                session,
                size: configuration.size,
                output_scope,
                window_scope,
            });
    }
    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        self.refresh_output_captures();
        if frame.has_failed() {
            return;
        }
        let dma = smithay::wayland::dmabuf::get_dmabuf(&frame.buffer())
            .ok()
            .cloned();
        if dma.as_ref().is_some_and(|dma| !dma.flags().is_empty()) {
            frame.fail(CaptureFailureReason::BufferConstraints);
            return;
        }
        let source = session.source();
        let Some(configuration) = self.source_configuration(&source) else {
            frame.fail(CaptureFailureReason::Stopped);
            return;
        };
        let output =
            source_output(&source, &self.windows).expect("capture source has a registered output");
        let generation = self
            .outputs
            .get(&output.downgrade())
            .unwrap()
            .frame_generation;
        let capture = self.capture.as_mut().unwrap();
        let damage = SessionDamage {
            last_ready: session
                .user_data()
                .get::<LastFrame>()
                .expect("image session tracks damage")
                .clone(),
            captured: None,
        };
        capture.pending.push(ImageRequest {
            configuration,
            target: source.user_data().get::<WindowMapping>().cloned(),
            paint_cursor: session.draw_cursor(),
            output,
            epoch: capture.epoch,
            generation,
            frame,
            dma,
            damage,
        });
        self.output_update = true;
    }
    fn new_cursor_session(&mut self, session: smithay::wayland::image_copy_capture::CursorSession) {
        self.new_cursor_capture(session);
    }
    fn cursor_frame(
        &mut self,
        session: &smithay::wayland::image_copy_capture::CursorSessionRef,
        frame: Frame,
    ) {
        self.request_cursor_capture(session, frame);
    }
    fn frame_aborted(&mut self, frame: FrameRef) {
        let capture = self.capture.as_mut().unwrap();
        capture.pending.retain(|request| request.frame != frame);
        capture.cursors.abort(&frame);
    }
}
